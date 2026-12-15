use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

use hypercopy::types::{CopyJob, JobStats, OverwriteMode, CopyStatus};
use hypercopy::engine;
use hypercopy::paste;
use hypercopy::scanner;



// Windows Clipboard and Windowing API bindings (field names follow the Win32 docs)
#[repr(C)]
#[allow(non_snake_case)]
struct WNDCLASSW {
    style: u32,
    lpfnWndProc: Option<unsafe extern "system" fn(*mut std::ffi::c_void, u32, usize, isize) -> isize>,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut std::ffi::c_void,
    hIcon: *mut std::ffi::c_void,
    hCursor: *mut std::ffi::c_void,
    hbrBackground: *mut std::ffi::c_void,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
}

#[repr(C)]
struct tagPOINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct tagMSG {
    hwnd: *mut std::ffi::c_void,
    message: u32,
    wParam: usize,
    lParam: isize,
    time: u32,
    pt: tagPOINT,
}

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(uformat: u32) -> *mut std::ffi::c_void;
    fn RegisterClipboardFormatW(lpszformat: *const u16) -> u32;
    fn IsClipboardFormatAvailable(format: u32) -> i32;

    fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        x: i32,
        y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: *mut std::ffi::c_void,
        hMenu: *mut std::ffi::c_void,
        hInstance: *mut std::ffi::c_void,
        lpParam: *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void;

    fn AddClipboardFormatListener(hwnd: *mut std::ffi::c_void) -> i32;
    fn RemoveClipboardFormatListener(hwnd: *mut std::ffi::c_void) -> i32;

    fn GetMessageW(
        lpMsg: *mut tagMSG,
        hWnd: *mut std::ffi::c_void,
        wMsgFilterMin: u32,
        wMsgFilterMax: u32,
    ) -> i32;

    fn TranslateMessage(lpMsg: *const tagMSG) -> i32;
    fn DispatchMessageW(lpMsg: *const tagMSG) -> isize;
    
    fn DefWindowProcW(
        hWnd: *mut std::ffi::c_void,
        Msg: u32,
        wParam: usize,
        lParam: isize,
    ) -> isize;

    fn RegisterClassW(lpWndClass: *const WNDCLASSW) -> u16;
    fn DestroyWindow(hWnd: *mut std::ffi::c_void) -> i32;
}

fn run_reg_command(args: &[&str]) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let _ = std::process::Command::new("reg")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

fn register_menu(exe_path: &str) {
    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\shell\\HyperCopy",
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        "Paste with HyperCopy",
        "/f",
    ]);
    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\shell\\HyperCopy",
        "/v",
        "Icon",
        "/t",
        "REG_SZ",
        "/d",
        exe_path,
        "/f",
    ]);
    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\shell\\HyperCopy\\command",
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        &format!("\"{}\" --paste \"%1\"", exe_path),
        "/f",
    ]);

    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\Background\\shell\\HyperCopy",
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        "Paste with HyperCopy",
        "/f",
    ]);
    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\Background\\shell\\HyperCopy",
        "/v",
        "Icon",
        "/t",
        "REG_SZ",
        "/d",
        exe_path,
        "/f",
    ]);
    run_reg_command(&[
        "add",
        "HKCU\\Software\\Classes\\Directory\\Background\\shell\\HyperCopy\\command",
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        &format!("\"{}\" --paste \"%V\"", exe_path),
        "/f",
    ]);
}

fn unregister_menu() {
    run_reg_command(&["delete", "HKCU\\Software\\Classes\\Directory\\shell\\HyperCopy", "/f"]);
    run_reg_command(&["delete", "HKCU\\Software\\Classes\\Directory\\Background\\shell\\HyperCopy", "/f"]);
}

static WAS_REGISTERED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn wnd_proc(
    hwnd: *mut std::ffi::c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    log_debug(&format!("wnd_proc msg: 0x{:X}", msg));
    const WM_CLIPBOARDUPDATE: u32 = 0x031D;
    if msg == WM_CLIPBOARDUPDATE {
        let has_files = IsClipboardFormatAvailable(15) != 0;
        let was_registered = WAS_REGISTERED.load(Ordering::SeqCst);
        log_debug(&format!("wnd_proc WM_CLIPBOARDUPDATE: has_files={}, was_registered={}", has_files, was_registered));
        if has_files != was_registered {
            WAS_REGISTERED.store(has_files, Ordering::SeqCst);
            if let Ok(exe_path) = std::env::current_exe() {
                let exe_str = exe_path.to_string_lossy().to_string();
                if has_files {
                    log_debug("Registering menu dynamically...");
                    register_menu(&exe_str);
                } else {
                    log_debug("Unregistering menu dynamically...");
                    unregister_menu();
                }
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run_daemon() {
    log_debug("Daemon run_daemon started.");
    // One watcher per user session: the installer, register.bat and sign-in can each start
    // one. The mutex lives as long as this process.
    let name: Vec<u16> = "Local\\HyperCopyClipboardWatcher\0".encode_utf16().collect();
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let mutex = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        log_debug("Another clipboard watcher is running; exiting.");
        return;
    }
    let has_files = unsafe { IsClipboardFormatAvailable(15) != 0 };
    log_debug(&format!("Initial Has Files check: {}", has_files));
    WAS_REGISTERED.store(has_files, Ordering::SeqCst);
    if let Ok(exe_path) = std::env::current_exe() {
        let exe_str = exe_path.to_string_lossy().to_string();
        log_debug(&format!("Current exe: {}", exe_str));
        if has_files {
            register_menu(&exe_str);
        } else {
            unregister_menu();
        }
    }

    unsafe {
        let h_instance = GetModuleHandleW(std::ptr::null());
        log_debug(&format!("h_instance: {:?}", h_instance));
        let pid = std::process::id();
        let class_name_str = format!("HyperCopyDaemonClass_{}\0", pid);
        let class_name: Vec<u16> = class_name_str.encode_utf16().collect();
        let wnd_class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: h_instance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null_mut(),
            lpszClassName: class_name.as_ptr(),
        };

        let reg_res = RegisterClassW(&wnd_class);
        log_debug(&format!("RegisterClassW returned: {}, GetLastError: {}", reg_res, GetLastError()));

        // HWND_MESSAGE is -3.
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            std::ptr::null(),
            0,
            0, 0, 0, 0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            h_instance,
            std::ptr::null_mut(),
        );

        log_debug(&format!("CreateWindowExW hwnd: {:?}, GetLastError: {}", hwnd, GetLastError()));

        if !hwnd.is_null() {
            let listener_res = AddClipboardFormatListener(hwnd);
            log_debug(&format!("AddClipboardFormatListener returned: {}, GetLastError: {}", listener_res, GetLastError()));

            let mut msg: tagMSG = std::mem::zeroed();
            log_debug("Starting message loop...");
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            log_debug("Message loop ended.");

            RemoveClipboardFormatListener(hwnd);
            DestroyWindow(hwnd);
        } else {
            log_debug("CreateWindowExW failed.");
        }
    }
    log_debug("Daemon run_daemon finished.");
}

#[link(name = "shell32")]
extern "system" {
    fn DragQueryFileW(
        hdrop: *mut std::ffi::c_void,
        ifile: u32,
        lpszfile: *mut u16,
        cch: u32,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
    fn GlobalSize(hmem: *mut std::ffi::c_void) -> usize;
    fn GetLastError() -> u32;
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut std::ffi::c_void;
    fn CreateMutexW(
        lpMutexAttributes: *mut std::ffi::c_void,
        bInitialOwner: i32,
        lpName: *const u16,
    ) -> *mut std::ffi::c_void;
}

/// Files and folders copied or cut in Explorer.
#[derive(Clone, Serialize)]
struct ClipboardFiles {
    sources: Vec<String>,
    /// Cut rather than copied.
    is_move: bool,
}

fn get_files_from_clipboard() -> Option<ClipboardFiles> {
    unsafe {
        let mut clipboard_opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                clipboard_opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !clipboard_opened {
            log_debug("Failed to open clipboard after 5 retries");
            return None;
        }

        const CF_HDROP: u32 = 15;
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            CloseClipboard();
            return None;
        }

        let hdrop = GetClipboardData(CF_HDROP);
        if hdrop.is_null() {
            CloseClipboard();
            return None;
        }

        // CF_HDROP already returns an HDROP handle. DragQueryFileW consumes
        // that handle directly; GlobalLock is only needed for HGLOBAL formats.
        let file_count = DragQueryFileW(hdrop, 0xFFFFFFFF, std::ptr::null_mut(), 0);
        let mut paths = Vec::new();

        for i in 0..file_count {
            let path_len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
            if path_len > 0 {
                let mut buffer = vec![0u16; (path_len + 1) as usize];
                DragQueryFileW(hdrop, i, buffer.as_mut_ptr(), buffer.len() as u32);
                if let Some(null_pos) = buffer.iter().position(|&x| x == 0) {
                    buffer.truncate(null_pos);
                }
                let path_str = String::from_utf16_lossy(&buffer);
                paths.push(PathBuf::from(path_str));
            }
        }

        let format_name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
        let drop_effect_format = RegisterClipboardFormatW(format_name.as_ptr());
        
        let mut operation = "copy".to_string();
        if drop_effect_format != 0 && IsClipboardFormatAvailable(drop_effect_format) != 0 {
            let hdata = GetClipboardData(drop_effect_format);
            if !hdata.is_null() {
                let locked_data = GlobalLock(hdata);
                if !locked_data.is_null() {
                    let size = GlobalSize(hdata);
                    if size >= 4 {
                        let effect = *(locked_data as *const u32);
                        const DROPEFFECT_MOVE: u32 = 2;
                        if (effect & DROPEFFECT_MOVE) != 0 {
                            operation = "move".to_string();
                        }
                    }
                    GlobalUnlock(hdata);
                }
            }
        }

        CloseClipboard();

        if paths.is_empty() {
            None
        } else {
            Some(ClipboardFiles {
                sources: paths.iter().map(|path| path.to_string_lossy().into_owned()).collect(),
                is_move: operation == "move",
            })
        }
    }
}

struct AppState {
    active_job: Mutex<Option<ActiveJobState>>,
    launch: Launch,
}

struct ActiveJobState {
    cancel: Arc<AtomicBool>,
    stats: Arc<JobStats>,
}

/// How HyperCopy was opened.
#[derive(Clone, Serialize)]
struct Launch {
    /// The folder "Paste with HyperCopy" was chosen on; `None` when opened from the Start menu.
    paste_destination: Option<String>,
    /// What was on the clipboard at startup.
    clipboard: Option<ClipboardFiles>,
}

#[derive(Clone, Serialize)]
struct ProgressPayload {
    percent: f64,
    bytes_done: u64,
    total_bytes: u64,
    speed_bps: u64,
    current_file: String,
    files_done: u64,
    total_files: u64,
    paused: bool,
}

/// What a paste would run into, for the conflict prompt.
#[derive(Serialize)]
struct PastePreview {
    /// Items with something to do: none when every item is moved into the folder it is in.
    items: usize,
    /// Destination files that already exist.
    conflicts: usize,
    /// The first few of them, relative to the paste folder.
    examples: Vec<String>,
}

#[derive(Clone, Serialize)]
struct Failure {
    path: String,
    error: String,
}

/// How a transfer ended.
#[derive(Clone, Serialize)]
struct TransferSummary {
    skipped: usize,
    failures: Vec<Failure>,
    cancelled: bool,
}

/// After a move the clipboard still lists the files at their old places, so pasting again
/// would fail. Explorer empties the clipboard after a cut and paste, which also takes
/// "Paste with HyperCopy" off the menu; do the same, but only while the clipboard still
/// holds exactly what was moved.
fn clear_moved_from_clipboard(moved: &[String]) {
    let still_listed = get_files_from_clipboard().is_some_and(|clipboard| clipboard.sources == moved);
    if still_listed && unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
        unsafe {
            EmptyClipboard();
            CloseClipboard();
        }
    }
}

fn to_paths(sources: &[String]) -> Vec<PathBuf> {
    sources.iter().map(PathBuf::from).collect()
}

/// The folder from `--paste "%V"`. For a drive root Explorer gives "D:\", and the backslash
/// before the closing quote escapes it, so the argument arrives as `D:"`, plus anything after
/// it on the command line, such as a trailing space. A Windows folder name cannot end in a
/// quote or a space, so both are trimmed.
fn paste_folder_arg(arg: &str) -> String {
    let folder = arg.trim_end_matches(|c: char| c == '"' || c.is_whitespace());
    if folder.ends_with(':') {
        format!("{folder}\\")
    } else {
        folder.to_string()
    }
}

/// Sends progress to the window ten times a second until the transfer ends.
fn spawn_progress_emitter(
    app: AppHandle,
    stats: Arc<JobStats>,
    cancel: Arc<AtomicBool>,
    is_done: Arc<AtomicBool>,
) {
    std::thread::spawn(move || loop {
        let current_file = stats
            .dynamic_info
            .lock()
            .unwrap()
            .current_file
            .clone()
            .unwrap_or_default();
        let payload = ProgressPayload {
            percent: stats.percent_complete(),
            bytes_done: stats.bytes_done.load(Ordering::Relaxed),
            total_bytes: stats.total_bytes.load(Ordering::Relaxed),
            speed_bps: stats.speed_bps.load(Ordering::Relaxed),
            current_file,
            files_done: stats.files_done.load(Ordering::Relaxed),
            total_files: stats.total_files.load(Ordering::Relaxed),
            paused: stats.paused.load(Ordering::Relaxed),
        };
        let _ = app.emit("copy-progress", payload);

        if is_done.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    });
}

/// Runs the paste jobs one after another and sums up how they went.
fn run_jobs(jobs: &[CopyJob], stats: &Arc<JobStats>, cancel: &Arc<AtomicBool>) -> TransferSummary {
    // Totals for every item up front, so progress covers the whole paste.
    let (mut total_files, mut total_bytes) = (0u64, 0u64);
    for job in jobs {
        if let Ok(entries) = scanner::scan(&job.source, job.options.recursive) {
            total_files += entries.iter().filter(|e| !e.is_directory).count() as u64;
            total_bytes += entries.iter().map(|e| e.size).sum::<u64>();
        }
    }
    stats.total_files.store(total_files, Ordering::Relaxed);
    stats.total_bytes.store(total_bytes, Ordering::Relaxed);

    let mut summary = TransferSummary { skipped: 0, failures: Vec::new(), cancelled: false };
    for job in jobs {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // Paths as the user sees them in the paste folder: "Photos\a.jpg", "report.txt".
        let item = PathBuf::from(job.destination.file_name().unwrap_or_default());
        let source_is_dir = job.source.is_dir();
        let shown = |relative: &Path| {
            if source_is_dir { item.join(relative) } else { relative.to_path_buf() }
        };
        match engine::execute_job(job, stats.clone(), cancel.clone()) {
            Ok(results) => {
                for result in results {
                    match result.status {
                        CopyStatus::Skipped => summary.skipped += 1,
                        CopyStatus::Failed(error) => summary.failures.push(Failure {
                            path: shown(&result.entry.relative_path).display().to_string(),
                            error,
                        }),
                        _ => {}
                    }
                }
            }
            Err(error) if !cancel.load(Ordering::Relaxed) => summary.failures.push(Failure {
                path: job.source.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                error: error.to_string(),
            }),
            Err(_) => {}
        }
    }
    summary.cancelled = cancel.load(Ordering::Relaxed);
    log_debug(&format!(
        "Transfer ended: {} skipped, {} failed, cancelled: {}",
        summary.skipped,
        summary.failures.len(),
        summary.cancelled
    ));
    summary
}

fn log_debug(msg: &str) {
    if !cfg!(debug_assertions) {
        return;
    }

    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("hypercopy_debug.log"))
    {
        use std::io::Write;
        let _ = writeln!(file, "{}", msg);
    }
}

#[tauri::command]
fn get_launch(state: tauri::State<'_, AppState>) -> Launch {
    state.launch.clone()
}

#[tauri::command]
fn read_clipboard() -> Option<ClipboardFiles> {
    get_files_from_clipboard()
}

/// Checks a paste before it starts. Merging into an existing folder scans it, so this runs
/// off the main thread to keep the window responsive.
#[tauri::command]
async fn check_paste(
    sources: Vec<String>,
    destination: String,
    is_move: bool,
) -> Result<PastePreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = paste::paste_jobs(&to_paths(&sources), Path::new(&destination), is_move, OverwriteMode::IfNewer)
            .map_err(|error| error.to_string())?;
        let conflicts = paste::find_conflicts(&jobs).map_err(|error| error.to_string())?;
        Ok(PastePreview {
            items: jobs.len(),
            conflicts: conflicts.len(),
            examples: conflicts.iter().take(3).map(|path| path.display().to_string()).collect(),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Starts a paste. `overwrite` is the answer to the conflict prompt.
#[tauri::command]
fn start_paste(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    sources: Vec<String>,
    destination: String,
    is_move: bool,
    overwrite: String,
) -> Result<(), String> {
    let overwrite = match overwrite.as_str() {
        "replace" => OverwriteMode::Always,
        "skip" => OverwriteMode::Never,
        "keep-both" => OverwriteMode::KeepBoth,
        "newer" => OverwriteMode::IfNewer,
        other => return Err(format!("Unknown conflict choice: {other}")),
    };
    let jobs = paste::paste_jobs(&to_paths(&sources), Path::new(&destination), is_move, overwrite)
        .map_err(|error| error.to_string())?;

    let cancel = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(JobStats::default());
    let is_done = Arc::new(AtomicBool::new(false));
    *state.active_job.lock().unwrap() = Some(ActiveJobState {
        cancel: cancel.clone(),
        stats: stats.clone(),
    });
    spawn_progress_emitter(app.clone(), stats.clone(), cancel.clone(), is_done.clone());

    std::thread::spawn(move || {
        let summary = run_jobs(&jobs, &stats, &cancel);
        // Skipped or failed items are still where the clipboard says.
        if is_move && !summary.cancelled && summary.skipped == 0 && summary.failures.is_empty() {
            clear_moved_from_clipboard(&sources);
        }
        if let Some(state) = app.try_state::<AppState>() {
            *state.active_job.lock().unwrap() = None;
        }
        is_done.store(true, Ordering::SeqCst);
        let _ = app.emit("copy-done", summary);
    });
    Ok(())
}

#[tauri::command]
fn cancel_copy(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let active = state.active_job.lock().unwrap();
    if let Some(ref job) = *active {
        job.cancel.store(true, Ordering::SeqCst);
    }
    Ok(())
}

#[tauri::command]
fn toggle_copy_pause(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let active = state.active_job.lock().map_err(|e| e.to_string())?;
    let job = active
        .as_ref()
        .ok_or_else(|| "There is no active copy job".to_string())?;
    let paused = !job.stats.paused.load(Ordering::Relaxed);
    job.stats.paused.store(paused, Ordering::Relaxed);
    Ok(paused)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args: Vec<String> = std::env::args().collect();

    if args.len() >= 2 && args[1] == "--daemon" {
        run_daemon();
        return;
    }

    // Keep startup diagnostics out of normal release builds.
    if cfg!(debug_assertions) {
        if let Ok(mut file) = std::fs::File::create(std::env::temp_dir().join("hypercopy_debug.log")) {
            use std::io::Write;
            let _ = writeln!(file, "HyperCopy started. Args: {:?}", args);
        }
    }

    // Read the clipboard now: it may change while the window opens.
    let mut launch = Launch { paste_destination: None, clipboard: None };
    if args.len() >= 3 && args[1] == "--paste" {
        launch.paste_destination = Some(paste_folder_arg(&args[2]));
        launch.clipboard = get_files_from_clipboard();
    }

    tauri::Builder::default()
        .manage(AppState {
            active_job: Mutex::new(None),
            launch,
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .on_window_event(|window, event| {
            // Closing the window mid-copy would end the process and leave a half-written file
            // that later looks complete. Cancel instead: the engine deletes the partial file,
            // and the page closes the window once the copy has stopped.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if let Some(job) = window.state::<AppState>().active_job.lock().unwrap().as_ref() {
                    job.cancel.store(true, Ordering::SeqCst);
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_launch,
            read_clipboard,
            check_paste,
            start_paste,
            cancel_copy,
            toggle_copy_pause
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::paste_folder_arg;

    #[test]
    fn paste_folder_arg_repairs_a_drive_root() {
        assert_eq!(paste_folder_arg("D:\""), "D:\\");
        assert_eq!(paste_folder_arg("D:\" "), "D:\\");
        assert_eq!(paste_folder_arg("D:\\"), "D:\\");
        assert_eq!(paste_folder_arg("C:\\Users\\me\\Backup"), "C:\\Users\\me\\Backup");
    }
}
