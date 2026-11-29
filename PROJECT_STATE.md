# HyperCopy — Project State

**Updated:** 2026-11-29

HyperCopy is a Windows file copier with a Rust transfer engine and a Tauri progress window. Explorer integration uses the normal clipboard, so the user can choose **Paste with HyperCopy** or keep using Explorer's regular **Paste**.

## Current work

The 2026-10-18 fixes (clipboard handle, overwrite and move options, pause/resume, animated window) now build and are covered by tests. Built with Rust 1.99 on the `x86_64-pc-windows-gnu` toolchain; `cargo test -p hypercopy` runs 9 tests, all passing.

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

- **Installer:** run `HyperCopy_0.1.1_x64-setup.exe` (from the GitHub release, or `target/release/bundle/nsis/` after `npm run tauri build`). The *Build installer* workflow builds it and the portable zip on Windows with Rust 1.99 (windows-gnu); newer Cargo breaks tauri-build 2.6.3's WebView2Loader.dll copy. Its NSIS hook starts the per-user clipboard watcher. The older `installers/hypercopy-ui_*` builds predate the 2026-10-25 fixes.
- **Portable:** keep `HyperCopy.exe` and `WebView2Loader.dll` with `register.bat`, run `register.bat`, and run `unregister.bat` to remove integration. The release's portable zip has this layout.
- In Explorer, use normal **Copy** or **Cut**. At the destination, right-click the folder or its background and choose **Paste with HyperCopy**. The regular Explorer **Paste** command remains available separately.
- On Windows 11, the legacy context menu entry may be under **Show more options**.

Explorer Cut is treated as a move: HyperCopy deletes each source file after its copy succeeds. Each pasted top-level item is its own job. If a move is cancelled, items that finished earlier are fully moved; for the item in progress, nothing is deleted from the source, and its already-copied files remain at the destination. Existing destination files follow `IfNewer`: a newer source replaces the destination; an older or same-time source is skipped. Hash verification is off in the Explorer paste flow to avoid a second full read of every copied file. The progress window reports speed and remaining work, supports pause/resume and cancel, and respects reduced-motion preferences.

The clipboard flow supports filesystem paths in `CF_HDROP`. Virtual clipboard items, such as some cloud or mail attachments, are not supported by this path.

## Next improvements

- Add a conflict prompt with Replace, Skip, and Compare choices to the desktop app. The engine side of Compare exists: `OverwriteMode::IfDifferent` (`--overwrite if-different` in the CLI) copies only when size or xxh3 hash differ (added 2026-11-29, covered by `if_different_compares_content_not_dates`).
- Benchmark HDD, SATA SSD, NVMe, and network destinations before changing I/O thresholds.
- Add user settings for verification, concurrency, and transfer presets.
- Consider plugin hooks for pre-copy filters and post-copy actions after the job and settings APIs stabilize. A general plugin loader would be premature now.
