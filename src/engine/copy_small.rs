//! # HyperCopy — Small File Batch Copy
//!
//! Optimized copy path for many small files (< 64 KB).
//! Instead of opening/reading/writing each file sequentially,
//! we process them in parallel using a scoped thread pool.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;

use crate::types::*;

/// Copy a batch of small files efficiently.
///
/// Strategy: Process files in parallel using scoped threads.
/// Threads pull files from a shared work index using atomic operations.
pub fn copy_batch(
    files: &[FileEntry],
    dest_root: &Path,
    options: &CopyOptions,
    stats: &Arc<JobStats>,
    cancel: &Arc<AtomicBool>,
) -> Result<Vec<CopyResult>> {
    let num_threads = if options.thread_count > 0 {
        options.thread_count.min(64)
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8)
            .min(16) // Limit parallel threads to avoid system handle limits
    };

    let next_file_idx = AtomicUsize::new(0);

    let results = std::thread::scope(|s| {
        let mut thread_handles = Vec::with_capacity(num_threads);
        for _ in 0..num_threads {
            let handle = s.spawn(|| {
                let mut local_results = Vec::new();
                let mut buffer = Vec::with_capacity(128 * 1024); // Pre-allocate 128 KB warm buffer
                loop {
                    if !stats.wait_while_paused(cancel) {
                        break;
                    }
                    let idx = next_file_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= files.len() {
                        break;
                    }
                    let entry = &files[idx];
                    let dest_path = dest_root.join(&entry.relative_path);

                    // Rate-limit current file updates in stats to avoid lock contention
                    if idx % 128 == 0 {
                        stats.update_current_file(
                            Some(entry.relative_path.display().to_string()),
                            Some(IoStrategy::BatchSmallFiles),
                        );
                    }

                    let result = copy_single_small(entry, &dest_path, &mut buffer, options, stats);
                    local_results.push(result);
                }
                local_results
            });
            thread_handles.push(handle);
        }

        let mut all_results = Vec::with_capacity(files.len());
        for handle in thread_handles {
            if let Ok(res) = handle.join() {
                all_results.extend(res);
            }
        }
        all_results
    });

    Ok(results)
}

/// Copy a single small file. Without verification Windows copies it (see `native`): about
/// 2.5 times faster per file than reading and writing it here. Verification needs the
/// source's hash, so it reads the file into a pre-allocated reusable buffer instead.
fn copy_single_small(
    entry: &FileEntry,
    dest_path: &Path,
    buffer: &mut Vec<u8>,
    options: &CopyOptions,
    stats: &Arc<JobStats>,
) -> CopyResult {
    let start = Instant::now();
    if !options.verify {
        return copy_small_native(entry, dest_path, stats, start);
    }
    buffer.clear();

    // Read the file into our pre-allocated reusable buffer
    let read_result = std::fs::File::open(&entry.source_path).and_then(|mut f| {
        use std::io::Read;
        f.read_to_end(buffer)?;
        Ok(f)
    });

    match read_result {
        Ok(source) => {
            // Compute hash if verification is enabled
            let source_hash = if options.verify {
                Some(xxhash_rust::xxh3::xxh3_64(buffer))
            } else {
                None
            };

            // Write the file from our buffer and stamp the source's times and attributes
            // on the same handle, so small files cost no extra open.
            let write = |buffer: &[u8]| {
                super::create_destination(dest_path).and_then(|mut f| {
                    use std::io::Write;
                    f.write_all(buffer)?;
                    super::copy_streams(&source, &entry.source_path, dest_path);
                    super::finish_copy(&f, entry);
                    Ok(())
                })
            };

            // Optimistic path
            let mut write_result = write(buffer);

            // Fallback: if parent directory does not exist, create it and retry write
            if let Err(ref e) = write_result {
                if e.kind() == std::io::ErrorKind::NotFound {
                    if let Some(parent) = dest_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                        write_result = write(buffer);
                    }
                }
            }

            match write_result {
                Ok(()) => {
                    let elapsed = start.elapsed();
                    let bytes = buffer.len() as u64;

                    // Verify if requested
                    let status = if options.verify {
                        match std::fs::read(dest_path) {
                            Ok(dest_data) => {
                                let dest_hash = xxhash_rust::xxh3::xxh3_64(&dest_data);
                                if source_hash == Some(dest_hash) {
                                    CopyStatus::Verified
                                } else {
                                    CopyStatus::Failed("Hash mismatch after copy".into())
                                }
                            }
                            Err(e) => CopyStatus::Failed(format!("Verify read failed: {}", e)),
                        }
                    } else {
                        CopyStatus::Success
                    };

                    // Update stats using lock-free atomics
                    stats.files_done.fetch_add(1, Ordering::Relaxed);
                    stats.bytes_done.fetch_add(bytes, Ordering::Relaxed);

                    CopyResult {
                        entry: entry.clone(),
                        status,
                        duration_ms: elapsed.as_millis() as u64,
                        bytes_transferred: bytes,
                        source_hash,
                        dest_hash: None,
                    }
                }
                Err(e) => {
                    let elapsed = start.elapsed();
                    stats.files_failed.fetch_add(1, Ordering::Relaxed);
                    CopyResult {
                        entry: entry.clone(),
                        status: CopyStatus::Failed(format!("Write failed: {}", e)),
                        duration_ms: elapsed.as_millis() as u64,
                        bytes_transferred: 0,
                        source_hash,
                        dest_hash: None,
                    }
                }
            }
        }
        Err(e) => {
            let elapsed = start.elapsed();
            stats.files_failed.fetch_add(1, Ordering::Relaxed);
            CopyResult {
                entry: entry.clone(),
                status: CopyStatus::Failed(format!("Read failed: {}", e)),
                duration_ms: elapsed.as_millis() as u64,
                bytes_transferred: 0,
                source_hash: None,
                dest_hash: None,
            }
        }
    }
}

fn copy_small_native(entry: &FileEntry, dest_path: &Path, stats: &Arc<JobStats>, start: Instant) -> CopyResult {
    let mut copied = super::native::copy_file(&entry.source_path, dest_path, false, None);
    // Folders are created before the copy starts, so a missing one is rare; create it and retry.
    if matches!(&copied, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        if let Some(parent) = dest_path.parent().filter(|parent| !parent.exists()) {
            if std::fs::create_dir_all(parent).is_ok() {
                copied = super::native::copy_file(&entry.source_path, dest_path, false, None);
            }
        }
    }
    let (status, bytes_transferred) = match copied {
        Ok(()) => {
            stats.files_done.fetch_add(1, Ordering::Relaxed);
            stats.bytes_done.fetch_add(entry.size, Ordering::Relaxed);
            (CopyStatus::Success, entry.size)
        }
        Err(e) => {
            stats.files_failed.fetch_add(1, Ordering::Relaxed);
            (CopyStatus::Failed(format!("Copy failed: {e}")), 0)
        }
    };
    CopyResult {
        entry: entry.clone(),
        status,
        duration_ms: start.elapsed().as_millis() as u64,
        bytes_transferred,
        source_hash: None,
        dest_hash: None,
    }
}
