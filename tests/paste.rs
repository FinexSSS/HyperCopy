//! Tests for pasting into a folder, as the desktop app's Paste with HyperCopy does.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use hypercopy::engine;
use hypercopy::paste::{find_conflicts, paste_jobs};
use hypercopy::types::{CopyResult, CopyStatus, JobStats, OverwriteMode};

/// A unique scratch folder, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hypercopy-paste-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn paste(sources: &[PathBuf], dest: &Path, is_move: bool, overwrite: OverwriteMode) -> Vec<CopyResult> {
    let jobs = paste_jobs(sources, dest, is_move, overwrite).unwrap();
    jobs.iter()
        .flat_map(|job| {
            engine::execute_job(job, Arc::new(JobStats::default()), Arc::new(AtomicBool::new(false))).unwrap()
        })
        .collect()
}

#[test]
fn a_pasted_file_lands_in_the_folder() {
    // Regression: the app made "<folder>\report.txt" the destination, so the engine created a
    // folder named report.txt, and failed outright when a file of that name already existed.
    let scratch = Scratch::new("file");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write(&src.join("report.txt"), "new");
    fs::create_dir_all(&dst).unwrap();

    paste(&[src.join("report.txt")], &dst, false, OverwriteMode::IfNewer);
    assert!(dst.join("report.txt").is_file());
    assert_eq!(read(&dst.join("report.txt")), "new");

    write(&dst.join("report.txt"), "old");
    let skipped = paste(&[src.join("report.txt")], &dst, false, OverwriteMode::Never);
    assert!(matches!(skipped[0].status, CopyStatus::Skipped));
    assert_eq!(read(&dst.join("report.txt")), "old");

    let replaced = paste(&[src.join("report.txt")], &dst, false, OverwriteMode::Always);
    assert!(matches!(replaced[0].status, CopyStatus::Success), "{:?}", replaced[0].status);
    assert_eq!(read(&dst.join("report.txt")), "new");

    paste(&[src.join("report.txt")], &dst, false, OverwriteMode::KeepBoth);
    assert_eq!(read(&dst.join("report.txt")), "new");
    assert_eq!(read(&dst.join("report (2).txt")), "new");
}

#[test]
fn pasting_into_the_same_folder_makes_copies() {
    let scratch = Scratch::new("same");
    let dir = scratch.0.join("dir");
    write(&dir.join("report.txt"), "r");
    write(&dir.join("Photos/a.jpg"), "a");
    let sources = [dir.join("report.txt"), dir.join("Photos")];

    for _ in 0..2 {
        let jobs = paste_jobs(&sources, &dir, false, OverwriteMode::IfNewer).unwrap();
        assert!(find_conflicts(&jobs).unwrap().is_empty(), "a copy beside the original is no conflict");
        paste(&sources, &dir, false, OverwriteMode::IfNewer);
    }

    assert_eq!(read(&dir.join("report.txt")), "r");
    assert_eq!(read(&dir.join("report - Copy.txt")), "r");
    assert_eq!(read(&dir.join("report - Copy (2).txt")), "r");
    assert_eq!(read(&dir.join("Photos/a.jpg")), "a");
    assert_eq!(read(&dir.join("Photos - Copy/a.jpg")), "a");
    assert_eq!(read(&dir.join("Photos - Copy (2)/a.jpg")), "a");
}

#[test]
fn moving_into_the_same_folder_does_nothing() {
    let scratch = Scratch::new("samemove");
    let dir = scratch.0.join("dir");
    write(&dir.join("report.txt"), "r");
    let jobs = paste_jobs(&[dir.join("report.txt")], &dir, true, OverwriteMode::IfNewer).unwrap();
    assert!(jobs.is_empty());
    assert_eq!(read(&dir.join("report.txt")), "r");
}

#[test]
fn pasting_a_folder_into_itself_is_an_error() {
    let scratch = Scratch::new("itself");
    let photos = scratch.0.join("Photos");
    write(&photos.join("sub/a.jpg"), "a");
    for dest in [photos.clone(), photos.join("sub")] {
        assert!(paste_jobs(&[photos.clone()], &dest, false, OverwriteMode::Always).is_err());
    }
}

#[test]
fn conflicts_are_the_files_that_already_exist() {
    let scratch = Scratch::new("conflicts");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write(&src.join("report.txt"), "r");
    write(&src.join("notes.txt"), "n");
    for file in ["a.jpg", "b.jpg", "sub/c.jpg"] {
        write(&src.join("Photos").join(file), file);
    }
    for file in ["report.txt", "Photos/a.jpg", "Photos/sub/c.jpg", "other.txt"] {
        write(&dst.join(file), "old");
    }

    let sources = [src.join("report.txt"), src.join("notes.txt"), src.join("Photos")];
    let jobs = paste_jobs(&sources, &dst, false, OverwriteMode::IfNewer).unwrap();
    let mut conflicts = find_conflicts(&jobs).unwrap();
    conflicts.sort();
    let expected: Vec<PathBuf> = ["Photos/a.jpg", "Photos/sub/c.jpg", "report.txt"].iter().map(PathBuf::from).collect();
    assert_eq!(conflicts, expected);
}

#[test]
fn keep_both_renames_a_folder_that_would_land_on_a_file() {
    let scratch = Scratch::new("folderfile");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write(&src.join("Photos/a.jpg"), "a");
    write(&dst.join("Photos"), "a file without an extension");

    paste(&[src.join("Photos")], &dst, false, OverwriteMode::KeepBoth);
    assert!(dst.join("Photos").is_file());
    assert_eq!(read(&dst.join("Photos (2)/a.jpg")), "a");
}
