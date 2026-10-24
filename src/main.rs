//! # ⚡ HyperCopy — The Ultimate Windows File Copy Engine
//!
//! A next-generation file copier that outperforms Robocopy, TeraCopy, and FastCopy
//! using IOCP-based async I/O, adaptive strategies, and sector-aligned unbuffered transfers.
//!
//! ## Architecture
//!
//! ```text
//! CLI (clap) → Job Orchestrator → Strategy Selector → I/O Engine
//!                                      │
//!                          ┌───────────┼───────────┐
//!                          │           │           │
//!                     BatchSmall   BufferedAsync  UnbufferedAsync
//!                     (< 64KB)    (64KB-100MB)   (> 100MB)
//! ```

use hypercopy::cli;
use hypercopy::engine;
use hypercopy::tui;
use hypercopy::types::{CopyStatus, JobStats};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use clap::Parser;

use cli::CliArgs;
use hypercopy::types::*;

fn main() -> Result<()> {
    // ── Initialize logging ──
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("hypercopy=info".parse().unwrap()),
        )
        .with_target(false)
        .with_timer(tracing_subscriber::fmt::time::uptime())
        .init();

    // ── Parse CLI arguments ──
    let args = CliArgs::parse();
    let job = args.into_job();

    // ── Print banner ──
    print_banner();

    tracing::info!("Source:      {:?}", job.source);
    tracing::info!("Destination: {:?}", job.destination);
    tracing::info!("Verify:      {}", job.options.verify);
    tracing::info!("Recursive:   {}", job.options.recursive);
    tracing::info!("Dry Run:     {}", job.options.dry_run);

    if job.options.dry_run {
        println!("\n  🔍 DRY RUN MODE — no files will be copied\n");
    }

    // ── Setup cancellation ──
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_clone = cancel.clone();

    ctrlc_handler(cancel_clone);

    // ── Setup shared statistics ──
    let stats = Arc::new(JobStats::default());

    // ── Execute the copy job ──
    let mut results = Vec::new();
    let mut execute_error = None;
    let start = Instant::now();

    if job.options.no_tui {
        match engine::execute_job(&job, stats.clone(), cancel.clone()) {
            Ok(res) => results = res,
            Err(e) => execute_error = Some(e),
        }
    } else {
        let is_done = Arc::new(AtomicBool::new(false));
        let is_done_clone = is_done.clone();
        
        std::thread::scope(|s| {
            let engine_handle = s.spawn(|| {
                let res = engine::execute_job(&job, stats.clone(), cancel.clone());
                is_done_clone.store(true, Ordering::SeqCst);
                res
            });
            
            if let Err(e) = tui::run_tui(stats.clone(), cancel.clone(), is_done) {
                tracing::error!("TUI error: {}", e);
            }
            
            match engine_handle.join().unwrap() {
                Ok(res) => results = res,
                Err(e) => execute_error = Some(e),
            }
        });
    }

    let elapsed = start.elapsed();

    if let Some(e) = execute_error {
        return Err(e);
    }

    // ── Print summary ──
    if job.options.dry_run {
        print_dry_run(&results);
    } else {
        print_summary(&results, elapsed, &stats);
    }

    if let Some(ref path) = job.options.log_file {
        match write_log(path, &results) {
            Ok(()) => println!("  Log written: {}\n", path.display()),
            Err(e) => eprintln!("  ⚠ Could not write log {}: {}\n", path.display(), e),
        }
    }

    // ── Exit with appropriate code ──
    let failed = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Failed(_)))
        .count();

    if failed > 0 {
        std::process::exit(1);
    }

    Ok(())
}

/// Print the HyperCopy banner.
fn print_banner() {
    println!();
    println!("  ╔══════════════════════════════════════════════════╗");
    println!("  ║  ⚡ HYPERCOPY v{}                          ║", env!("CARGO_PKG_VERSION"));
    println!("  ║  The Ultimate Windows File Copy Engine           ║");
    println!("  ╚══════════════════════════════════════════════════╝");
    println!();
}

/// Print the final summary of all copy results.
fn print_summary(results: &[CopyResult], elapsed: std::time::Duration, stats: &Arc<JobStats>) {
    let succeeded = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Success | CopyStatus::Verified))
        .count();
    let failed = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Failed(_)))
        .count();
    let skipped = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Skipped))
        .count();
    let verified = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Verified))
        .count();

    let total_bytes = stats.bytes_done.load(Ordering::Relaxed);
    let speed_mbps = if elapsed.as_secs_f64() > 0.0 {
        total_bytes as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0)
    } else {
        0.0
    };

    println!();
    println!("  ═══════════════════════════════════════════════════");
    println!("  ✅ COMPLETE");
    println!("  ═══════════════════════════════════════════════════");
    println!();
    println!(
        "  Files:       {} succeeded, {} failed, {} skipped",
        succeeded, failed, skipped
    );
    if verified > 0 {
        println!("  Verified:    {} files (xxHash3)", verified);
    }
    println!("  Transferred: {}", format_size(total_bytes));
    println!("  Duration:    {:.2}s", elapsed.as_secs_f64());
    println!("  Avg Speed:   {:.2} MB/s", speed_mbps);
    let peak_speed = stats.peak_speed_bps.load(Ordering::Relaxed);
    if peak_speed > 0 {
        println!(
            "  Peak Speed:  {:.2} MB/s",
            peak_speed as f64 / (1024.0 * 1024.0)
        );
    }
    println!();

    // Print failed files
    if failed > 0 {
        println!("  ⚠ Failed files:");
        for result in results {
            if let CopyStatus::Failed(ref msg) = result.status {
                println!(
                    "    ✗ {} — {}",
                    result.entry.relative_path.display(),
                    msg
                );
            }
        }
        println!();
    }
}

/// Print what a dry run found: what would be copied and what would be skipped.
fn print_dry_run(results: &[CopyResult]) {
    let planned: Vec<_> = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Planned))
        .collect();
    let skipped = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Skipped))
        .count();
    let planned_bytes: u64 = planned.iter().map(|r| r.entry.size).sum();

    println!();
    println!("  ═══════════════════════════════════════════════════");
    println!("  🔍 DRY RUN — nothing was copied");
    println!("  ═══════════════════════════════════════════════════");
    println!();
    println!("  Would copy:  {} files ({})", planned.len(), format_size(planned_bytes));
    println!("  Would skip:  {} existing files", skipped);
    println!();
    for result in planned.iter().take(20) {
        println!("    + {}  ({})", result.entry.relative_path.display(), format_size(result.entry.size));
    }
    if planned.len() > 20 {
        println!("    … and {} more (use --log for the full list)", planned.len() - 20);
    }
    println!();
}

/// Write one tab-separated line per file: status, bytes, milliseconds, path, error.
fn write_log(path: &std::path::Path, results: &[CopyResult]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(file, "status\tbytes\tms\tpath\terror")?;
    for result in results {
        let (status, error) = match &result.status {
            CopyStatus::Success => ("copied", ""),
            CopyStatus::Verified => ("verified", ""),
            CopyStatus::Skipped => ("skipped", ""),
            CopyStatus::Planned => ("would-copy", ""),
            CopyStatus::Failed(message) => ("failed", message.as_str()),
            CopyStatus::PendingRetry { error, .. } => ("retrying", error.as_str()),
        };
        writeln!(
            file,
            "{}\t{}\t{}\t{}\t{}",
            status,
            result.bytes_transferred,
            result.duration_ms,
            result.entry.relative_path.display(),
            error
        )?;
    }
    file.flush()
}

/// Format a byte count into a human-readable string.
fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} bytes", bytes)
    }
}

/// Install a Ctrl+C handler for graceful cancellation.
fn ctrlc_handler(cancel: Arc<AtomicBool>) {
    use std::sync::atomic::AtomicPtr;
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    // Store the cancel flag pointer in a global AtomicPtr (which is Send+Sync)
    static CANCEL_PTR: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());
    CANCEL_PTR.store(Arc::as_ptr(&cancel) as *mut AtomicBool, Ordering::SeqCst);

    unsafe extern "system" fn handler(_ctrl_type: u32) -> windows::core::BOOL {
        let ptr = CANCEL_PTR.load(Ordering::SeqCst);
        if !ptr.is_null() {
            unsafe { (*ptr).store(true, Ordering::SeqCst) };
        }
        eprintln!("\n  ⚠ Cancellation requested — finishing current operation...");
        windows::core::BOOL(1)
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), true);
    }

    // Keep the Arc alive so the pointer remains valid
    std::mem::forget(cancel);
}

