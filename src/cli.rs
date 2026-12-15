//! # HyperCopy — CLI Argument Parser
//!
//! Defines the command-line interface using `clap`.

use clap::{Parser, ValueEnum};
use std::path::PathBuf;

use crate::types::{CopyJob, CopyOptions, OverwriteMode};

/// ⚡ HyperCopy — The Ultimate Windows File Copy Engine
///
/// Outperforms Robocopy, TeraCopy, and FastCopy using IOCP-based async I/O,
/// adaptive strategies, and sector-aligned unbuffered transfers.
#[derive(Parser, Debug)]
#[command(name = "hypercopy-cli", version, about, long_about = None)]
#[command(author = "HyperCopy Team")]
pub struct CliArgs {
    /// Source file or directory to copy
    #[arg(value_name = "SOURCE")]
    pub source: PathBuf,

    /// Destination path
    #[arg(value_name = "DEST")]
    pub destination: PathBuf,

    /// Verify copied files with xxHash3
    #[arg(short, long, default_value_t = false)]
    pub verify: bool,

    /// Copy only the top level of a source directory, not its subdirectories
    #[arg(long, default_value_t = false)]
    pub no_recursive: bool,

    /// Move files (delete each source after its copy succeeds)
    #[arg(short, long, default_value_t = false)]
    pub r#move: bool,

    /// Override buffer size (e.g., "1MB", "4MB")
    #[arg(long, value_name = "SIZE")]
    pub buffer_size: Option<String>,

    /// Threads for small-file batches (default: CPU cores, up to 16)
    #[arg(long, short = 't', value_name = "N")]
    pub threads: Option<usize>,

    /// Disable the live dashboard; print only the log and final summary
    #[arg(long, default_value_t = false)]
    pub no_tui: bool,

    /// Show what would be copied without actually copying
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Write a per-file report (status, size, time) to a file
    #[arg(long, value_name = "FILE")]
    pub log: Option<PathBuf>,

    /// Number of retries for failed files
    #[arg(long, default_value_t = 3, value_name = "N")]
    pub retry: u32,

    /// Overwrite mode for existing destination files
    #[arg(long, value_enum, default_value_t = OverwriteArg::IfNewer)]
    pub overwrite: OverwriteArg,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OverwriteArg {
    /// Always overwrite existing files
    Always,
    /// Never overwrite (skip existing files)
    Never,
    /// Overwrite only if source is newer
    IfNewer,
    /// Overwrite only if the content differs (size, then hash)
    IfDifferent,
    /// Keep existing files and copy under a new name, "name (2).ext"
    KeepBoth,
}

impl CliArgs {
    /// Parse a human-readable size string like "1MB" or "4096" into bytes.
    fn parse_buffer_size(s: &str) -> usize {
        let s = s.trim().to_uppercase();
        if let Some(num) = s.strip_suffix("GB") {
            num.trim().parse::<usize>().unwrap_or(0) * 1024 * 1024 * 1024
        } else if let Some(num) = s.strip_suffix("MB") {
            num.trim().parse::<usize>().unwrap_or(0) * 1024 * 1024
        } else if let Some(num) = s.strip_suffix("KB") {
            num.trim().parse::<usize>().unwrap_or(0) * 1024
        } else {
            s.parse::<usize>().unwrap_or(0)
        }
    }

    /// Convert CLI arguments into a `CopyJob`.
    pub fn into_job(self) -> CopyJob {
        let buffer_size = self
            .buffer_size
            .as_deref()
            .map(Self::parse_buffer_size)
            .unwrap_or(0);

        let overwrite = match self.overwrite {
            OverwriteArg::Always => OverwriteMode::Always,
            OverwriteArg::Never => OverwriteMode::Never,
            OverwriteArg::IfNewer => OverwriteMode::IfNewer,
            OverwriteArg::IfDifferent => OverwriteMode::IfDifferent,
            OverwriteArg::KeepBoth => OverwriteMode::KeepBoth,
        };

        CopyJob {
            source: self.source,
            destination: self.destination,
            options: CopyOptions {
                recursive: !self.no_recursive,
                verify: self.verify,
                move_files: self.r#move,
                buffer_size,
                thread_count: self.threads.unwrap_or(0),
                retry_count: self.retry,
                dry_run: self.dry_run,
                no_tui: self.no_tui,
                log_file: self.log,
                overwrite,
            },
        }
    }
}
