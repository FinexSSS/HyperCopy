//! # HyperCopy — Terminal User Interface (TUI)
//!
//! A rich, real-time dashboard for file copying, showing progress, speeds,
//! and sparklines using `ratatui` and `crossterm`.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, Paragraph, Sparkline},
    Terminal,
};

use crate::types::JobStats;

/// Launch the TUI dashboard. This function blocks until `is_done` becomes true
/// or the user presses 'q' to cancel.
pub fn run_tui(
    stats: Arc<JobStats>,
    cancel: Arc<AtomicBool>,
    is_done: Arc<AtomicBool>,
) -> Result<()> {
    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Run the application loop
    let res = run_app(&mut terminal, stats, cancel.clone(), is_done);

    // Restore terminal
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res?;
    Ok(())
}

fn run_app<B: Backend>(
    terminal: &mut Terminal<B>,
    stats: Arc<JobStats>,
    cancel: Arc<AtomicBool>,
    is_done: Arc<AtomicBool>,
) -> Result<()> {
    loop {
        terminal.draw(|f| ui(f, &stats))?;

        if is_done.load(Ordering::Relaxed) {
            // Draw one last time to show 100%
            terminal.draw(|f| ui(f, &stats))?;
            // Wait a brief moment before exiting so user sees completion
            std::thread::sleep(Duration::from_millis(500));
            break;
        }

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => {
                        cancel.store(true, Ordering::SeqCst);
                        // Don't break immediately; wait for the engine to wrap up and set is_done
                    }
                    KeyCode::Char('c') if key.modifiers.contains(event::KeyModifiers::CONTROL) => {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn ui(f: &mut ratatui::Frame, s: &Arc<JobStats>) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints(
            [
                Constraint::Length(3), // Header
                Constraint::Length(3), // Progress bar
                Constraint::Length(5), // Sparkline
                Constraint::Min(4),    // Details / Status
            ]
            .as_ref(),
        )
        .split(f.area());

    // ── Header ──
    let title = Paragraph::new(Line::from(vec![
        Span::styled("⚡ HYPERCOPY", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
        Span::raw(" — The Ultimate Windows File Copy Engine"),
    ]))
    .block(Block::default().borders(Borders::ALL).title("HyperCopy"));
    f.render_widget(title, chunks[0]);

    // Gather atomic stats
    let percent = s.percent_complete();
    let bytes_done = s.bytes_done.load(Ordering::Relaxed);
    let total_bytes = s.total_bytes.load(Ordering::Relaxed);
    let speed_bps = s.speed_bps.load(Ordering::Relaxed);
    let peak_speed_bps = s.peak_speed_bps.load(Ordering::Relaxed);
    let files_done = s.files_done.load(Ordering::Relaxed);
    let total_files = s.total_files.load(Ordering::Relaxed);
    let files_failed = s.files_failed.load(Ordering::Relaxed);

    let (current_file, strategy, speed_history) = {
        let info = s.dynamic_info.lock().unwrap();
        (
            info.current_file.clone().unwrap_or_default(),
            info.current_strategy,
            info.speed_history.clone(),
        )
    };

    // ── Progress Bar ──
    let label = format!("{:.1}% ({} / {})", percent, format_size(bytes_done), format_size(total_bytes));
    
    let gauge = Gauge::default()
        .block(Block::default().title("Overall Progress").borders(Borders::ALL))
        .gauge_style(Style::default().fg(Color::Cyan).bg(Color::DarkGray))
        .percent(percent as u16)
        .label(label);
    f.render_widget(gauge, chunks[1]);

    // ── Sparkline (Speed Graph) ──
    // Convert history to slice, avoiding empty slice errors
    let speed_data: Vec<u64> = if speed_history.is_empty() {
        vec![0; 60]
    } else {
        speed_history
    };

    let peak = peak_speed_bps.max(1); // Avoid division by zero
    let sparkline = Sparkline::default()
        .block(Block::default().title(format!("Transfer Speed: {}/s (Peak: {}/s)", format_size(speed_bps), format_size(peak_speed_bps))).borders(Borders::ALL))
        .data(&speed_data)
        .max(peak)
        .style(Style::default().fg(Color::Green));
    f.render_widget(sparkline, chunks[2]);

    // ── Details ──
    let current_file_str = if current_file.is_empty() { "Scanning..." } else { &current_file };
    let strategy_str = strategy.map_or("N/A", |st| match st {
        crate::types::IoStrategy::BufferedAsync => "Buffered",
        crate::types::IoStrategy::UnbufferedAsync => "Unbuffered Direct",
        crate::types::IoStrategy::BatchSmallFiles => "Batch (Small)",
        crate::types::IoStrategy::MemoryMapped => "Memory Mapped",
        crate::types::IoStrategy::BlockClone => "ReFS Clone",
    });

    let eta = match s.eta_seconds() {
        Some(sec) => format!("{}s", sec),
        None => "Calculating...".to_string(),
    };

    let details_text = vec![
        Line::from(vec![
            Span::styled("Current File: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(current_file_str),
        ]),
        Line::from(vec![
            Span::styled("I/O Strategy: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(strategy_str, Style::default().fg(Color::Yellow)),
        ]),
        Line::from(vec![
            Span::styled("Files Done:   ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!("{} / {} ({} failed)", files_done, total_files, files_failed)),
        ]),
        Line::from(vec![
            Span::styled("ETA:          ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(eta),
        ]),
        Line::from(Span::raw("")),
        Line::from(Span::styled("Press 'q' or 'ESC' to cancel safely.", Style::default().fg(Color::DarkGray))),
    ];

    let details = Paragraph::new(details_text)
        .block(Block::default().borders(Borders::ALL).title("Status"));
    f.render_widget(details, chunks[3]);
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
        format!("{} B", bytes)
    }
}
