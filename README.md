# HyperCopy

A fast file copier for Windows, written in Rust. It adds **Paste with HyperCopy** to Explorer's
right-click menu and shows a progress window with a live speed graph, pause/resume and cancel. A
command-line version with a terminal dashboard is included.

Copy or cut files in Explorer as usual, then right-click the destination folder and choose
**Paste with HyperCopy**. Explorer's normal **Paste** is still there whenever you want it.
Opened from the Start menu instead, HyperCopy shows a small window to choose what to copy or move
and where it goes; anything already copied in Explorer is filled in.

## Why it is fast

HyperCopy copies each file with Windows' own `CopyFileExW` and runs many small files at once:

| File size | How it is copied |
| --- | --- |
| Under 64 KB | Up to 16 files at a time |
| 64 KB – 100 MB | One at a time, with live progress, pause and cancel |
| 100 MB and up (fixed drives) | One at a time, bypassing the system cache (`COPY_FILE_NO_BUFFERING`) |

On current Windows, `CopyFileExW` copies inside the kernel, so Microsoft Defender can tell that a
new file is a copy of one it already scanned and skip scanning it again. Reading and writing each
file in the program instead costs about 2.5 times as much per small file, which is what made
HyperCopy 0.2.0 slow on folders with many small files. `CopyFileExW` also keeps attributes,
alternate data streams and both file times.

With `--verify`, HyperCopy reads and writes the files itself so it can hash them on the way: small
files in parallel batches, medium files in 1 MB chunks, and large files with unbuffered overlapped
I/O through an I/O completion port (IOCP). It then re-reads each copy and compares xxHash3
checksums.

**Benchmark** (December 2026: this project's `2026` folder of coursework, 160,998 files and
23.96 GB, from one NVMe SSD to another):

| Tool | Time |
| --- | --- |
| Explorer's copy engine (Shell `CopyHere`) | 675 s |
| robocopy (Windows' `CopyFile`, one file at a time) | 79.0 s |
| HyperCopy 0.2.0, Paste with HyperCopy | 102.5 s |
| HyperCopy 0.3.0, Paste with HyperCopy | **30.8 s** |

86% of those bytes are 14 files of 1–2 GB, which every tool copies at the drive's speed
(about 2.8 GB/s here). The difference is in the other 160,984 files.

## Safe by default

- **Asks before replacing.** When pasted files already exist, HyperCopy asks whether to replace
  them, keep both (the new copy gets a number, like `report (2).pdf`), replace only older files,
  or skip them. The command line never replaces a newer file by default (`--overwrite if-newer`);
  `always`, `never`, `if-different` (compare size, then content hash) and `keep-both` are
  available too.
- **Pastes like Explorer.** Pasting into the folder an item is already in makes `name - Copy`;
  pasting a folder into itself is refused.
- **Instant moves within a drive.** Moving to a new place on the same drive is a rename, as in
  Explorer, so it takes no time and needs no free space.
- **Keeps what Explorer keeps.** Copies keep the source's modified and created times, its
  read-only, hidden and system attributes, and its alternate data streams, including the
  "downloaded from the internet" mark that makes Windows warn before opening a download.
- **Never follows folder links.** A junction or folder symlink inside a copied folder becomes an
  empty folder, as in Explorer, so a copy cannot pull in files from elsewhere and a move cannot
  delete them.
- **Keeps going past unreadable folders.** A subfolder that cannot be read is reported as one
  failed item; everything else is still copied.
- **No half-copied files.** If a copy is cancelled or fails, the partial destination file is deleted,
  so it can't later pass for a finished copy.
- **Retries.** Failed files get up to 3 more rounds, half a second apart, which handles files that
  were briefly locked by an antivirus scan or another program.
- **Optional verification.** `--verify` re-reads both files and compares xxHash3 checksums.
- **Safe moves.** Cut/move deletes a source file only after its own copy succeeded.
- **Dry run.** `--dry-run` lists what would be copied and skipped without touching anything.

## How the Explorer integration works

The installer starts a small background watcher (`HyperCopy.exe --daemon`) and adds it to the
user's startup programs. The watcher listens for clipboard changes with
`AddClipboardFormatListener`. When the clipboard holds files (`CF_HDROP`), it adds the
**Paste with HyperCopy** entry under `HKCU`; when it doesn't, it removes the entry, so the menu only
appears when there is something to paste.

Pasting reads the file list from `CF_HDROP` and Explorer's `Preferred DropEffect` to tell a copy from
a cut (move). Everything is per user, so no administrator rights are needed.

On Windows 11 the entry sits under **Show more options**. Virtual clipboard items (some cloud or
email attachments) are not supported, since they are not real file paths.

## Install

Download from [Releases](../../releases):

- **`HyperCopy_0.3.0_x64-setup.exe`**: installs for the current user and sets up the Explorer
  integration.
- **`HyperCopy_0.3.0_x64_portable.zip`**: unzip anywhere and run `register.bat` to add the
  Explorer integration; `unregister.bat` removes it.

Requires Windows 10 or 11 with the WebView2 runtime (built into Windows 11; the installer downloads
it if missing).

## Command line

```text
hypercopy-cli <SOURCE> <DEST> [options]

  -v, --verify            Verify copied files with xxHash3
  -m, --move              Delete each source after its copy succeeds
      --overwrite <MODE>  always | never | if-newer (default) | if-different | keep-both
      --dry-run           Show what would be copied, change nothing
      --retry <N>         Retry rounds for failed files (default 3)
  -t, --threads <N>       Threads for small-file batches
      --buffer-size <S>   Buffer size, e.g. 4MB
      --no-recursive      Copy only the top level of a folder
      --no-tui            Plain output instead of the live dashboard
      --log <FILE>        Write a per-file report (tab-separated)
```

Example: `hypercopy-cli D:\Photos E:\Backup\Photos --verify --log copy-report.tsv`

The dashboard (built with ratatui) shows overall progress, a speed sparkline, the current file and
I/O strategy, and an ETA. Press `q` or `Esc` to cancel safely.

## Built with

| Part | Technology |
| --- | --- |
| Copy engine and CLI | Rust 2024, `windows` crate (Win32 file I/O, IOCP, `VirtualAlloc` buffers), xxHash3, clap, ratatui |
| Progress window | Tauri 2, TypeScript, Vite, plain CSS with an SVG speed graph |
| Explorer integration | Win32 clipboard listener, per-user registry entries |
| Installer | NSIS through the Tauri bundler, with custom install and uninstall hooks |

## Project structure

```text
src/
  engine/
    mod.rs          job pipeline: scan, skip rules, strategy split, retries, moves
    native.rs       copies through CopyFileExW (everything without --verify)
    copy_small.rs   parallel batch copy for small files
    copy_large.rs   unbuffered IOCP copy for large files (with --verify)
    iocp.rs         completion port wrapper
    buffers.rs      sector-aligned buffer pool
    strategy.rs     per-file strategy selection
    verify.rs       xxHash3 verification
  paste.rs          Explorer-style paste: one job per item, "name - Copy", conflict lookup
  scanner.rs        folder scan and drive detection
  tui.rs            terminal dashboard
  main.rs, cli.rs   command-line tool
tests/engine.rs     end-to-end tests on real files
tests/paste.rs      paste rules on real files
hypercopy-ui/
  src/              start screen, conflict prompt and progress window (TypeScript, HTML, CSS)
  src-tauri/        Tauri app: clipboard watcher, paste handling, registry, installer hooks
installers/         register.bat / unregister.bat for the portable version
```

## Build from source

Needs Rust (built and tested with the `x86_64-pc-windows-gnu` toolchain) and Node.js 18+.

```bash
cargo test -p hypercopy                 # engine tests
cargo build -p hypercopy --release      # CLI -> target/release/hypercopy-cli.exe

cd hypercopy-ui
npm install
npm run tauri build                     # app + installer -> target/release/bundle/nsis/
```

The tests copy real files in a temporary folder and check every strategy, verification, the skip
and keep-both rules, moves (renames and copy-then-delete), dry runs, retrying a locked file,
cancelling a large copy mid-way, and pasting: same-name files, the same folder, and a folder into
itself.

## Roadmap

- Detect HDD vs SSD vs NVMe instead of treating every fixed drive as an SSD, then tune thresholds
  per drive type
- Settings for verification, concurrency and transfer presets
