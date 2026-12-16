# HyperCopy — Project State

**Updated:** 2026-12-17

HyperCopy is a Windows file copier with a Rust transfer engine and a Tauri progress window. Explorer integration uses the normal clipboard, so the user can choose **Paste with HyperCopy** or keep using Explorer's regular **Paste**.

## Current work

`cargo test -p hypercopy` runs 26 tests, all passing; `cargo test -p hypercopy-ui --lib` runs 1.

Fixed in 0.3.0 (2026-12-17):

- **Many small files were slow** (reported: copying `2026` to D: was much slower than Explorer). Each small file cost about 590 µs single-threaded when HyperCopy read and wrote it itself, against 229 µs with Windows' `CopyFileExW`; 16 threads only brought HyperCopy to ~30 s for a 51,000-file folder. On current Windows, `CopyFileExW` copies in the kernel, so Microsoft Defender can tell a new file is a copy of one it already scanned and skip it. Without `--verify`, every file now goes through `CopyFileExW` (`src/engine/native.rs`): small files on up to 16 threads (92 µs per file at 8 threads), medium files with a progress callback for progress, pause and cancel, large files with `COPY_FILE_NO_BUFFERING` (the same 2.79 GB/s as the IOCP path and robocopy on NVMe). `--verify` keeps the in-house read/write and IOCP paths, which hash while copying. Both drives here are NVMe, so drive type was not the cause; HDD detection is still on the roadmap.
- Found by probing edge cases and running the same cases through Explorer's engine (`Shell.Application` CopyHere/MoveHere): copies now keep read-only, hidden and system attributes and alternate data streams (Zone.Identifier, the "downloaded from the internet" mark); Replace works on read-only destinations; a junction or folder symlink becomes an empty folder and is never followed (a move removes the link, never its target); an unreadable subfolder is one failed item instead of aborting the job, and is not retried.
- App: one clipboard watcher per session (named mutex `Local\HyperCopyClipboardWatcher`); the clipboard is emptied after a fully successful move, as Explorer does; progress on the taskbar button; fixed-size, centred window; the speed chart fills its box; time remaining uses the average speed of the last few seconds.

Fixed in 0.2.0 (2026-12-15), from user reports and a review of the paste flow:

- **Pasting a file whose name already existed failed, and pasting any single file made a folder.** The app set a pasted file's destination to `<folder>\<name>`, which the engine treats as the folder to copy into, so `report.txt` was copied to `report.txt\report.txt`; when a file `report.txt` already existed, that folder could not be created and the paste failed. The paste rules now live in the engine (`src/paste.rs`, covered by `tests/paste.rs`): a file is copied into the folder, a folder becomes `<folder>\<name>`.
- **Conflict prompt.** Before a paste starts, the app counts destination files that already exist (scanning only folders that are being merged) and asks: Replace, Keep both, Replace older files, or Skip. Keep both is the new `OverwriteMode::KeepBoth` (`--overwrite keep-both`): "name (2).ext", never colliding with another file of the same job.
- **Same folder and into itself.** Copying an item into the folder it is already in makes "name - Copy" (Explorer's naming) instead of silently skipping it; moving it there does nothing. Copying a folder into itself or a subfolder is refused, in the engine too.
- **Start screen.** Opened from the Start menu, the app showed an unlabelled folder picker (or an alert when the clipboard was empty). It now shows From / To / Copy-or-Move, filled from the clipboard.
- **Pasting into a drive root failed.** The menu command is `--paste "%V"`; for `D:\` the backslash escapes the closing quote, so the app got `D:"`. `paste_folder_arg` repairs it.
- **Closing the window mid-copy left a partial file** (pre-allocated to full size, so it later looked complete). The close is now turned into a cancel, the engine removes the partial file, and the window closes when the copy has stopped.
- **Errors** are listed per file in the window instead of an alert saying only "Completed with errors".
- **Moves within one volume are a rename** (instant, as in Explorer) when nothing exists at the destination yet; otherwise copy then delete, as before.
- The title bar now follows the progress: Tauri does not copy `document.title` to the window, so it always read "0% complete".
- The window now closes after a transfer. The page's `window.close()` only removes the web view in Tauri and leaves an empty window; the page now destroys the window through the Tauri API.

Checked end to end on the real `HyperCopy.exe` (release build, driven through UI Automation with files put on the clipboard): a same-name paste into a `subst` drive root with Replace, a same-folder paste, the start screen, and closing the window during an 8 GB copy (the partial file was removed). That test found that a launcher may add a trailing space after `"D:\"`, so `paste_folder_arg` trims spaces too.

Fixed on 2026-11-29 (found by the new Windows CI, which builds and runs `cargo test -p hypercopy`):

- **Large copies could stop early and still report success.** Reads were refilled only when a read finished, so when writes held all 16 buffers no read was queued and the copy ended after 64 MB, with the file then truncated to its full size. With `--verify` the mismatch was caught and retried; without it (the Explorer paste flow) the copy was silently incomplete. The read queue is now refilled after every batch of completions; `large_copy_without_verify_is_complete` covers it. Installers built before this fix have the bug and should be rebuilt.
- IOCP wait timeouts were treated as errors: the windows crate reports WAIT_TIMEOUT as the HRESULT `0x80070102`, not `258`. A real port failure now cancels pending I/O and goes through normal cleanup instead of returning early.
- New `--overwrite if-different` (`OverwriteMode::IfDifferent`): copy only when size or content hash differ.

Fixed on 2026-10-25:

- Large-file copies no longer report success after a failed read or write; the file falls back to the buffered path.
- A cancelled or failed copy deletes its partial destination file, so `IfNewer` cannot later skip it as up to date.
- `--verify` now covers files of 100 MB and up; progress no longer overshoots from sector padding.
- Copies keep the source's modified and created times.
- `--dry-run` really copies nothing (it previously copied, and with `--move` deleted, everything); `--retry`, `--threads` and `--log` now work; `--no-recursive` replaces a `-r` flag that could not be turned off; the unimplemented `--preserve-all` was removed.
- The desktop app is now `HyperCopy.exe` (product name HyperCopy) and the CLI is `hypercopy-cli.exe`, so the two no longer overwrite each other in `target/`.
- The NSIS hook takes `WebView2Loader.dll` from the build output instead of `E:\TeraCopy`. The MSI target was dropped because MSI installs skip the hooks that set up the Explorer integration.

The benchmark below is a historical measurement from 2026-06-24; it has not been reproduced during the current work.

## Historical benchmark

Dataset: `2026` — 160,998 files, 23.96 GB.

- Windows Explorer COM API: 362 seconds
- HyperCopy: 106 seconds
- HyperCopy overwrite mode: 300 seconds

## Install and use

- **Installer:** run `HyperCopy_0.3.0_x64-setup.exe` (from the GitHub release, or `target/release/bundle/nsis/` after `npm run tauri build`). The *Build installer* workflow builds it and the portable zip on Windows with Rust 1.99 (windows-gnu); newer Cargo breaks tauri-build 2.6.3's WebView2Loader.dll copy. Its NSIS hook starts the per-user clipboard watcher. The older `installers/hypercopy-ui_*` builds predate the 2026-10-25 fixes.
- **Portable:** keep `HyperCopy.exe` and `WebView2Loader.dll` with `register.bat`, run `register.bat`, and run `unregister.bat` to remove integration. The release's portable zip has this layout.
- In Explorer, use normal **Copy** or **Cut**. At the destination, right-click the folder or its background and choose **Paste with HyperCopy**. The regular Explorer **Paste** command remains available separately.
- On Windows 11, the legacy context menu entry may be under **Show more options**.

Explorer Cut is treated as a move: within one volume, an item whose destination does not exist yet is renamed; otherwise HyperCopy deletes each source file after its copy succeeds. Each pasted top-level item is its own job. If a move is cancelled, items that finished earlier are fully moved; for the item in progress, nothing is deleted from the source, and its already-copied files remain at the destination. When destination files already exist, the user chooses Replace, Keep both, Replace older files (`IfNewer`) or Skip; skipped files stay in the source after a move. Hash verification is off in the Explorer paste flow to avoid a second full read of every copied file. The progress window reports speed and remaining work, supports pause/resume and cancel, and respects reduced-motion preferences.

The clipboard flow supports filesystem paths in `CF_HDROP`. Virtual clipboard items, such as some cloud or mail attachments, are not supported by this path.

## Next improvements

- Offer Compare (`OverwriteMode::IfDifferent`, copy only when size or xxh3 hash differ) in the conflict prompt; it re-reads both copies of every same-size file, so it needs progress reporting first.
- The paste flow scans every source twice (once for totals, once in the engine). Measured on the 161,000-file `2026` folder: a scan plus a check of every file takes about 2.5 s, so this is low priority.
- Detect HDD vs SSD (`IOCTL_STORAGE_QUERY_PROPERTY`, seek penalty) and copy small files on one thread in folder order on a hard disk, where 16 parallel writers would seek constantly. Benchmark HDD, SATA SSD, NVMe and network destinations first.
- Add user settings for verification, concurrency, and transfer presets.
- Consider plugin hooks for pre-copy filters and post-copy actions after the job and settings APIs stabilize. A general plugin loader would be premature now.
