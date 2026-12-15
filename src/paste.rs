//! # HyperCopy — Paste
//!
//! Turns "paste these files and folders into that folder" into copy jobs, following the
//! rules of Explorer's Paste, and finds what already exists at the destination so the
//! desktop app can ask what to do about it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::engine::{check_not_inside_source, is_same_file, numbered_name};
use crate::scanner;
use crate::types::{CopyJob, CopyOptions, OverwriteMode};

/// One copy job per pasted item:
///
/// - A file is copied into `dest_dir`. A folder becomes `dest_dir\<name>`, merged into a
///   folder of that name if there is one.
/// - `overwrite` decides what happens to destination files that already exist. Keep both
///   also renames a folder that would land on a file of the same name.
/// - An item copied into the folder it is already in becomes "name - Copy", as Explorer
///   names it. Moving an item there changes nothing, so it gets no job.
/// - Pasting a folder into itself, or into a folder inside it, is an error.
pub fn paste_jobs(
    sources: &[PathBuf],
    dest_dir: &Path,
    is_move: bool,
    overwrite: OverwriteMode,
) -> Result<Vec<CopyJob>> {
    let dest_canonical = dest_dir
        .canonicalize()
        .with_context(|| format!("The folder {} is not available", dest_dir.display()))?;
    let mut jobs = Vec::new();
    for source in sources {
        let canonical = source
            .canonicalize()
            .with_context(|| format!("{} no longer exists", source.display()))?;
        let name = canonical.file_name().with_context(|| {
            format!("{} is a whole drive; copy the folders in it instead", source.display())
        })?;
        let is_dir = canonical.is_dir();
        let mut mode = overwrite;
        let destination = if canonical.parent() == Some(dest_canonical.as_path()) {
            if is_move {
                continue;
            }
            if is_dir {
                free_name(dest_dir, name, true)
            } else {
                // Keep both names a file that would land on itself "name - Copy.ext".
                mode = OverwriteMode::KeepBoth;
                dest_dir.to_path_buf()
            }
        } else if is_dir {
            check_not_inside_source(&canonical, dest_dir)?;
            let target = dest_dir.join(name);
            if overwrite == OverwriteMode::KeepBoth && target.exists() && !target.is_dir() {
                free_name(dest_dir, name, false)
            } else {
                target
            }
        } else {
            dest_dir.to_path_buf()
        };
        jobs.push(CopyJob {
            source: source.clone(),
            destination,
            options: CopyOptions {
                move_files: is_move,
                no_tui: true,
                overwrite: mode,
                ..Default::default()
            },
        });
    }
    Ok(jobs)
}

/// The destination files that `jobs` would land on, which the overwrite choice applies
/// to, as paths relative to the paste folder. A copy into its own folder lands on nothing,
/// since it becomes "name - Copy". Only a folder merged into an existing one is scanned.
pub fn find_conflicts(jobs: &[CopyJob]) -> Result<Vec<PathBuf>> {
    let mut conflicts = Vec::new();
    for job in jobs {
        if job.source.is_dir() {
            let shown = PathBuf::from(job.destination.file_name().unwrap_or_default());
            match std::fs::metadata(&job.destination) {
                Ok(metadata) if metadata.is_dir() => {
                    for entry in scanner::scan(&job.source, job.options.recursive)? {
                        if !entry.is_directory && job.destination.join(&entry.relative_path).exists() {
                            conflicts.push(shown.join(&entry.relative_path));
                        }
                    }
                }
                Ok(_) => conflicts.push(shown), // a file where the folder would go
                Err(_) => {}
            }
        } else {
            let name = job.source.file_name().unwrap_or_default();
            let target = job.destination.join(name);
            if target.exists() && !is_same_file(&job.source, &target) {
                conflicts.push(PathBuf::from(name));
            }
        }
    }
    Ok(conflicts)
}

/// The first free folder name in `dir`: "name - Copy", "name - Copy (2)"... with `as_copy`,
/// otherwise "name (2)", "name (3)"...
fn free_name(dir: &Path, name: &OsStr, as_copy: bool) -> PathBuf {
    let first = if as_copy { 1 } else { 2 };
    (first..)
        .map(|n| dir.join(numbered_name(name, n, as_copy, false)))
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
        .expect("a numbered name is free")
}
