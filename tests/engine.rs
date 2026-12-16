//! End-to-end tests for the copy engine: real files in a temporary folder.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hypercopy::engine;
use hypercopy::types::{CopyJob, CopyOptions, CopyStatus, JobStats, OverwriteMode};

/// A unique scratch folder, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hypercopy-test-{}-{}", name, std::process::id()));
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

fn write_file(path: &Path, len: usize, seed: u8) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect();
    fs::write(path, data).unwrap();
}

/// Small, medium and large (unbuffered path) files in nested folders.
fn make_tree(root: &Path) {
    for i in 0..40 {
        write_file(&root.join(format!("small/{i}.txt")), i * 997, i as u8);
    }
    write_file(&root.join("medium/a.bin"), 3 * 1024 * 1024 + 17, 7);
    write_file(&root.join("medium/nested/b.bin"), 200_000, 9);
    // Above the 100 MB threshold and not a multiple of the 4 KB sector size.
    write_file(&root.join("large/big.iso"), 100 * 1024 * 1024 + 1234, 3);
}

fn job(source: &Path, destination: &Path, options: CopyOptions) -> CopyJob {
    CopyJob {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        options: CopyOptions { no_tui: true, ..options },
    }
}

fn run(job: &CopyJob) -> anyhow::Result<Vec<hypercopy::types::CopyResult>> {
    engine::execute_job(job, Arc::new(JobStats::default()), Arc::new(AtomicBool::new(false)))
}

fn assert_same_tree(a: &Path, b: &Path) {
    let mut checked = 0;
    let mut stack = vec![a.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(&dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let other = b.join(path.strip_prefix(a).unwrap());
            assert_eq!(fs::read(&path).unwrap(), fs::read(&other).unwrap(), "{}", other.display());
            checked += 1;
        }
    }
    assert!(checked > 0);
}

#[test]
fn copies_every_strategy_and_verifies() {
    let scratch = Scratch::new("verify");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    make_tree(&src);

    let stats = Arc::new(JobStats::default());
    let options = CopyOptions { verify: true, ..Default::default() };
    let results = engine::execute_job(&job(&src, &dst, options), stats.clone(), Arc::new(AtomicBool::new(false))).unwrap();

    assert_eq!(results.len(), 43);
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Verified)), "{results:#?}");
    assert_same_tree(&src, &dst);
    // Sector padding on the large file must not inflate the progress total.
    assert_eq!(stats.bytes_done.load(Ordering::Relaxed), stats.total_bytes.load(Ordering::Relaxed));
    // Every copy path keeps the source's modified time.
    for file in ["small/5.txt", "medium/a.bin", "large/big.iso"] {
        let modified = |root: &Path| fs::metadata(root.join(file)).unwrap().modified().unwrap();
        assert_eq!(modified(&src), modified(&dst), "{file}");
    }
}

#[test]
fn if_newer_skips_unchanged_and_copies_updated() {
    let scratch = Scratch::new("ifnewer");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("one.txt"), 1000, 1);
    write_file(&src.join("two.txt"), 2000, 2);
    run(&job(&src, &dst, CopyOptions::default())).unwrap();

    let again = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    assert!(again.iter().all(|r| matches!(r.status, CopyStatus::Skipped)));

    std::thread::sleep(Duration::from_millis(20));
    let mut file = fs::OpenOptions::new().append(true).open(src.join("two.txt")).unwrap();
    file.write_all(b"changed").unwrap();
    drop(file);

    let updated = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    let copied: Vec<_> = updated
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Success))
        .map(|r| r.entry.relative_path.clone())
        .collect();
    assert_eq!(copied, vec![PathBuf::from("two.txt")]);
    assert_same_tree(&src, &dst);
}

#[test]
fn large_copy_without_verify_is_complete() {
    // Regression: reads were refilled only after a read finished, so when writes held every
    // buffer the unbuffered copy could stop at 64 MB and still report success.
    let scratch = Scratch::new("large-noverify");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("big.bin"), 150 * 1024 * 1024 + 4321, 5);
    let results = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");
    assert_same_tree(&src, &dst);
}

#[test]
fn if_different_compares_content_not_dates() {
    let scratch = Scratch::new("ifdifferent");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("same.txt"), 1500, 1);
    write_file(&src.join("edited.txt"), 1500, 2);
    let options = || CopyOptions { overwrite: OverwriteMode::IfDifferent, ..Default::default() };
    run(&job(&src, &dst, options())).unwrap();

    // Both sources become newer, but only one changes content (keeping its size).
    std::thread::sleep(Duration::from_millis(20));
    write_file(&src.join("same.txt"), 1500, 1);
    write_file(&src.join("edited.txt"), 1500, 3);

    let results = run(&job(&src, &dst, options())).unwrap();
    let copied: Vec<_> = results
        .iter()
        .filter(|r| matches!(r.status, CopyStatus::Success))
        .map(|r| r.entry.relative_path.clone())
        .collect();
    assert_eq!(copied, vec![PathBuf::from("edited.txt")]);
    assert_same_tree(&src, &dst);
}

#[test]
fn never_mode_keeps_existing_files() {
    let scratch = Scratch::new("never");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("keep.txt"), 500, 1);
    write_file(&dst.join("keep.txt"), 10, 9);
    let options = CopyOptions { overwrite: OverwriteMode::Never, ..Default::default() };
    run(&job(&src, &dst, options)).unwrap();
    assert_eq!(fs::metadata(dst.join("keep.txt")).unwrap().len(), 10);
}

#[test]
fn move_removes_sources_after_copy() {
    let scratch = Scratch::new("move");
    let (src, dst, reference) = (scratch.0.join("src"), scratch.0.join("dst"), scratch.0.join("reference"));
    for root in [&src, &reference] {
        write_file(&root.join("a/one.bin"), 300_000, 4);
        write_file(&root.join("a/b/two.txt"), 1200, 5);
    }
    // An existing destination is merged into, so this takes the copy-and-delete path
    // rather than a rename.
    fs::create_dir_all(&dst).unwrap();

    let options = CopyOptions { move_files: true, ..Default::default() };
    let results = run(&job(&src, &dst, options)).unwrap();

    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)));
    assert!(!src.exists(), "source folder should be gone after a move");
    assert_same_tree(&reference, &dst);
}

#[test]
fn move_within_a_volume_is_a_rename() {
    let scratch = Scratch::new("rename");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("new/dst"));
    write_file(&src.join("a/one.bin"), 300_000, 4);
    write_file(&src.join("two.txt"), 1200, 5);
    // A hard link still shares the moved file after a rename, but not after copy and delete.
    let link = scratch.0.join("link.bin");
    fs::hard_link(src.join("a/one.bin"), &link).unwrap();

    let options = CopyOptions { move_files: true, ..Default::default() };
    let results = run(&job(&src, &dst, options)).unwrap();

    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)));
    assert!(!src.exists());
    assert_eq!(fs::metadata(dst.join("two.txt")).unwrap().len(), 1200);
    fs::write(dst.join("a/one.bin"), b"renamed").unwrap();
    assert_eq!(fs::read(&link).unwrap(), b"renamed");
}

#[test]
fn keep_both_copies_under_free_names() {
    let scratch = Scratch::new("keepboth");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("a.txt"), 100, 1);
    write_file(&src.join("a (2).txt"), 200, 2);
    write_file(&src.join("sub/b.txt"), 300, 3);
    write_file(&dst.join("a.txt"), 10, 9);
    write_file(&dst.join("sub/b.txt"), 20, 9);

    let options = CopyOptions { overwrite: OverwriteMode::KeepBoth, ..Default::default() };
    run(&job(&src, &dst, options)).unwrap();

    let len = |path: &str| fs::metadata(dst.join(path)).unwrap().len();
    assert_eq!(len("a.txt"), 10, "the existing file is kept");
    assert_eq!(len("a (2).txt"), 200, "a source file named a (2).txt keeps its name");
    assert_eq!(len("a (3).txt"), 100, "so a.txt has to skip that name");
    assert_eq!(len("sub/b.txt"), 20);
    assert_eq!(len("sub/b (2).txt"), 300);
}

#[test]
fn refuses_to_copy_a_folder_into_itself() {
    let scratch = Scratch::new("intoitself");
    let src = scratch.0.join("src");
    write_file(&src.join("one.txt"), 100, 1);
    for destination in [src.clone(), src.join("inside"), src.join("inside/deeper")] {
        let result = run(&job(&src, &destination, CopyOptions::default()));
        assert!(result.is_err(), "{}", destination.display());
    }
    assert!(!src.join("inside").exists());
}

#[test]
fn dry_run_copies_nothing() {
    let scratch = Scratch::new("dryrun");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("a/one.txt"), 100, 1);
    write_file(&src.join("two.txt"), 200, 2);

    let options = CopyOptions { dry_run: true, move_files: true, ..Default::default() };
    let results = run(&job(&src, &dst, options)).unwrap();

    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Planned)));
    assert!(!dst.exists(), "a dry run must not create the destination");
    assert!(src.join("two.txt").exists(), "a dry-run move must not delete sources");
}

#[test]
fn retry_copies_a_file_that_was_briefly_locked() {
    use std::os::windows::fs::OpenOptionsExt;

    let scratch = Scratch::new("retry");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("locked.bin"), 500_000, 8);

    // Hold the file with no sharing, as an antivirus scan or open editor might.
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(src.join("locked.bin")).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(lock);
    });

    let results = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    release.join().unwrap();

    assert!(matches!(results[0].status, CopyStatus::Success), "{:?}", results[0].status);
    assert_same_tree(&src, &dst);
}

#[test]
fn cancel_leaves_no_partial_large_file() {
    let scratch = Scratch::new("cancel");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("big.iso"), 160 * 1024 * 1024, 6);

    let stats = Arc::new(JobStats::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let copy = {
        let (stats, cancel, job) = (stats.clone(), cancel.clone(), job(&src, &dst, CopyOptions::default()));
        std::thread::spawn(move || engine::execute_job(&job, stats, cancel))
    };

    // Freeze the copy part-way through, then cancel it.
    while stats.bytes_done.load(Ordering::Relaxed) == 0 && !copy.is_finished() {
        std::thread::yield_now();
    }
    stats.paused.store(true, Ordering::Relaxed);
    cancel.store(true, Ordering::Relaxed);

    let result = copy.join().unwrap();
    assert!(result.is_err(), "a cancelled job should report an error");
    assert!(!dst.join("big.iso").exists(), "the partial file should be removed");
}

/// File attributes, such as 0x1 read-only and 0x2 hidden.
fn attributes(path: &Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path).unwrap().file_attributes()
}

fn set_attributes(path: &Path, flags: &str) {
    assert!(std::process::Command::new("attrib").arg(flags).arg(path).status().unwrap().success());
}

/// A path's alternate data stream, such as `file.exe:Zone.Identifier`.
fn stream(path: &Path, name: &str) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(format!(":{name}"));
    PathBuf::from(path)
}

#[test]
fn copies_keep_attributes_and_the_downloaded_from_internet_mark() {
    let scratch = Scratch::new("attributes");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("small-ro.txt"), 1000, 1);
    write_file(&src.join("medium-hidden.bin"), 300_000, 2);
    write_file(&src.join(".git/config"), 100, 3);
    write_file(&src.join("downloads/setup.exe"), 5000, 4);
    write_file(&src.join("downloads/archive.zip"), 300_000, 5);
    set_attributes(&src.join("small-ro.txt"), "+R");
    set_attributes(&src.join("medium-hidden.bin"), "+H");
    set_attributes(&src.join(".git"), "+H");
    let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    for file in ["downloads/setup.exe", "downloads/archive.zip"] {
        fs::write(stream(&src.join(file), "Zone.Identifier"), mark).unwrap();
    }

    let results = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");

    assert_ne!(attributes(&dst.join("small-ro.txt")) & 0x1, 0, "read-only kept");
    assert_ne!(attributes(&dst.join("medium-hidden.bin")) & 0x2, 0, "hidden file kept hidden");
    assert_ne!(attributes(&dst.join(".git")) & 0x2, 0, "hidden folder kept hidden");
    for file in ["downloads/setup.exe", "downloads/archive.zip"] {
        assert_eq!(fs::read(stream(&dst.join(file), "Zone.Identifier")).unwrap(), mark, "{file}");
        // Writing the stream must not leave the copy with a new modified time.
        let modified = |root: &Path| fs::metadata(root.join(file)).unwrap().modified().unwrap();
        assert_eq!(modified(&src), modified(&dst), "{file}");
    }
    for root in [&src, &dst] {
        set_attributes(&root.join("small-ro.txt"), "-R");
    }
}

#[test]
fn replace_overwrites_a_read_only_file() {
    let scratch = Scratch::new("replace-ro");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("a.txt"), 500, 1);
    write_file(&src.join("b.bin"), 300_000, 2);
    for file in ["a.txt", "b.bin"] {
        write_file(&dst.join(file), 10, 9);
        set_attributes(&dst.join(file), "+R");
    }

    let options = CopyOptions { overwrite: OverwriteMode::Always, retry_count: 0, ..Default::default() };
    let results = run(&job(&src, &dst, options)).unwrap();

    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");
    assert_same_tree(&src, &dst);
}

/// Makes `link` a directory junction to `target`; no administrator rights needed.
fn junction(link: &Path, target: &Path) {
    use std::os::windows::process::CommandExt;
    let status = std::process::Command::new("cmd")
        .raw_arg(format!("/c mklink /J \"{}\" \"{}\" >nul", link.display(), target.display()))
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn a_junction_becomes_an_empty_folder_and_is_never_followed() {
    let scratch = Scratch::new("junction");
    let (src, outside) = (scratch.0.join("src"), scratch.0.join("outside"));
    write_file(&src.join("real/r.txt"), 100, 1);
    write_file(&outside.join("inside.txt"), 100, 2);
    junction(&src.join("link"), &outside);

    // A copy makes an empty folder where the junction was, as Explorer does.
    let dst = scratch.0.join("dst");
    let results = run(&job(&src, &dst, CopyOptions::default())).unwrap();
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");
    assert!(dst.join("real/r.txt").exists());
    assert!(dst.join("link").is_dir());
    assert_eq!(attributes(&dst.join("link")) & 0x400, 0, "a plain folder, not a link");
    assert_eq!(fs::read_dir(dst.join("link")).unwrap().count(), 0);

    // A move through copy and delete (into an existing folder) removes the junction, never
    // the files it points to.
    let merged = scratch.0.join("merged");
    fs::create_dir_all(&merged).unwrap();
    let options = CopyOptions { move_files: true, ..Default::default() };
    let results = run(&job(&src, &merged, options)).unwrap();
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");
    assert!(!src.exists(), "the moved folder is gone");
    assert!(outside.join("inside.txt").exists(), "the junction's target is untouched");
}

#[test]
fn progress_counts_every_byte_once_without_verify() {
    let scratch = Scratch::new("progress");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    make_tree(&src);
    let stats = Arc::new(JobStats::default());
    let results = engine::execute_job(&job(&src, &dst, CopyOptions::default()), stats.clone(), Arc::new(AtomicBool::new(false))).unwrap();
    assert!(results.iter().all(|r| matches!(r.status, CopyStatus::Success)), "{results:#?}");
    assert_eq!(stats.files_done.load(Ordering::Relaxed), 43);
    assert_eq!(stats.bytes_done.load(Ordering::Relaxed), stats.total_bytes.load(Ordering::Relaxed));
    assert_same_tree(&src, &dst);
}

#[test]
fn cancel_leaves_no_partial_medium_file() {
    let scratch = Scratch::new("cancel-medium");
    let (src, dst) = (scratch.0.join("src"), scratch.0.join("dst"));
    write_file(&src.join("medium.bin"), 90 * 1024 * 1024, 6);

    let stats = Arc::new(JobStats::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let copy = {
        let (stats, cancel, job) = (stats.clone(), cancel.clone(), job(&src, &dst, CopyOptions::default()));
        std::thread::spawn(move || engine::execute_job(&job, stats, cancel))
    };

    // Pause part-way through (the copy then waits inside Windows' progress callback),
    // then cancel.
    while stats.bytes_done.load(Ordering::Relaxed) == 0 && !copy.is_finished() {
        std::thread::yield_now();
    }
    stats.paused.store(true, Ordering::Relaxed);
    cancel.store(true, Ordering::Relaxed);

    assert!(copy.join().unwrap().is_err(), "a cancelled job should report an error");
    assert!(!dst.join("medium.bin").exists(), "the partial file should be removed");
    assert_eq!(stats.bytes_done.load(Ordering::Relaxed), 0, "its bytes are taken back out");
}
