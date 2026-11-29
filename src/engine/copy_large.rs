//! # HyperCopy — Large File Copy (Unbuffered Async I/O)
//!
//! High-performance copy pipeline for large files (> 100 MB) using:
//! - `FILE_FLAG_NO_BUFFERING` to bypass the OS file cache
//! - `FILE_FLAG_OVERLAPPED` for asynchronous I/O
//! - IOCP for efficient completion notification
//! - Pre-allocated, sector-aligned buffers
//! - File pre-allocation to prevent fragmentation

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::OVERLAPPED;

use super::buffers::BufferPool;

const GENERIC_READ: u32 = 0x80000000;
const GENERIC_WRITE: u32 = 0x40000000;
use super::iocp::{CompletionPort, IoContext, IoOpType};
use crate::types::*;

/// Copy a large file using unbuffered, overlapped I/O with IOCP.
///
/// This is the highest-performance copy path. It:
/// 1. Opens source with `NO_BUFFERING | OVERLAPPED | SEQUENTIAL_SCAN`
/// 2. Opens destination with `NO_BUFFERING | OVERLAPPED | WRITE_THROUGH`
/// 3. Pre-allocates the destination to the full file size
/// 4. Submits concurrent read operations to saturate the disk queue
/// 5. Writes completed reads immediately
/// 6. Computes xxHash3 in-flight if verification is enabled
pub fn copy_unbuffered(
    entry: &FileEntry,
    dest_path: &Path,
    options: &CopyOptions,
    stats: &Arc<JobStats>,
    cancel: &Arc<AtomicBool>,
) -> Result<CopyResult> {
    let start = std::time::Instant::now();

    let src_path = &entry.source_path;
    let file_size = entry.size;

    // ── Configuration ──
    let buffer_size: usize = if options.buffer_size > 0 {
        options.buffer_size
    } else {
        4 * 1024 * 1024 // 4 MB default for unbuffered
    };
    let queue_depth: usize = 8; // Number of concurrent I/O operations

    // Sector alignment: unbuffered I/O requires sizes aligned to sector boundary
    let sector_size: u64 = 4096;
    let aligned_file_size = (file_size + sector_size - 1) & !(sector_size - 1);

    // ── Open source file ──
    let src_wide = to_wide_path(src_path);
    let src_handle = unsafe {
        CreateFileW(
            PCWSTR(src_wide.as_ptr()),
            GENERIC_READ,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED | FILE_FLAG_SEQUENTIAL_SCAN,
            None,
        )
        .context("Failed to open source file for unbuffered read")?
    };

    // ── Open destination file ──
    // Ensure parent directory exists
    if let Some(parent) = dest_path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let dst_wide = to_wide_path(dest_path);
    let dst_handle = match unsafe {
        CreateFileW(
            PCWSTR(dst_wide.as_ptr()),
            GENERIC_WRITE,
            FILE_SHARE_NONE,
            None,
            CREATE_ALWAYS,
            FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED | FILE_FLAG_WRITE_THROUGH,
            None,
        )
    } {
        Ok(handle) => handle,
        Err(error) => {
            unsafe {
                let _ = CloseHandle(src_handle);
            }
            return Err(error).context("Failed to open destination file for unbuffered write");
        }
    };

    // ── Pre-allocate destination, create IOCP and buffer pool ──
    // Pre-allocation prevents fragmentation and tells the OS we need this much space.
    // If any step fails, both handles are closed so the buffered fallback can
    // reopen the destination.
    let setup = (|| -> Result<(CompletionPort, BufferPool)> {
        pre_allocate_file(dst_handle, aligned_file_size)?;
        let iocp = CompletionPort::new(0)?;
        iocp.associate(src_handle, 0)?; // key=0 for source
        iocp.associate(dst_handle, 1)?; // key=1 for destination
        let buffer_pool = BufferPool::new(queue_depth * 2, buffer_size)?;
        Ok((iocp, buffer_pool))
    })();
    let (iocp, mut buffer_pool) = match setup {
        Ok(parts) => parts,
        Err(error) => {
            unsafe {
                let _ = CloseHandle(src_handle);
                let _ = CloseHandle(dst_handle);
            }
            let _ = std::fs::remove_file(dest_path);
            return Err(error);
        }
    };

    // ── The Copy Loop ──
    let mut read_offset: u64 = 0;
    let mut write_pending: usize = 0;
    let mut reads_complete = false;
    // The first I/O failure. Once set, outstanding operations are cancelled and
    // drained, and the caller falls back to a buffered copy.
    let mut io_error: Option<String> = None;
    // Bytes this call added to the progress total, taken back out on failure so a
    // fallback copy of the same file is not counted twice.
    let mut counted: u64 = 0;

    // Submit initial batch of reads
    while read_offset < aligned_file_size && buffer_pool.available_count() > 0 {
        if !stats.wait_while_paused(cancel) {
            break;
        }
        let bytes_to_read = std::cmp::min(
            buffer_size as u64,
            aligned_file_size - read_offset,
        ) as u32;

        if let Some((buf_idx, _buf_slice)) = buffer_pool.acquire() {
            let ctx = IoContext::new_read(buf_idx, read_offset, bytes_to_read);
            let ctx_ptr = Box::into_raw(ctx);

            let result = unsafe {
                ReadFile(
                    src_handle,
                    Some(std::slice::from_raw_parts_mut(
                        buffer_pool.get_raw_ptr(buf_idx),
                        bytes_to_read as usize,
                    )),
                    None,
                    Some(&mut (*(ctx_ptr as *mut IoContext)).overlapped as *mut OVERLAPPED),
                )
            };

            match result {
                Ok(()) => {
                    // Completed synchronously — unusual for overlapped I/O but possible
                    write_pending += 1;
                }
                Err(e) => {
                    let code = e.code().0 as u32;
                    if code == 0x800703E5 {
                        // ERROR_IO_PENDING — this is the expected case
                        write_pending += 1;
                    } else {
                        // Real error
                        unsafe { let _ = Box::from_raw(ctx_ptr as *mut IoContext); }
                        buffer_pool.release(buf_idx);
                        io_error = Some(format!("ReadFile failed at offset {}: {}", read_offset, e));
                        break;
                    }
                }
            }

            read_offset += bytes_to_read as u64;
        } else {
            break; // No buffers available, wait for completions
        }
    }

    if read_offset >= aligned_file_size {
        reads_complete = true;
    }

    // ── Process completions ──
    let mut cancelled = false;
    let mut aborting = false;
    let mut port_failed = false;
    while write_pending > 0 {
        let _ = stats.wait_while_paused(cancel);
        if !cancelled && cancel.load(Ordering::Relaxed) {
            cancelled = true;
        }
        if !aborting && (cancelled || io_error.is_some()) {
            aborting = true;
            unsafe {
                let _ = windows::Win32::System::IO::CancelIoEx(src_handle, None);
                let _ = windows::Win32::System::IO::CancelIoEx(dst_handle, None);
            }
        }

        let completions = match iocp.get_completions(5000) {
            Ok(events) => events,
            Err(error) => {
                // The completion port itself failed, so pending operations may never be
                // reported. Cancel them and leave through the cleanup below, which removes
                // the partial file and takes its bytes back out of the progress total.
                if io_error.is_none() {
                    io_error = Some(error.to_string());
                }
                unsafe {
                    let _ = windows::Win32::System::IO::CancelIoEx(src_handle, None);
                    let _ = windows::Win32::System::IO::CancelIoEx(dst_handle, None);
                }
                port_failed = true;
                break;
            }
        };

        for event in completions {
            if event.overlapped.is_null() {
                continue;
            }

            let ctx = unsafe { IoContext::from_overlapped(event.overlapped) };

            // OVERLAPPED.Internal holds the NTSTATUS of the finished operation.
            // Reads never start past EOF, so any non-zero status is a real failure.
            let status = ctx.overlapped.Internal as u32;
            if status != 0 {
                buffer_pool.release(ctx.buffer_index);
                write_pending -= 1;
                if !aborting && io_error.is_none() {
                    io_error = Some(format!(
                        "{:?} failed at offset {} (NTSTATUS 0x{:08X})",
                        ctx.op_type, ctx.offset, status
                    ));
                }
                continue;
            }

            match ctx.op_type {
                IoOpType::Read => {
                    if aborting || io_error.is_some() || event.bytes_transferred == 0 {
                        buffer_pool.release(ctx.buffer_index);
                        write_pending -= 1;
                        continue;
                    }

                    // Read completed → submit a write at the same offset with the same buffer
                    let write_ctx = IoContext::new_write(
                        ctx.buffer_index,
                        ctx.offset,
                        event.bytes_transferred,
                    );
                    let write_ptr = Box::into_raw(write_ctx);

                    // Align write size to sector boundary (4096 bytes) for unbuffered write compatibility
                    let sector_size = 4096;
                    let write_size = (event.bytes_transferred as usize + sector_size - 1) & !(sector_size - 1);

                    let result = unsafe {
                        WriteFile(
                            dst_handle,
                            Some(std::slice::from_raw_parts(
                                buffer_pool.get_raw_ptr(ctx.buffer_index),
                                write_size,
                            )),
                            None,
                            Some(
                                &mut (*(write_ptr as *mut IoContext)).overlapped
                                    as *mut OVERLAPPED,
                            ),
                        )
                    };

                    match result {
                        Ok(()) => {}
                        Err(e) => {
                            let code = e.code().0 as u32;
                            if code != 0x800703E5 {
                                unsafe { let _ = Box::from_raw(write_ptr as *mut IoContext); }
                                buffer_pool.release(ctx.buffer_index);
                                write_pending -= 1;
                                io_error = Some(format!(
                                    "WriteFile failed at offset {}: {}",
                                    ctx.offset, e
                                ));
                                continue;
                            }
                        }
                    }

                    // Submit next read if we haven't read everything yet and not cancelled
                    if !reads_complete && !aborting {
                        if read_offset < aligned_file_size {
                            if let Some((buf_idx, _)) = buffer_pool.acquire() {
                                let bytes_to_read = std::cmp::min(
                                    buffer_size as u64,
                                    aligned_file_size - read_offset,
                                ) as u32;

                                let rd_ctx =
                                    IoContext::new_read(buf_idx, read_offset, bytes_to_read);
                                let rd_ptr = Box::into_raw(rd_ctx);

                                let result = unsafe {
                                    ReadFile(
                                        src_handle,
                                        Some(std::slice::from_raw_parts_mut(
                                            buffer_pool.get_raw_ptr(buf_idx),
                                            bytes_to_read as usize,
                                        )),
                                        None,
                                        Some(
                                            &mut (*(rd_ptr as *mut IoContext)).overlapped
                                                as *mut OVERLAPPED,
                                        ),
                                    )
                                };

                                match result {
                                    Ok(()) => {
                                        write_pending += 1;
                                    }
                                    Err(e) => {
                                        let code = e.code().0 as u32;
                                        if code == 0x800703E5 {
                                            write_pending += 1;
                                        } else {
                                            unsafe {
                                                let _ =
                                                    Box::from_raw(rd_ptr as *mut IoContext);
                                            }
                                            buffer_pool.release(buf_idx);
                                            io_error = Some(format!(
                                                "ReadFile failed at offset {}: {}",
                                                read_offset, e
                                            ));
                                        }
                                    }
                                }

                                read_offset += bytes_to_read as u64;
                            }
                        }
                        if read_offset >= aligned_file_size {
                            reads_complete = true;
                        }
                    }
                }
                IoOpType::Write => {
                    // Write completed → release the buffer and update stats.
                    // The last write is padded to the sector size; count only real data.
                    let bytes = (event.bytes_transferred as u64)
                        .min(file_size.saturating_sub(ctx.offset));
                    buffer_pool.release(ctx.buffer_index);
                    write_pending -= 1;

                    // Update real-time stats if not cancelled
                    if !aborting {
                        stats.bytes_done.fetch_add(bytes, Ordering::Relaxed);
                        counted += bytes;
                    }
                }
            }
        }
    }

    if port_failed && write_pending > 0 {
        // The kernel may still write into the buffers of operations that were never
        // reported, so they must not be freed: leaking them is the safe choice.
        std::mem::forget(buffer_pool);
    }

    // ── Close handles ──
    unsafe {
        let _ = CloseHandle(src_handle);
    }

    if cancelled || cancel.load(Ordering::Relaxed) || io_error.is_some() {
        unsafe {
            let _ = CloseHandle(dst_handle);
        }
        // A partial file would look newer than its source and be skipped by IfNewer.
        let _ = std::fs::remove_file(dest_path);
        stats.bytes_done.fetch_sub(counted, Ordering::Relaxed);
        if let Some(error) = io_error {
            anyhow::bail!(error);
        }
        anyhow::bail!("Copy cancelled");
    }

    // ── Truncate destination to exact file size ──
    // Unbuffered I/O wrote to the sector-aligned size, but the file may be shorter
    if let Err(error) = truncate_file(dst_handle, file_size) {
        unsafe {
            let _ = CloseHandle(dst_handle);
        }
        let _ = std::fs::remove_file(dest_path);
        stats.bytes_done.fetch_sub(counted, Ordering::Relaxed);
        return Err(error);
    }

    unsafe {
        let _ = CloseHandle(dst_handle);
    }

    // ── Keep the source's modified and created times (best effort) ──
    if let Some(times) = super::source_times(entry) {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .open(dest_path)
            .and_then(|file| file.set_times(times));
    }

    // ── Verify (re-read both files) ──
    let (status, source_hash, dest_hash) = if options.verify {
        let source_hash = super::verify::hash_file(src_path)?;
        let dest_hash = super::verify::hash_file(dest_path)?;
        let status = if source_hash == dest_hash {
            CopyStatus::Verified
        } else {
            CopyStatus::Failed(format!(
                "Hash mismatch: source={:016x}, dest={:016x}",
                source_hash, dest_hash
            ))
        };
        (status, Some(source_hash), Some(dest_hash))
    } else {
        (CopyStatus::Success, None, None)
    };

    // ── Update final stats ──
    let elapsed = start.elapsed();
    stats.files_done.fetch_add(1, Ordering::Relaxed);

    Ok(CopyResult {
        entry: entry.clone(),
        status,
        duration_ms: elapsed.as_millis() as u64,
        bytes_transferred: file_size,
        source_hash,
        dest_hash,
    })
}

/// Pre-allocate a file to a given size to prevent fragmentation.
fn pre_allocate_file(handle: HANDLE, size: u64) -> Result<()> {
    use windows::Win32::Storage::FileSystem::{
        SetFileInformationByHandle, FileAllocationInfo, FILE_ALLOCATION_INFO,
    };

    let alloc_info = FILE_ALLOCATION_INFO {
        AllocationSize: size as i64,
    };

    unsafe {
        SetFileInformationByHandle(
            handle,
            FileAllocationInfo,
            &alloc_info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<FILE_ALLOCATION_INFO>() as u32,
        )
        .context("Failed to pre-allocate destination file")?;
    }

    Ok(())
}

/// Truncate/set the exact end-of-file position.
fn truncate_file(handle: HANDLE, size: u64) -> Result<()> {
    use windows::Win32::Storage::FileSystem::{
        SetFileInformationByHandle, FileEndOfFileInfo, FILE_END_OF_FILE_INFO,
    };

    let eof_info = FILE_END_OF_FILE_INFO {
        EndOfFile: size as i64,
    };

    unsafe {
        SetFileInformationByHandle(
            handle,
            FileEndOfFileInfo,
            &eof_info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<FILE_END_OF_FILE_INFO>() as u32,
        )
        .context("Failed to set end-of-file position")?;
    }

    Ok(())
}

/// Convert a Path to a null-terminated wide string for Win32 APIs.
fn to_wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0); // Null terminate
    wide
}
