//! # HyperCopy — Adaptive I/O Strategy Selector
//!
//! Selects the optimal I/O strategy based on file size, source drive type,
//! and destination drive type. This is our secret weapon — no other tool
//! dynamically adapts its I/O approach per-file.

use crate::types::*;

/// Select the best I/O strategy for a given file based on drive characteristics.
///
/// # Strategy Matrix
///
/// | File Size    | Source        | Dest          | Strategy             |
/// |:-------------|:--------------|:--------------|:---------------------|
/// | < 64 KB      | Any           | Any           | BatchSmallFiles      |
/// | 64KB – 100MB | Any           | Any           | BufferedAsync        |
/// | > 100 MB     | SSD/NVMe      | SSD/NVMe      | UnbufferedAsync      |
/// | > 100 MB     | HDD           | HDD (same)    | BufferedAsync*       |
/// | > 100 MB     | Any           | Network       | BufferedAsync        |
/// | Any          | ReFS same vol | ReFS same vol | BlockClone           |
///
/// *HDD-to-same-HDD uses buffered mode with batch read-then-write to minimize seek thrashing.
pub fn select(src_drive: &DriveInfo, dst_drive: &DriveInfo, entry: &FileEntry) -> IoStrategy {
    let size = entry.size;

    // ── Check for ReFS block clone opportunity (instant copy) ──
    if src_drive.filesystem == "ReFS"
        && dst_drive.filesystem == "ReFS"
        && src_drive.root == dst_drive.root
    {
        return IoStrategy::BlockClone;
    }

    // ── Small files: always batch ──
    if size < 64 * 1024 {
        return IoStrategy::BatchSmallFiles;
    }

    // ── Large files: strategy depends on drive types ──
    if size >= 100 * 1024 * 1024 {
        match (src_drive.drive_type, dst_drive.drive_type) {
            // Both are fast solid-state drives → use unbuffered for maximum throughput
            (DriveType::SSD | DriveType::NVMe, DriveType::SSD | DriveType::NVMe) => {
                return IoStrategy::UnbufferedAsync;
            }
            // Network destination → use buffered (the network is the bottleneck, not the cache)
            (_, DriveType::Network) => {
                return IoStrategy::BufferedAsync;
            }
            // HDD involved → buffered to let the OS optimize seek patterns
            _ => {
                return IoStrategy::BufferedAsync;
            }
        }
    }

    // ── Medium files: buffered async is optimal ──
    IoStrategy::BufferedAsync
}

/// Returns human-readable description of a strategy.
pub fn describe(strategy: IoStrategy) -> &'static str {
    match strategy {
        IoStrategy::BufferedAsync => "Buffered Async",
        IoStrategy::UnbufferedAsync => "Unbuffered Async (Direct I/O)",
        IoStrategy::BatchSmallFiles => "Batch Small Files",
        IoStrategy::MemoryMapped => "Memory Mapped",
        IoStrategy::BlockClone => "ReFS Block Clone (Instant)",
    }
}

/// Suggest optimal buffer size for a given strategy and drive combination.
pub fn suggest_buffer_size(strategy: IoStrategy, _src: &DriveInfo, _dst: &DriveInfo) -> usize {
    match strategy {
        IoStrategy::UnbufferedAsync => {
            // Large aligned buffers for unbuffered I/O
            // 4 MB is optimal for most NVMe drives
            4 * 1024 * 1024
        }
        IoStrategy::BufferedAsync => {
            // 1 MB is a good balance for buffered I/O
            1024 * 1024
        }
        IoStrategy::BatchSmallFiles => {
            // 8 MB buffer to hold many small files at once
            8 * 1024 * 1024
        }
        IoStrategy::MemoryMapped => {
            // Memory-mapped: let the OS handle page size
            0
        }
        IoStrategy::BlockClone => {
            // No buffer needed — metadata-only operation
            0
        }
    }
}

/// Suggest optimal I/O queue depth (number of concurrent overlapped operations).
pub fn suggest_queue_depth(strategy: IoStrategy, dst: &DriveInfo) -> u32 {
    match strategy {
        IoStrategy::UnbufferedAsync => {
            match dst.drive_type {
                DriveType::NVMe => 16,  // NVMe drives thrive on deep queues
                DriveType::SSD => 8,    // SATA SSDs are limited by the controller
                DriveType::HDD => 1,    // HDDs can't handle parallel I/O well
                _ => 4,
            }
        }
        IoStrategy::BufferedAsync => {
            match dst.drive_type {
                DriveType::NVMe => 8,
                DriveType::SSD => 4,
                _ => 2,
            }
        }
        _ => 1,
    }
}
