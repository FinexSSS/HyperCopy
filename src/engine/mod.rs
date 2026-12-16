//! # HyperCopy — I/O Engine
//!
//! The core copy engine that orchestrates the entire file transfer pipeline.
//! This module is the public API for the engine subsystem.

pub mod buffers;
pub mod copy_large;
pub mod copy_small;
pub mod iocp;
pub mod native;
pub mod strategy;
pub mod verify;

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;

use crate::scanner;
use crate::types::*;

/// Executes a complete copy job and returns per-file results.
///
/// This is the main entry point for the I/O engine. It:
/// 1. Scans the source directory
/// 2. Detects drive types
/// 3. Selects strategies for each file
/// 4. Executes the copy pipeline
/// 5. Returns results for every file
pub fn execute_job(
    job: &CopyJob,
    stats: Arc<JobStats>,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<CopyResult>> {
    let start = Instant::now();

    let source_is_dir = job.source.is_dir();
    if source_is_dir {
        check_not_inside_source(&job.source, &job.destination)?;
        if job.destination.exists() && !job.destination.is_dir() {
            anyhow::bail!("{} already exists and is not a folder", job.destination.display());
        }
    }

    // ── Step 1: Scan source ──
    tracing::info!("Scanning source: {:?}", job.source);
    let scanner::Scan { entries, unreadable } = scanner::scan_all(&job.source, job.options.recursive)?;
    // What could not be read is reported as failed; everything else is still copied. A move
    // by rename below takes it along with its folder, so it is counted only after that.
    let unreadable_results: Vec<CopyResult> = unreadable
        .into_iter()
        .map(|item| {
            CopyResult {
                entry: FileEntry {
                    source_path: item.source_path,
                    relative_path: item.relative_path,
                    size: 0,
                    attributes: 0,
                    created: None,
                    modified: None,
                    is_directory: true,
                },
                status: CopyStatus::Failed(item.error),
                duration_ms: 0,
                bytes_transferred: 0,
                source_hash: None,
                dest_hash: None,
            }
        })
        .collect();

    let scanned_files = entries.iter().filter(|e| !e.is_directory).count() as u64;
    let scanned_bytes: u64 = entries.iter().map(|e| e.size).sum();

    tracing::info!(
        "Found {} files ({} bytes) in {} entries",
        scanned_files,
        scanned_bytes,
        entries.len()
    );

    // Clipboard paste jobs preload aggregate totals for all selected sources.
    // A regular single-source job starts with empty totals and initializes them here.
    let totals_preloaded = stats.total_files.load(Ordering::Relaxed) > 0
        || stats.total_bytes.load(Ordering::Relaxed) > 0;
    if !totals_preloaded {
        stats.total_files.store(scanned_files, Ordering::Relaxed);
        stats.total_bytes.store(scanned_bytes, Ordering::Relaxed);
    }

    // ── A move within one volume is a rename: instant, and needs no free space ──
    // A non-recursive move must leave subfolders behind, so it cannot move the folder whole.
    if job.options.move_files && !job.options.dry_run && (job.options.recursive || !source_is_dir) {
        if let Some(results) = move_by_rename(job, source_is_dir, &entries, &stats) {
            return Ok(results);
        }
    }

    // ── Step 2: Detect drive types ──
    let src_drive = scanner::detect_drive_info(&job.source);
    let dst_drive = scanner::detect_drive_info(&job.destination);

    tracing::info!("Source drive: {:?}", src_drive);
    tracing::info!("Dest drive: {:?}", dst_drive);

    {
        let mut info = stats.dynamic_info.lock().unwrap();
        info.source_drive = Some(src_drive.clone());
        info.dest_drive = Some(dst_drive.clone());
    }

    stats.files_failed.fetch_add(unreadable_results.len() as u64, Ordering::Relaxed);

    // ── Step 3: Separate directories from files and decide what to copy ──
    let (dirs, files): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.is_directory);

    // Resolve existing destination files before workers open them. IfNewer is
    // the default policy; Ask safely skips because this engine has no prompt UI.
    // Keep both gives a taken destination a free name instead. Names are claimed in lower
    // case, as Windows ignores case, starting with every name this job copies, so a new
    // name cannot land on another file of the job ("a.txt" as "a (2).txt" while a source
    // "a (2).txt" is copied too).
    let keep_both = job.options.overwrite == OverwriteMode::KeepBoth;
    let mut claimed: HashSet<String> = if keep_both {
        files.iter().map(|entry| claim_key(&entry.relative_path)).collect()
    } else {
        HashSet::new()
    };
    let mut skipped_results = Vec::new();
    let mut skipped_bytes = 0u64;
    let mut files_to_copy = Vec::with_capacity(files.len());
    for mut entry in files {
        if keep_both {
            if let Some(free) = keep_both_name(&entry, &job.destination, &mut claimed) {
                entry.relative_path = free;
            }
        }
        let dest_path = job.destination.join(&entry.relative_path);
        if should_copy_entry(&entry, &dest_path, job.options.overwrite)? {
            files_to_copy.push(entry);
        } else {
            skipped_bytes = skipped_bytes.saturating_add(entry.size);
            stats.files_skipped.fetch_add(1, Ordering::Relaxed);
            skipped_results.push(CopyResult {
                entry,
                status: CopyStatus::Skipped,
                duration_ms: 0,
                bytes_transferred: 0,
                source_hash: None,
                dest_hash: None,
            });
        }
    }

    if totals_preloaded {
        saturating_sub(&stats.total_files, skipped_results.len() as u64);
        saturating_sub(&stats.total_bytes, skipped_bytes);
    } else {
        stats.total_files.store(files_to_copy.len() as u64, Ordering::Relaxed);
        stats.total_bytes.store(
            files_to_copy.iter().map(|entry| entry.size).sum(),
            Ordering::Relaxed,
        );
    }

    // ── Dry run: report the plan and touch nothing ──
    if job.options.dry_run {
        let mut results = skipped_results;
        results.extend(unreadable_results);
        results.extend(files_to_copy.into_iter().map(|entry| CopyResult {
            entry,
            status: CopyStatus::Planned,
            duration_ms: 0,
            bytes_transferred: 0,
            source_hash: None,
            dest_hash: None,
        }));
        return Ok(results);
    }

    // ── Step 4: Create the destination root and directories first ──
    if !job.destination.exists() {
        std::fs::create_dir_all(&job.destination)?;
    }
    for dir in &dirs {
        let dest_dir = job.destination.join(&dir.relative_path);
        if !dest_dir.exists() {
            std::fs::create_dir_all(&dest_dir)?;
            set_folder_attributes(&dest_dir, dir.attributes);
        }
    }

    // ── Step 5: Sort files by size for strategy selection ──
    let mut files = files_to_copy;
    files.sort_by_key(|f| f.size);

    // ── Step 6: Split into small and large file groups ──
    let small_file_threshold: u64 = 64 * 1024; // 64 KB
    let large_file_threshold: u64 = 100 * 1024 * 1024; // 100 MB

    let (small_files, rest): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|f| f.size < small_file_threshold);

    let (medium_files, large_files): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|f| f.size < large_file_threshold);

    let mut results = skipped_results;
    results.extend(unreadable_results);

    // ── Spawn background speed calculation thread ──
    let stats_clone = stats.clone();
    let cancel_clone = cancel.clone();
    let is_done = Arc::new(AtomicBool::new(false));
    let is_done_clone = is_done.clone();

    let speed_thread = std::thread::spawn(move || {
        let mut last_time = Instant::now();
        let mut last_bytes = 0;
        loop {
            if is_done_clone.load(Ordering::Relaxed) || cancel_clone.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            let now = Instant::now();
            let elapsed = now.duration_since(last_time).as_secs_f64();
            if elapsed >= 0.1 {
                let bytes_done = stats_clone.bytes_done.load(Ordering::Relaxed);
                let bytes_diff = bytes_done.saturating_sub(last_bytes);
                let speed = (bytes_diff as f64 / elapsed) as u64;
                stats_clone.record_speed_sample(speed);
                last_time = now;
                last_bytes = bytes_done;
            }
        }
    });

    // ── Step 7: Copy small files in batches ──
    if !small_files.is_empty() && !cancel.load(Ordering::Relaxed) {
        tracing::info!("Copying {} small files in batch mode", small_files.len());
        match copy_small::copy_batch(&small_files, &job.destination, &job.options, &stats, &cancel) {
            Ok(batch_results) => results.extend(batch_results),
            Err(e) => {
                is_done.store(true, Ordering::Relaxed);
                let _ = speed_thread.join();
                return Err(e);
            }
        }
    }

    // ── Step 8: Copy medium files with buffered async I/O ──
    if !medium_files.is_empty() && !cancel.load(Ordering::Relaxed) {
        tracing::info!(
            "Copying {} medium files with buffered async I/O",
            medium_files.len()
        );
        for entry in &medium_files {
            if !stats.wait_while_paused(&cancel) {
                break;
            }
            let dest_path = job.destination.join(&entry.relative_path);
            match copy_single_file(entry, &dest_path, &job.options, &stats, IoStrategy::BufferedAsync, &cancel) {
                Ok(result) => results.push(result),
                Err(e) => {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    stats.files_failed.fetch_add(1, Ordering::Relaxed);
                    results.push(CopyResult {
                        entry: entry.clone(),
                        status: CopyStatus::Failed(e.to_string()),
                        duration_ms: 0,
                        bytes_transferred: 0,
                        source_hash: None,
                        dest_hash: None,
                    });
                }
            }
        }
    }

    // ── Step 9: Copy large files with unbuffered async I/O ──
    if !large_files.is_empty() && !cancel.load(Ordering::Relaxed) {
        tracing::info!(
            "Copying {} large files with unbuffered async I/O",
            large_files.len()
        );
        for entry in &large_files {
            if !stats.wait_while_paused(&cancel) {
                break;
            }
            let strategy = strategy::select(&src_drive, &dst_drive, entry);
            let dest_path = job.destination.join(&entry.relative_path);

            stats.update_current_file(Some(entry.relative_path.display().to_string()), Some(strategy));

            let result = match strategy {
                IoStrategy::UnbufferedAsync if !job.options.verify => {
                    match copy_native(entry, &dest_path, true, &stats, &cancel) {
                        Ok(res) => res,
                        Err(_) => break, // cancelled
                    }
                }
                IoStrategy::UnbufferedAsync => {
                    match copy_large::copy_unbuffered(entry, &dest_path, &job.options, &stats, &cancel) {
                        Ok(res) => res,
                        Err(e) => {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            tracing::warn!(
                                "Unbuffered copy failed for {}, falling back to buffered: {}",
                                entry.relative_path.display(),
                                e
                            );
                            match copy_single_file(entry, &dest_path, &job.options, &stats, IoStrategy::BufferedAsync, &cancel) {
                                Ok(res) => res,
                                Err(err) => {
                                    stats.files_failed.fetch_add(1, Ordering::Relaxed);
                                    CopyResult {
                                        entry: entry.clone(),
                                        status: CopyStatus::Failed(err.to_string()),
                                        duration_ms: 0,
                                        bytes_transferred: 0,
                                        source_hash: None,
                                        dest_hash: None,
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {
                    match copy_single_file(entry, &dest_path, &job.options, &stats, strategy, &cancel) {
                        Ok(res) => res,
                        Err(e) => {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            stats.files_failed.fetch_add(1, Ordering::Relaxed);
                            CopyResult {
                                entry: entry.clone(),
                                status: CopyStatus::Failed(e.to_string()),
                                duration_ms: 0,
                                bytes_transferred: 0,
                                source_hash: None,
                                dest_hash: None,
                            }
                        }
                    }
                }
            };
            results.push(result);
        }
    }

    // ── Step 10: Retry failed files with the plain buffered path ──
    if job.options.retry_count > 0 && !cancel.load(Ordering::Relaxed) {
        retry_failed(&mut results, job, &stats, &cancel);
    }

    // Stop background speed calculation
    is_done.store(true, Ordering::Relaxed);
    let _ = speed_thread.join();

    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Copy cancelled");
    }

    if job.options.move_files {
        remove_moved_sources(&mut results, &dirs, &job.source, &stats)?;
    }

    let elapsed = start.elapsed();
    tracing::info!(
        "Job complete in {:.2}s — {} files, {} errors",
        elapsed.as_secs_f64(),
        results.len(),
        results
            .iter()
            .filter(|r| matches!(r.status, CopyStatus::Failed(_)))
            .count()
    );

    Ok(results)
}

/// Attributes a copy keeps from its source, as Explorer does: read-only, hidden, system, archive.
const KEPT_ATTRIBUTES: u32 = 0x1 | 0x2 | 0x4 | 0x20;

/// Gives a finished copy its source's modified and created times and attributes, as Explorer
/// does, in one call on the open destination handle. IfNewer then compares like with like on
/// the next run. Best effort: the data is already copied.
fn finish_copy(file: &std::fs::File, entry: &FileEntry) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FileBasicInfo, SetFileInformationByHandle, FILE_BASIC_INFO};

    // Zero leaves a time or the attributes as they are.
    let info = FILE_BASIC_INFO {
        CreationTime: filetime(entry.created),
        LastAccessTime: 0,
        LastWriteTime: filetime(entry.modified),
        ChangeTime: 0,
        FileAttributes: entry.attributes & KEPT_ATTRIBUTES,
    };
    unsafe {
        let _ = SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&info as *const FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        );
    }
}

/// A time as a Windows FILETIME: 100-nanosecond intervals since 1601. Zero when unknown.
fn filetime(time: Option<std::time::SystemTime>) -> i64 {
    const UNIX_EPOCH_AS_FILETIME: i128 = 116_444_736_000_000_000;
    let intervals = |d: std::time::Duration| d.as_secs() as i128 * 10_000_000 + (d.subsec_nanos() / 100) as i128;
    let Some(time) = time else { return 0 };
    let filetime = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => UNIX_EPOCH_AS_FILETIME + intervals(after),
        Err(before) => UNIX_EPOCH_AS_FILETIME - intervals(before.duration()),
    };
    i64::try_from(filetime).ok().filter(|&t| t > 0).unwrap_or(0)
}

/// Creates or truncates a destination file. A read-only file is made writable first: a
/// destination is only written to when the user chose to replace it, and Explorer then
/// replaces read-only files too.
fn create_destination(path: &Path) -> std::io::Result<std::fs::File> {
    let error = match std::fs::File::create(path) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => error,
        result => return result,
    };
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.permissions().readonly() => {
            let mut permissions = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
            std::fs::File::create(path)
        }
        _ => Err(error),
    }
}

/// Copies the source's alternate data streams. The one that matters is Zone.Identifier, the
/// mark of a file downloaded from the internet that makes Windows warn before opening it:
/// Explorer keeps it, so a copy must not quietly drop that warning. Best effort, since FAT32
/// and exFAT drives have no streams. Call it before [`finish_copy`]: writing a stream would
/// change the copy's modified time.
fn copy_streams(source: &std::fs::File, source_path: &Path, dest_path: &Path) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FileStreamInfo, GetFileInformationByHandleEx, FILE_STREAM_INFO};

    // The records are 8-byte aligned. 4 KB holds the main stream and several named ones;
    // a file with more is asked again with room for many.
    let mut buffer = vec![0u64; 512];
    loop {
        let listed = unsafe {
            GetFileInformationByHandleEx(
                HANDLE(source.as_raw_handle()),
                FileStreamInfo,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
            )
        };
        match listed {
            Ok(()) => break,
            // ERROR_MORE_DATA
            Err(error) if error.code().0 as u32 == 0x8007_00EA && buffer.len() < 65_536 => {
                buffer = vec![0u64; 65_536];
            }
            Err(_) => return,
        }
    }

    let base = buffer.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    loop {
        // SAFETY: the system wrote whole records into `buffer`, chained by NextEntryOffset.
        let (next, name) = unsafe {
            let record = base.add(offset).cast::<FILE_STREAM_INFO>();
            let name = std::ptr::addr_of!((*record).StreamName).cast::<u16>();
            let len = (*record).StreamNameLength as usize / 2;
            ((*record).NextEntryOffset as usize, String::from_utf16_lossy(std::slice::from_raw_parts(name, len)))
        };
        // "::$DATA" is the file's own contents; a named stream is ":Zone.Identifier:$DATA".
        if let Some(stream) = name.strip_suffix(":$DATA").filter(|stream| stream.len() > 1) {
            let with_stream = |path: &Path| {
                let mut path = path.as_os_str().to_os_string();
                path.push(stream);
                PathBuf::from(path)
            };
            let copied = std::fs::File::open(with_stream(source_path)).and_then(|mut from| {
                std::io::copy(&mut from, &mut std::fs::File::create(with_stream(dest_path))?)
            });
            if let Err(error) = copied {
                tracing::debug!("Stream {} of {} not copied: {}", stream, source_path.display(), error);
            }
        }
        if next == 0 {
            break;
        }
        offset += next;
    }
}

/// Gives a newly created folder its source's hidden, system and read-only attributes.
fn set_folder_attributes(path: &Path, attributes: u32) {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES};
    use std::os::windows::ffi::OsStrExt;

    let kept = attributes & (0x1 | 0x2 | 0x4);
    if kept == 0 {
        return;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(kept));
    }
}

/// Give failed files up to `retry_count` more rounds, half a second apart, so a
/// file that was briefly locked or on a flaky share still gets copied. The pause
/// is per round, not per file, so many permanent failures cannot stall the job.
fn retry_failed(
    results: &mut [CopyResult],
    job: &CopyJob,
    stats: &Arc<JobStats>,
    cancel: &Arc<AtomicBool>,
) {
    for attempt in 1..=job.options.retry_count {
        // A folder that could not be read is reported once, not retried as a file.
        let retryable = |r: &CopyResult| matches!(r.status, CopyStatus::Failed(_)) && !r.entry.is_directory;
        if !results.iter().any(retryable) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        for result in results.iter_mut() {
            if !retryable(result) {
                continue;
            }
            if !stats.wait_while_paused(cancel) {
                return;
            }
            let dest_path = job.destination.join(&result.entry.relative_path);
            tracing::info!("Retry {} for {}", attempt, result.entry.relative_path.display());
            let failures_before = stats.files_failed.load(Ordering::Relaxed);
            match copy_single_file(&result.entry, &dest_path, &job.options, stats, IoStrategy::BufferedAsync, cancel) {
                Ok(retried) => {
                    // Count each file at most once: undo this attempt's own failure
                    // count, and on success the original one too.
                    let added = stats.files_failed.load(Ordering::Relaxed).saturating_sub(failures_before);
                    let succeeded = !matches!(retried.status, CopyStatus::Failed(_));
                    saturating_sub(&stats.files_failed, added + u64::from(succeeded));
                    *result = retried;
                }
                Err(_) => return, // cancelled
            }
        }
    }
}

/// Subtract from a shared counter without wrapping below zero.
fn saturating_sub(counter: &AtomicU64, amount: u64) {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current.saturating_sub(amount);
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

fn should_copy_entry(entry: &FileEntry, destination: &Path, mode: OverwriteMode) -> Result<bool> {
    let destination_metadata = match std::fs::metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };

    if destination_metadata.is_dir() {
        return Ok(false);
    }

    if is_same_file(&entry.source_path, destination) {
        return Ok(false);
    }

    match mode {
        OverwriteMode::Always => Ok(true),
        // Keep both has already renamed every entry whose destination was taken.
        OverwriteMode::Never | OverwriteMode::Ask | OverwriteMode::KeepBoth => Ok(false),
        OverwriteMode::IfNewer => {
            let source_modified = entry
                .modified
                .or_else(|| std::fs::metadata(&entry.source_path).ok()?.modified().ok());
            let destination_modified = destination_metadata.modified().ok();
            Ok(matches!(
                (source_modified, destination_modified),
                (Some(source), Some(destination)) if source > destination
            ))
        }
        OverwriteMode::IfDifferent => {
            if entry.size != destination_metadata.len() {
                return Ok(true);
            }
            Ok(verify::hash_file(&entry.source_path)? != verify::hash_file(destination)?)
        }
    }
}

/// Whether two paths name the same existing file.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Refuses to copy a folder into itself or into one of its own subfolders, as Explorer
/// does: the copy would end up nested inside the folder being copied.
pub fn check_not_inside_source(source: &Path, destination: &Path) -> Result<()> {
    let (Ok(source), Some(destination)) = (source.canonicalize(), resolve(destination)) else {
        return Ok(());
    };
    if source.is_dir() && destination.starts_with(&source) {
        let name = source.file_name().unwrap_or(source.as_os_str()).to_string_lossy();
        anyhow::bail!("Can't copy \"{name}\" into itself: the destination is inside that folder");
    }
    Ok(())
}

/// `path` made absolute, with its longest existing part canonicalized, so a destination
/// that does not exist yet still compares with a canonical source.
fn resolve(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return Some(missing.iter().rev().fold(canonical, |path, part| path.join(part)));
        }
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    }
}

/// Moves the whole source with a single rename, as Explorer does within one volume, when
/// nothing exists at the destination yet, so there is nothing to merge or overwrite.
/// `None` means fall back to copy and delete: across volumes, for example.
fn move_by_rename(
    job: &CopyJob,
    source_is_dir: bool,
    entries: &[FileEntry],
    stats: &JobStats,
) -> Option<Vec<CopyResult>> {
    let target = if source_is_dir {
        job.destination.clone()
    } else {
        job.destination.join(&entries.first()?.relative_path)
    };
    if std::fs::symlink_metadata(&target).is_ok() {
        return None;
    }
    std::fs::create_dir_all(target.parent()?).ok()?;
    std::fs::rename(&job.source, &target).ok()?;
    tracing::info!("Moved {} with a rename", job.source.display());

    let files: Vec<FileEntry> = entries.iter().filter(|e| !e.is_directory).cloned().collect();
    stats.files_done.fetch_add(files.len() as u64, Ordering::Relaxed);
    stats.bytes_done.fetch_add(files.iter().map(|e| e.size).sum(), Ordering::Relaxed);
    Some(
        files
            .into_iter()
            .map(|entry| CopyResult {
                bytes_transferred: entry.size,
                entry,
                status: CopyStatus::Success,
                duration_ms: 0,
                source_hash: None,
                dest_hash: None,
            })
            .collect(),
    )
}

/// A free relative path for `entry` when its destination is taken, or `None` when it is
/// free. The new name is "name - Copy.ext" when the destination is the source itself, as
/// Explorer names a copy made in the same folder, and "name (2).ext" otherwise, counting up.
fn keep_both_name(entry: &FileEntry, dest_root: &Path, claimed: &mut HashSet<String>) -> Option<PathBuf> {
    let dest_path = dest_root.join(&entry.relative_path);
    std::fs::symlink_metadata(&dest_path).ok()?;
    let as_copy = is_same_file(&entry.source_path, &dest_path);
    let name = entry.relative_path.file_name()?;
    let parent = entry.relative_path.parent().unwrap_or(Path::new(""));
    let first = if as_copy { 1 } else { 2 };
    let free = (first..)
        .map(|n| parent.join(numbered_name(name, n, as_copy, true)))
        .find(|candidate| {
            !claimed.contains(&claim_key(candidate))
                && std::fs::symlink_metadata(dest_root.join(candidate)).is_err()
        })?;
    claimed.insert(claim_key(&free));
    Some(free)
}

/// `name` with a number, as Explorer writes it: "name (2)", or with `as_copy` "name - Copy"
/// for 1 and "name - Copy (2)" after that. A file keeps its extension last; a folder name
/// is kept whole, dots included.
pub fn numbered_name(name: &OsStr, n: u32, as_copy: bool, is_file: bool) -> OsString {
    let path = Path::new(name);
    let (stem, extension) = match (is_file, path.file_stem(), path.extension()) {
        (true, Some(stem), Some(extension)) => (stem, Some(extension)),
        _ => (name, None),
    };
    let mut numbered = stem.to_os_string();
    numbered.push(match (as_copy, n) {
        (true, 1) => " - Copy".to_string(),
        (true, n) => format!(" - Copy ({n})"),
        (false, n) => format!(" ({n})"),
    });
    if let Some(extension) = extension {
        numbered.push(".");
        numbered.push(extension);
    }
    numbered
}

/// A path as a key for comparing names the way Windows does, ignoring case.
fn claim_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn remove_moved_sources(
    results: &mut [CopyResult],
    directories: &[FileEntry],
    source_root: &Path,
    stats: &JobStats,
) -> Result<()> {
    for result in results {
        if !matches!(result.status, CopyStatus::Success | CopyStatus::Verified) {
            continue;
        }

        if let Err(error) = std::fs::remove_file(&result.entry.source_path) {
            result.status = CopyStatus::Failed(format!(
                "Copied successfully but could not remove source: {error}"
            ));
            stats.files_failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    let mut source_directories: Vec<PathBuf> = directories
        .iter()
        .map(|entry| entry.source_path.clone())
        .collect();
    if std::fs::metadata(source_root).is_ok_and(|metadata| metadata.is_dir()) {
        source_directories.push(source_root.to_path_buf());
    }
    source_directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    source_directories.dedup();

    for directory in source_directories {
        match std::fs::remove_dir(&directory) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => {
                anyhow::bail!(
                    "Files were copied, but could not remove source directory {}: {error}",
                    directory.display()
                );
            }
        }
    }

    Ok(())
}

/// Copy a single file using the standard buffered approach.
/// Used for medium-sized files and as a fallback.
fn copy_single_file(
    entry: &FileEntry,
    dest_path: &Path,
    options: &CopyOptions,
    stats: &Arc<JobStats>,
    _strategy: IoStrategy,
    cancel: &Arc<AtomicBool>,
) -> Result<CopyResult> {
    let start = Instant::now();

    stats.update_current_file(Some(entry.relative_path.display().to_string()), Some(_strategy));

    // Ensure parent directory exists
    if let Some(parent) = dest_path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
        }
    }

    // Without verification Windows copies the file itself, which is faster (see `native`).
    // Verification needs the source's hash, so it reads and writes the file here instead.
    if !options.verify {
        return copy_native(entry, dest_path, false, stats, cancel);
    }

    // Use a reasonably large buffer for buffered copies
    let buf_size = if options.buffer_size > 0 {
        options.buffer_size
    } else {
        1024 * 1024 // 1 MB default
    };

    let source_hash: Option<u64>;

    // Perform the copy with our own buffered reader/writer for speed tracking
    match copy_with_buffer(entry, dest_path, buf_size, options.verify, stats, cancel) {
        Ok(hash) => {
            source_hash = hash;
            let elapsed = start.elapsed();
            let bytes = entry.size;

            // Update global stats
            stats.files_done.fetch_add(1, Ordering::Relaxed);

            let status = if options.verify {
                if cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("Copy cancelled");
                }
                // Re-read destination and verify hash
                match verify::hash_file(dest_path) {
                    Ok(dest_hash) => {
                        if source_hash == Some(dest_hash) {
                            CopyStatus::Verified
                        } else {
                            CopyStatus::Failed(format!(
                                "Hash mismatch: source={:016x}, dest={:016x}",
                                source_hash.unwrap_or(0),
                                dest_hash
                            ))
                        }
                    }
                    Err(e) => CopyStatus::Failed(format!("Verification read error: {}", e)),
                }
            } else {
                CopyStatus::Success
            };

            Ok(CopyResult {
                entry: entry.clone(),
                status,
                duration_ms: elapsed.as_millis() as u64,
                bytes_transferred: bytes,
                source_hash,
                dest_hash: None,
            })
        }
        Err(e) => {
            if cancel.load(Ordering::Relaxed) {
                return Err(e);
            }
            let elapsed = start.elapsed();
            stats.files_failed.fetch_add(1, Ordering::Relaxed);
            Ok(CopyResult {
                entry: entry.clone(),
                status: CopyStatus::Failed(e.to_string()),
                duration_ms: elapsed.as_millis() as u64,
                bytes_transferred: 0,
                source_hash: None,
                dest_hash: None,
            })
        }
    }
}

/// Copies one file with Windows' CopyFileExW (see `native`), reporting its bytes as they are
/// copied. `unbuffered` bypasses the system cache, for large files. A cancelled copy is an
/// error, as in the other copy paths; any other failure is a failed result.
fn copy_native(
    entry: &FileEntry,
    dest_path: &Path,
    unbuffered: bool,
    stats: &Arc<JobStats>,
    cancel: &Arc<AtomicBool>,
) -> Result<CopyResult> {
    let start = Instant::now();
    let mut progress = native::Progress { stats, cancel, size: entry.size, counted: 0 };
    let status = match native::copy_file(&entry.source_path, dest_path, unbuffered, Some(&mut progress)) {
        Ok(()) => {
            // Bytes the progress callback did not report, such as those of an empty file.
            stats.bytes_done.fetch_add(entry.size.saturating_sub(progress.counted), Ordering::Relaxed);
            stats.files_done.fetch_add(1, Ordering::Relaxed);
            CopyStatus::Success
        }
        Err(_) if cancel.load(Ordering::Relaxed) => anyhow::bail!("Copy cancelled"),
        Err(error) => {
            stats.files_failed.fetch_add(1, Ordering::Relaxed);
            CopyStatus::Failed(error.to_string())
        }
    };
    let succeeded = matches!(status, CopyStatus::Success);
    Ok(CopyResult {
        entry: entry.clone(),
        status,
        duration_ms: start.elapsed().as_millis() as u64,
        bytes_transferred: if succeeded { entry.size } else { 0 },
        source_hash: None,
        dest_hash: None,
    })
}

/// Low-level buffered copy with optional xxHash3 computation.
fn copy_with_buffer(
    entry: &FileEntry,
    dst: &Path,
    buf_size: usize,
    compute_hash: bool,
    stats: &Arc<JobStats>,
    cancel: &Arc<AtomicBool>,
) -> Result<Option<u64>> {
    use std::fs::File;
    use std::io::{Read, Write};
    use xxhash_rust::xxh3::Xxh3;

    let mut reader = File::open(&entry.source_path)?;
    let mut writer = create_destination(dst)?;
    let mut buffer = vec![0u8; buf_size];

    let mut hasher = if compute_hash {
        Some(Xxh3::new())
    } else {
        None
    };

    let mut copied = 0u64;
    let result: Result<()> = (|| {
        loop {
            if !stats.wait_while_paused(cancel) {
                anyhow::bail!("Copy cancelled");
            }
            let bytes_read = reader.read(&mut buffer)?;
            if bytes_read == 0 {
                break;
            }

            if let Some(ref mut h) = hasher {
                h.update(&buffer[..bytes_read]);
            }

            writer.write_all(&buffer[..bytes_read])?;

            // Update bytes_done for real-time progress
            stats.bytes_done.fetch_add(bytes_read as u64, Ordering::Relaxed);
            copied += bytes_read as u64;
        }

        writer.flush()?;
        copy_streams(&reader, &entry.source_path, dst);
        finish_copy(&writer, entry);
        Ok(())
    })();

    if let Err(error) = result {
        // A partial file would look newer than its source and be skipped by IfNewer.
        // Its bytes are taken back out of the progress total so a fallback copy
        // does not count them twice.
        drop(writer);
        let _ = std::fs::remove_file(dst);
        stats.bytes_done.fetch_sub(copied, Ordering::Relaxed);
        return Err(error);
    }

    Ok(hasher.map(|h| h.digest()))
}
