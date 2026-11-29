//! # HyperCopy — IOCP Event Loop
//!
//! Low-level I/O Completion Port (IOCP) wrapper for managing asynchronous
//! file operations on Windows. This is the foundation of our async I/O pipeline.


use anyhow::{Context, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::IO::{
    CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY,
};

/// Maximum number of completion entries to dequeue per call.
/// Using the `Ex` variant to dequeue multiple at once reduces syscall overhead.
const MAX_DEQUEUE_BATCH: u32 = 64;

/// Represents an I/O Completion Port.
pub struct CompletionPort {
    handle: HANDLE,
}

impl CompletionPort {
    /// Create a new I/O Completion Port.
    ///
    /// `concurrent_threads` specifies the maximum number of threads that can
    /// concurrently process completions. 0 = one per CPU core.
    pub fn new(concurrent_threads: u32) -> Result<Self> {
        let handle = unsafe {
            CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, concurrent_threads)
                .context("Failed to create I/O Completion Port")?
        };
        Ok(Self { handle })
    }

    /// Associate a file handle with this completion port.
    ///
    /// `completion_key` is a user-defined value that will be returned when
    /// I/O operations on this handle complete. Use it to identify which file
    /// the completion belongs to.
    pub fn associate(&self, file_handle: HANDLE, completion_key: usize) -> Result<()> {
        unsafe {
            CreateIoCompletionPort(file_handle, Some(self.handle), completion_key, 0)
                .context("Failed to associate file handle with IOCP")?;
        }
        Ok(())
    }

    /// Wait for and dequeue completed I/O operations.
    ///
    /// Returns a vector of `CompletionEvent` entries. Blocks until at least one
    /// completion is available, or the timeout expires.
    ///
    /// Uses `GetQueuedCompletionStatusEx` to dequeue up to 64 completions
    /// in a single syscall — this is a key performance advantage over the
    /// non-Ex variant.
    pub fn get_completions(&self, timeout_ms: u32) -> Result<Vec<CompletionEvent>> {
        let mut entries: [OVERLAPPED_ENTRY; MAX_DEQUEUE_BATCH as usize] =
            [unsafe { std::mem::zeroed() }; MAX_DEQUEUE_BATCH as usize];
        let mut num_entries: u32 = 0;

        let ok = unsafe {
            GetQueuedCompletionStatusEx(
                self.handle,
                &mut entries[..],
                &mut num_entries,
                timeout_ms,
                false, // Don't use alertable wait
            )
        };

        match ok {
            Ok(()) => {
                let events: Vec<CompletionEvent> = entries[..num_entries as usize]
                    .iter()
                    .map(|entry| CompletionEvent {
                        completion_key: entry.lpCompletionKey,
                        bytes_transferred: entry.dwNumberOfBytesTransferred,
                        overlapped: entry.lpOverlapped,
                    })
                    .collect();
                Ok(events)
            }
            Err(e) => {
                // WAIT_TIMEOUT is not an error — it just means no completions yet.
                // The windows crate reports Win32 errors as HRESULTs, so WAIT_TIMEOUT (258)
                // arrives as 0x80070102; comparing with 258 alone never matched.
                let code = e.code().0 as u32;
                if code == 0x8007_0102 || code == 258 {
                    Ok(Vec::new())
                } else {
                    Err(anyhow::anyhow!("GetQueuedCompletionStatusEx failed: {}", e))
                }
            }
        }
    }

    /// Returns the raw HANDLE for use with Win32 API calls.
    pub fn handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for CompletionPort {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

// SAFETY: CompletionPort wraps an OS handle that is safe to send between threads.
unsafe impl Send for CompletionPort {}
unsafe impl Sync for CompletionPort {}

/// A completed I/O operation returned from the completion port.
#[derive(Debug)]
pub struct CompletionEvent {
    /// The user-defined key associated with the file handle.
    pub completion_key: usize,
    /// Number of bytes transferred in this operation.
    pub bytes_transferred: u32,
    /// Pointer to the OVERLAPPED structure used for this operation.
    pub overlapped: *mut OVERLAPPED,
}

// SAFETY: The raw pointer is only used to identify the operation context.
unsafe impl Send for CompletionEvent {}

/// Context structure that wraps an OVERLAPPED with user data.
///
/// This must be heap-allocated and pinned — the kernel writes to the OVERLAPPED
/// structure directly, so it must not move in memory while an I/O is in flight.
#[repr(C)]
pub struct IoContext {
    /// The OVERLAPPED structure — MUST be the first field for pointer casting.
    pub overlapped: OVERLAPPED,
    /// Which buffer slot this operation is using (index into the buffer pool).
    pub buffer_index: usize,
    /// Whether this is a read or write operation.
    pub op_type: IoOpType,
    /// The file offset for this operation.
    pub offset: u64,
    /// Expected number of bytes for this operation.
    pub expected_bytes: u32,
}

/// Type of I/O operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoOpType {
    Read,
    Write,
}

impl IoContext {
    /// Create a new IoContext for a read operation.
    pub fn new_read(buffer_index: usize, offset: u64, expected_bytes: u32) -> Box<Self> {
        let mut ctx = Box::new(Self {
            overlapped: unsafe { std::mem::zeroed() },
            buffer_index,
            op_type: IoOpType::Read,
            offset,
            expected_bytes,
        });
        // Set the file offset in the OVERLAPPED structure
        ctx.overlapped.Anonymous.Anonymous.Offset = offset as u32;
        ctx.overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        ctx
    }

    /// Create a new IoContext for a write operation.
    pub fn new_write(buffer_index: usize, offset: u64, expected_bytes: u32) -> Box<Self> {
        let mut ctx = Box::new(Self {
            overlapped: unsafe { std::mem::zeroed() },
            buffer_index,
            op_type: IoOpType::Write,
            offset,
            expected_bytes,
        });
        ctx.overlapped.Anonymous.Anonymous.Offset = offset as u32;
        ctx.overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        ctx
    }

    /// Recover a Box<IoContext> from a raw OVERLAPPED pointer.
    ///
    /// # Safety
    /// The pointer must have been originally created by `Box::into_raw` on an IoContext.
    pub unsafe fn from_overlapped(overlapped: *mut OVERLAPPED) -> Box<Self> {
        unsafe { Box::from_raw(overlapped as *mut IoContext) }
    }
}
