//! # HyperCopy — Copying through Windows' own CopyFileExW
//!
//! On current Windows the copy runs inside the kernel, so file system filters such as
//! Microsoft Defender can tell that the new file is a copy of one they already scanned and
//! skip scanning it again. Measured on 15,000 small files from one NVMe drive to another:
//! 229 µs per file on one thread, against 590 µs for reading and writing each file
//! ourselves, and 92 µs per file on 8 threads. It also keeps attributes, alternate data
//! streams (such as the "downloaded from the internet" mark) and both file times.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, SetFileAttributesW, COPYFILE_FLAGS, COPYPROGRESSROUTINE_PROGRESS,
    COPY_FILE_NO_BUFFERING, FILE_ATTRIBUTE_NORMAL, LPPROGRESS_ROUTINE_CALLBACK_REASON,
    PROGRESS_CANCEL, PROGRESS_CONTINUE,
};

use crate::types::JobStats;

/// Live progress for one file: its bytes are added to the job as they are copied, and the
/// copy waits while the job is paused and stops when it is cancelled.
pub(crate) struct Progress<'a> {
    pub stats: &'a JobStats,
    pub cancel: &'a AtomicBool,
    /// The file's size; alternate streams are copied too but not counted.
    pub size: u64,
    /// Bytes of this file already added to `stats.bytes_done`.
    pub counted: u64,
}

/// Copies `src` over `dst`. A read-only, hidden or system destination is made replaceable
/// first: a destination is only written when the user chose to replace it, and Explorer
/// replaces such files too. `unbuffered` bypasses the system cache, for large files.
///
/// With `progress`, bytes are reported as they are copied and taken back out if the copy
/// fails or is cancelled. Windows deletes a partial copy itself.
pub(crate) fn copy_file(
    src: &Path,
    dst: &Path,
    unbuffered: bool,
    mut progress: Option<&mut Progress>,
) -> std::io::Result<()> {
    match copy_once(src, dst, unbuffered, progress.as_deref_mut()) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && make_replaceable(dst) => {
            copy_once(src, dst, unbuffered, progress)
        }
        result => result,
    }
}

fn copy_once(src: &Path, dst: &Path, unbuffered: bool, progress: Option<&mut Progress>) -> std::io::Result<()> {
    let (src_w, dst_w) = (wide(src), wide(dst));
    let flags = if unbuffered { COPY_FILE_NO_BUFFERING } else { COPYFILE_FLAGS(0) };
    let (routine, data) = match progress {
        Some(progress) => (Some(on_progress as _), Some(progress as *mut Progress as *const c_void)),
        None => (None, None),
    };
    let result = unsafe { CopyFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), routine, data, None, flags) };
    if let Err(error) = result {
        if let Some(data) = data {
            let progress = unsafe { &mut *(data as *mut Progress) };
            progress.stats.bytes_done.fetch_sub(progress.counted, Ordering::Relaxed);
            progress.counted = 0;
        }
        // A Win32 error arrives as the HRESULT 0x8007xxxx.
        return Err(std::io::Error::from_raw_os_error(error.code().0 & 0xFFFF));
    }
    Ok(())
}

/// Called by CopyFileExW after each chunk: counts the new bytes, waits while the job is
/// paused, and asks Windows to stop (and delete the partial copy) once it is cancelled.
unsafe extern "system" fn on_progress(
    _total_size: i64,
    transferred: i64,
    _stream_size: i64,
    _stream_transferred: i64,
    _stream_number: u32,
    _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _source: HANDLE,
    _destination: HANDLE,
    data: *const c_void,
) -> COPYPROGRESSROUTINE_PROGRESS {
    // SAFETY: `data` is the `Progress` that copy_once passed for this call.
    let progress = unsafe { &mut *(data as *mut Progress) };
    let transferred = (transferred.max(0) as u64).min(progress.size);
    if transferred > progress.counted {
        progress.stats.bytes_done.fetch_add(transferred - progress.counted, Ordering::Relaxed);
        progress.counted = transferred;
    }
    if progress.stats.wait_while_paused(progress.cancel) {
        PROGRESS_CONTINUE
    } else {
        PROGRESS_CANCEL
    }
}

/// Clears read-only, hidden and system on an existing destination so it can be replaced.
fn make_replaceable(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let blocking = 0x1 | 0x2 | 0x4;
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.file_attributes() & blocking != 0 => {
            let path_w = wide(path);
            unsafe { SetFileAttributesW(PCWSTR(path_w.as_ptr()), FILE_ATTRIBUTE_NORMAL).is_ok() }
        }
        _ => false,
    }
}

/// A null-terminated path in the `\\?\` form, which Win32 functions accept past 260
/// characters. (Rust's own file functions do this conversion themselves.)
fn wide(path: &Path) -> Vec<u16> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let starts = |prefix: &str| text.starts_with(&prefix.encode_utf16().collect::<Vec<_>>());
    let mut wide: Vec<u16> = if starts(r"\\?\") || starts(r"\\.\") {
        text
    } else if starts(r"\\") {
        r"\\?\UNC\".encode_utf16().chain(text[2..].iter().copied()).collect()
    } else if text.get(1) == Some(&(':' as u16)) {
        r"\\?\".encode_utf16().chain(text).collect()
    } else {
        text
    };
    wide.push(0);
    wide
}

