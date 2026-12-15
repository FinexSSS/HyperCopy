//! # HyperCopy — Core Type Definitions
//!
//! All shared types used across the HyperCopy engine.

use std::path::PathBuf;
use std::time::SystemTime;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

// ─────────────────────────────────────────────────────────────
// Copy Job — Top-level request
// ─────────────────────────────────────────────────────────────

/// Represents a complete copy/move job submitted by the user.
#[derive(Debug, Clone)]
pub struct CopyJob {
    /// Source path (file or directory).
    pub source: PathBuf,
    /// Destination path.
    pub destination: PathBuf,
    /// Job-level options.
    pub options: CopyOptions,
}

/// Options that control how a copy job behaves.
#[derive(Debug, Clone)]
pub struct CopyOptions {
    /// Recursively copy directories.
    pub recursive: bool,
    /// Verify copied files with xxHash3 after copy.
    pub verify: bool,
    /// Move files (delete source after verified copy).
    pub move_files: bool,
    /// Override buffer size in bytes (0 = auto-detect).
    pub buffer_size: usize,
    /// Override thread count (0 = auto-detect).
    pub thread_count: usize,
    /// Number of retries for failed files.
    pub retry_count: u32,
    /// Dry run mode — show what would be copied without actually copying.
    pub dry_run: bool,
    /// Disable TUI, use simple progress output.
    pub no_tui: bool,
    /// Path to write a detailed log file.
    pub log_file: Option<PathBuf>,
    /// Overwrite existing files at the destination.
    pub overwrite: OverwriteMode,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            recursive: true,
            verify: false,
            move_files: false,
            buffer_size: 0,
            thread_count: 0,
            retry_count: 3,
            dry_run: false,
            no_tui: false,
            log_file: None,
            overwrite: OverwriteMode::IfNewer,
        }
    }
}

/// Controls whether existing destination files are overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteMode {
    /// Always overwrite.
    Always,
    /// Never overwrite (skip existing).
    Never,
    /// Overwrite only if the source is newer.
    IfNewer,
    /// Overwrite only if the content differs: a different size, or the same size with a
    /// different xxh3 hash. Dates are ignored, so re-copying an unchanged file is skipped.
    IfDifferent,
    /// Keep both: copy under a free name, "name (2).ext", or "name - Copy.ext" when the
    /// existing file is the source itself (a copy into the folder it is already in).
    KeepBoth,
    /// Ask user (only in TUI mode).
    Ask,
}

// ─────────────────────────────────────────────────────────────
// File Entry — A single file discovered during scanning
// ─────────────────────────────────────────────────────────────

/// Represents a single file discovered during directory scanning.
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// Full absolute path to the source file.
    pub source_path: PathBuf,
    /// Relative path from the source root (used to construct destination path).
    pub relative_path: PathBuf,
    /// File size in bytes.
    pub size: u64,
    /// File attributes (hidden, system, readonly, etc.).
    pub attributes: u32,
    /// Creation time.
    pub created: Option<SystemTime>,
    /// Last modification time.
    pub modified: Option<SystemTime>,
    /// Whether this is a directory (directories are created, not "copied").
    pub is_directory: bool,
}

// ─────────────────────────────────────────────────────────────
// Copy Result — Per-file outcome
// ─────────────────────────────────────────────────────────────

/// The outcome of copying a single file.
#[derive(Debug, Clone)]
pub struct CopyResult {
    /// The file that was processed.
    pub entry: FileEntry,
    /// What happened.
    pub status: CopyStatus,
    /// Time taken in milliseconds.
    pub duration_ms: u64,
    /// Bytes actually transferred (may be 0 for skipped/failed).
    pub bytes_transferred: u64,
    /// Source xxHash3 (if verification was enabled).
    pub source_hash: Option<u64>,
    /// Destination xxHash3 (if verification was enabled).
    pub dest_hash: Option<u64>,
}

/// Status of a single file copy operation.
#[derive(Debug, Clone)]
pub enum CopyStatus {
    /// Successfully copied.
    Success,
    /// Successfully copied and verified (hashes match).
    Verified,
    /// Skipped (file already exists and overwrite mode says no).
    Skipped,
    /// Would be copied; reported by a dry run, which copies nothing.
    Planned,
    /// Failed with an error message.
    Failed(String),
    /// Failed but will be retried.
    PendingRetry { attempt: u32, error: String },
}

// ─────────────────────────────────────────────────────────────
// Drive Info — Physical drive characteristics
// ─────────────────────────────────────────────────────────────

/// Information about a physical storage drive.
#[derive(Debug, Clone)]
pub struct DriveInfo {
    /// The drive letter or UNC root.
    pub root: String,
    /// What kind of drive this is.
    pub drive_type: DriveType,
    /// Physical sector size in bytes (usually 512 or 4096).
    pub sector_size: u32,
    /// Suggested I/O queue depth for this drive type.
    pub queue_depth_hint: u32,
    /// Filesystem type (NTFS, ReFS, FAT32, etc.).
    pub filesystem: String,
}

/// Classification of a storage device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveType {
    /// Traditional spinning hard disk.
    HDD,
    /// SATA solid state drive.
    SSD,
    /// NVMe solid state drive (PCIe-attached).
    NVMe,
    /// USB flash drive or external storage.
    USB,
    /// Network share (SMB/CIFS).
    Network,
    /// Unknown or undetected.
    Unknown,
}

// ─────────────────────────────────────────────────────────────
// I/O Strategy — How we copy a specific file
// ─────────────────────────────────────────────────────────────

/// The I/O strategy selected for a file or batch of files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoStrategy {
    /// Standard buffered async I/O (uses OS cache). Good for medium files.
    BufferedAsync,
    /// Unbuffered async I/O with sector-aligned buffers. Best for large files on SSDs.
    UnbufferedAsync,
    /// Batch many small files into a single large sequential read/write.
    BatchSmallFiles,
    /// Use memory-mapped I/O. Good for medium files on fast drives.
    MemoryMapped,
    /// ReFS block clone — instant, zero-copy clone on the same volume.
    BlockClone,
}

// ─────────────────────────────────────────────────────────────
// Job Statistics — Aggregate progress tracking
// ─────────────────────────────────────────────────────────────

/// Real-time statistics for the entire copy job.
#[derive(Debug)]
pub struct JobStats {
    /// Total number of files to process.
    pub total_files: AtomicU64,
    /// Total bytes to transfer.
    pub total_bytes: AtomicU64,
    /// Files processed so far.
    pub files_done: AtomicU64,
    /// Bytes transferred so far.
    pub bytes_done: AtomicU64,
    /// Number of files that failed.
    pub files_failed: AtomicU64,
    /// Number of files skipped.
    pub files_skipped: AtomicU64,
    /// Current transfer speed in bytes per second (rolling average).
    pub speed_bps: AtomicU64,
    /// Peak transfer speed observed.
    pub peak_speed_bps: AtomicU64,
    /// Whether workers should pause at their next safe I/O boundary.
    pub paused: AtomicBool,
    /// Dynamic/slow fields that require a mutex.
    pub dynamic_info: Mutex<DynamicJobInfo>,
}

/// Dynamic/slow-path job information that requires synchronization.
#[derive(Debug, Default, Clone)]
pub struct DynamicJobInfo {
    /// Recent speed samples for the sparkline graph (last 60 readings).
    pub speed_history: Vec<u64>,
    /// The file currently being processed.
    pub current_file: Option<String>,
    /// The I/O strategy being used for the current file.
    pub current_strategy: Option<IoStrategy>,
    /// Source drive info.
    pub source_drive: Option<DriveInfo>,
    /// Destination drive info.
    pub dest_drive: Option<DriveInfo>,
}

impl Default for JobStats {
    fn default() -> Self {
        Self {
            total_files: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            files_failed: AtomicU64::new(0),
            files_skipped: AtomicU64::new(0),
            speed_bps: AtomicU64::new(0),
            peak_speed_bps: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            dynamic_info: Mutex::new(DynamicJobInfo::default()),
        }
    }
}

impl JobStats {
    /// Waits at a safe work boundary until the job resumes or is cancelled.
    pub fn wait_while_paused(&self, cancel: &AtomicBool) -> bool {
        while self.paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        !cancel.load(Ordering::Relaxed)
    }

    /// Returns the completion percentage (0.0 to 100.0).
    pub fn percent_complete(&self) -> f64 {
        let total = self.total_bytes.load(Ordering::Relaxed);
        if total == 0 {
            let total_files = self.total_files.load(Ordering::Relaxed);
            if total_files == 0 {
                return 0.0;
            }
            let files_done = self.files_done.load(Ordering::Relaxed);
            return ((files_done as f64 / total_files as f64) * 100.0).clamp(0.0, 100.0);
        }
        let done = self.bytes_done.load(Ordering::Relaxed);
        ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    }

    /// Records a speed sample for the sparkline graph.
    pub fn record_speed_sample(&self, bps: u64) {
        self.speed_bps.store(bps, Ordering::Relaxed);
        
        let mut peak = self.peak_speed_bps.load(Ordering::Relaxed);
        while bps > peak {
            match self.peak_speed_bps.compare_exchange_weak(peak, bps, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }

        if let Ok(mut info) = self.dynamic_info.lock() {
            info.speed_history.push(bps);
            if info.speed_history.len() > 60 {
                info.speed_history.remove(0);
            }
        }
    }

    /// Estimated time remaining in seconds.
    pub fn eta_seconds(&self) -> Option<u64> {
        let speed = self.speed_bps.load(Ordering::Relaxed);
        if speed == 0 {
            return None;
        }
        let total = self.total_bytes.load(Ordering::Relaxed);
        let done = self.bytes_done.load(Ordering::Relaxed);
        let remaining = total.saturating_sub(done);
        Some(remaining / speed)
    }

    /// Helper to update the current file being copied.
    pub fn update_current_file(&self, file: Option<String>, strategy: Option<IoStrategy>) {
        if let Ok(mut info) = self.dynamic_info.lock() {
            info.current_file = file;
            info.current_strategy = strategy;
        }
    }
}
