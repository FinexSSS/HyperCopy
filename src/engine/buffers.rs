//! # HyperCopy — Sector-Aligned Buffer Pool
//!
//! Pre-allocated, reusable buffer pool with proper memory alignment for
//! unbuffered I/O. Unbuffered I/O (`FILE_FLAG_NO_BUFFERING`) requires
//! all memory buffers to be aligned to the disk's physical sector size.

use anyhow::Result;
use std::ptr;

use windows::Win32::System::Memory::{
    VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};

/// A pool of pre-allocated, sector-aligned memory buffers.
///
/// Buffers are allocated using `VirtualAlloc`, which guarantees page alignment
/// (4096 bytes), satisfying the alignment requirements of any disk sector size.
pub struct BufferPool {
    /// Raw pointers to each buffer.
    buffers: Vec<*mut u8>,
    /// Size of each buffer in bytes.
    buffer_size: usize,
    /// Tracks which buffers are currently available.
    available: Vec<bool>,
}

impl BufferPool {
    /// Create a new buffer pool.
    ///
    /// # Arguments
    /// * `count` — Number of buffers to pre-allocate.
    /// * `buffer_size` — Size of each buffer in bytes. Will be rounded up to
    ///   the nearest page boundary (4096 bytes).
    pub fn new(count: usize, buffer_size: usize) -> Result<Self> {
        // Round up to page boundary
        let page_size = 4096;
        let aligned_size = (buffer_size + page_size - 1) & !(page_size - 1);

        let mut buffers = Vec::with_capacity(count);
        let available = vec![true; count];

        for i in 0..count {
            let ptr = unsafe {
                VirtualAlloc(
                    Some(ptr::null()),
                    aligned_size,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };

            if ptr.is_null() {
                // Clean up already allocated buffers
                for j in 0..i {
                    unsafe {
                        let _ = VirtualFree(buffers[j] as *mut _, 0, MEM_RELEASE);
                    }
                }
                return Err(anyhow::anyhow!(
                    "VirtualAlloc failed for buffer {} of {} (size={})",
                    i,
                    count,
                    aligned_size
                ));
            }

            buffers.push(ptr as *mut u8);
        }

        tracing::debug!(
            "Allocated buffer pool: {} buffers × {} bytes = {} total",
            count,
            aligned_size,
            count * aligned_size
        );

        Ok(Self {
            buffers,
            buffer_size: aligned_size,
            available,
        })
    }

    /// Acquire a buffer from the pool. Returns the buffer index and a mutable slice.
    ///
    /// Returns `None` if all buffers are in use.
    pub fn acquire(&mut self) -> Option<(usize, &mut [u8])> {
        for (i, avail) in self.available.iter_mut().enumerate() {
            if *avail {
                *avail = false;
                let slice =
                    unsafe { std::slice::from_raw_parts_mut(self.buffers[i], self.buffer_size) };
                return Some((i, slice));
            }
        }
        None
    }

    /// Release a buffer back to the pool.
    pub fn release(&mut self, index: usize) {
        if index < self.available.len() {
            self.available[index] = true;
        }
    }

    /// Get a slice to a specific buffer by index.
    ///
    /// # Safety
    /// The caller must ensure the buffer is currently acquired (not available).
    pub fn get_buffer(&self, index: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.buffers[index], self.buffer_size) }
    }

    /// Get a mutable slice to a specific buffer by index.
    ///
    /// # Safety
    /// The caller must ensure the buffer is currently acquired (not available).
    pub fn get_buffer_mut(&mut self, index: usize) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.buffers[index], self.buffer_size) }
    }

    /// Get the raw pointer for a buffer (needed for Win32 ReadFile/WriteFile).
    pub fn get_raw_ptr(&self, index: usize) -> *mut u8 {
        self.buffers[index]
    }

    /// Size of each buffer.
    pub fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    /// Total number of buffers in the pool.
    pub fn count(&self) -> usize {
        self.buffers.len()
    }

    /// Number of currently available buffers.
    pub fn available_count(&self) -> usize {
        self.available.iter().filter(|&&a| a).count()
    }
}

impl Drop for BufferPool {
    fn drop(&mut self) {
        for ptr in &self.buffers {
            unsafe {
                let _ = VirtualFree(*ptr as *mut _, 0, MEM_RELEASE);
            }
        }
    }
}

// SAFETY: The raw pointers are exclusively owned by this struct and properly managed.
unsafe impl Send for BufferPool {}
