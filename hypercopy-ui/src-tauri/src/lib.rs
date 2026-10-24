use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

use hypercopy::types::{CopyJob, CopyOptions, JobStats, OverwriteMode, CopyStatus};
use hypercopy::engine;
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
}

fn get_files_from_clipboard() -> Option<(Vec<PathBuf>, String)> {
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
            Some((paths, operation))
        }
    }
}

struct AppState {
    active_job: Mutex<Option<ActiveJobState>>,
    initial_source: Mutex<Option<String>>,
    initial_dest: Mutex<Option<String>>,
    initial_move: Mutex<bool>,
    auto_start: Mutex<bool>,
    clipboard_sources: Mutex<Option<Vec<String>>>,
}

#[allow(dead_code)]
struct ActiveJobState {
    cancel: Arc<AtomicBool>,
    stats: Arc<JobStats>,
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

#[derive(Deserialize)]
struct GuiCopyOptions {
    verify: bool,
    move_files: bool,
    overwrite: bool,
}

#[tauri::command]
fn start_copy(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    source: String,
    destination: String,
    options: GuiCopyOptions,
) -> Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let is_done = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(JobStats::default());
    
    {
        let mut active = state.active_job.lock().unwrap();
        *active = Some(ActiveJobState {
            cancel: cancel.clone(),
            stats: stats.clone(),
        });
    }
    
    let src_path = PathBuf::from(source);
    let mut dest_path = PathBuf::from(destination);
    
    if src_path.is_dir() {
        if let Some(name) = src_path.file_name() {
            dest_path.push(name);
        }
    }

    let job = CopyJob {
        source: src_path,
        destination: dest_path,
        options: CopyOptions {
            recursive: true,
            verify: options.verify,
            move_files: options.move_files,
            no_tui: true,
            overwrite: if options.overwrite { OverwriteMode::Always } else { OverwriteMode::IfNewer },
            ..Default::default()
        },
    };

    let app_clone = app.clone();
    let stats_clone = stats.clone();
    let cancel_clone = cancel.clone();
    let is_done_clone = is_done.clone();

    std::thread::spawn(move || {
        let result = engine::execute_job(&job, stats_clone, cancel_clone);
        
        if let Some(state) = app_clone.try_state::<AppState>() {
            let mut active = state.active_job.lock().unwrap();
            *active = None;
        }

        match result {
            Ok(results) => {
                let failed = results.iter().filter(|r| matches!(r.status, CopyStatus::Failed(_))).count();
                let skipped = results.iter().filter(|r| matches!(r.status, CopyStatus::Skipped)).count();
                if failed > 0 {
                    log_debug(&format!("start_copy: completed with {} errors", failed));
                    for r in &results {
                        if let CopyStatus::Failed(ref err) = r.status {
                            log_debug(&format!("  FAILED file: {:?} -> {}", r.entry.relative_path, err));
                        }
                    }
                    let _ = app_clone.emit("copy-error", format!("Completed with {} errors", failed));
                } else {
                    let _ = app_clone.emit("copy-finished", skipped);
                }
            }
            Err(e) => {
                log_debug(&format!("start_copy failed with error: {}", e));
                let _ = app_clone.emit("copy-error", e.to_string());
            }
        }
        is_done_clone.store(true, Ordering::SeqCst);
    });

    let stats_clone_emit = stats.clone();
    let cancel_clone_emit = cancel.clone();
    let is_done_emit = is_done.clone();
    let app_clone_emit = app.clone();
    std::thread::spawn(move || {
        loop {
            let bytes_done = stats_clone_emit.bytes_done.load(Ordering::Relaxed);
            let speed = stats_clone_emit.speed_bps.load(Ordering::Relaxed);
            
            let current_file = {
                let dynamic = stats_clone_emit.dynamic_info.lock().unwrap();
                dynamic.current_file.clone().unwrap_or_default()
            };
            
            let payload = ProgressPayload {
                percent: stats_clone_emit.percent_complete(),
                bytes_done,
                total_bytes: stats_clone_emit.total_bytes.load(Ordering::Relaxed),
                speed_bps: speed,
                current_file,
                files_done: stats_clone_emit.files_done.load(Ordering::Relaxed),
                total_files: stats_clone_emit.total_files.load(Ordering::Relaxed),
                paused: stats_clone_emit.paused.load(Ordering::Relaxed),
            };
            
            let _ = app_clone_emit.emit("copy-progress", payload);
            
            if is_done_emit.load(Ordering::Relaxed) || cancel_clone_emit.load(Ordering::Relaxed) {
                break;
            }
            
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });

    Ok(())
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
fn start_clipboard_copy(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    sources: Vec<String>,
    destination: String,
    is_move: bool,
) -> Result<(), String> {
    log_debug(&format!("start_clipboard_copy called. Sources: {:?}, Dest: {}, is_move: {}", sources, destination, is_move));
    let cancel = Arc::new(AtomicBool::new(false));
    let is_done = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(JobStats::default());
    
    {
        let mut active = state.active_job.lock().unwrap();
        *active = Some(ActiveJobState {
            cancel: cancel.clone(),
            stats: stats.clone(),
        });
    }
    
    let dest_dir = PathBuf::from(destination);
    let mut jobs = Vec::new();

    for src_str in sources {
        let src_path = PathBuf::from(src_str);
        let mut dest_path = dest_dir.clone();
        if let Some(name) = src_path.file_name() {
            dest_path.push(name);
        }
        jobs.push(CopyJob {
            source: src_path,
            destination: dest_path,
            options: CopyOptions {
                recursive: true,
                verify: false,
                move_files: is_move,
                no_tui: true,
                overwrite: OverwriteMode::IfNewer,
                ..Default::default()
            },
        });
    }

    let app_clone = app.clone();
    let stats_clone = stats.clone();
    let cancel_clone = cancel.clone();
    let is_done_clone = is_done.clone();

    std::thread::spawn(move || {
        log_debug("Background thread started in start_clipboard_copy");
        // Pre-scan all sources to get accurate totals
        let mut total_files = 0;
        let mut total_bytes = 0;
        for job in &jobs {
            log_debug(&format!("Scanning: {:?}", job.source));
            match scanner::scan(&job.source, job.options.recursive) {
                Ok(entries) => {
                    let files_count = entries.iter().filter(|e| !e.is_directory).count() as u64;
                    let bytes_sum: u64 = entries.iter().map(|e| e.size).sum();
                    log_debug(&format!("Scan result: {} files, {} bytes", files_count, bytes_sum));
                    total_files += files_count;
                    total_bytes += bytes_sum;
                }
                Err(e) => {
                    log_debug(&format!("Scan failed for {:?}: {}", job.source, e));
                }
            }
        }
        stats_clone.total_files.store(total_files, Ordering::Relaxed);
        stats_clone.total_bytes.store(total_bytes, Ordering::Relaxed);

        let mut has_errors = false;
        let mut failed_count = 0;
        let mut skipped_count = 0;

        for job in &jobs {
            if cancel_clone.load(Ordering::Relaxed) {
                log_debug("Copy cancelled before job run");
                break;
            }
            log_debug(&format!("Starting copy: {:?} to {:?}", job.source, job.destination));
            let result = engine::execute_job(job, stats_clone.clone(), cancel_clone.clone());
            match result {
                Ok(results) => {
                    let failed = results.iter().filter(|r| matches!(r.status, CopyStatus::Failed(_))).count();
                    skipped_count += results.iter().filter(|r| matches!(r.status, CopyStatus::Skipped)).count();
                    log_debug(&format!("Copy complete for {:?}. Failed files: {}", job.source, failed));
                    for r in &results {
                        if let CopyStatus::Failed(ref err) = r.status {
                            log_debug(&format!("  FAILED file: {:?} -> {}", r.entry.relative_path, err));
                        }
                    }
                    failed_count += failed;
                }
                Err(e) => {
                    log_debug(&format!("Copy failed for {:?}: {}", job.source, e));
                    has_errors = true;
                }
            }
        }
        
        if let Some(state) = app_clone.try_state::<AppState>() {
            let mut active = state.active_job.lock().unwrap();
            *active = None;
        }

        if cancel_clone.load(Ordering::Relaxed) {
            log_debug("Final state: Cancelled");
            let _ = app_clone.emit("copy-error", "Operation cancelled by user".to_string());
        } else if has_errors || failed_count > 0 {
            log_debug(&format!("Final state: Finished with errors. has_errors: {}, failed_count: {}", has_errors, failed_count));
            let _ = app_clone.emit("copy-error", format!("Completed with errors"));
        } else {
            log_debug("Final state: Success");
            let _ = app_clone.emit("copy-finished", skipped_count);
        }
        is_done_clone.store(true, Ordering::SeqCst);
    });

    let stats_clone_emit = stats.clone();
    let cancel_clone_emit = cancel.clone();
    let is_done_emit = is_done.clone();
    let app_clone_emit = app.clone();
    std::thread::spawn(move || {
        loop {
            let bytes_done = stats_clone_emit.bytes_done.load(Ordering::Relaxed);
            let speed = stats_clone_emit.speed_bps.load(Ordering::Relaxed);
            
            let current_file = {
                let dynamic = stats_clone_emit.dynamic_info.lock().unwrap();
                dynamic.current_file.clone().unwrap_or_default()
            };
            
            let payload = ProgressPayload {
                percent: stats_clone_emit.percent_complete(),
                bytes_done,
                total_bytes: stats_clone_emit.total_bytes.load(Ordering::Relaxed),
                speed_bps: speed,
                current_file,
                files_done: stats_clone_emit.files_done.load(Ordering::Relaxed),
                total_files: stats_clone_emit.total_files.load(Ordering::Relaxed),
                paused: stats_clone_emit.paused.load(Ordering::Relaxed),
            };
            
            let _ = app_clone_emit.emit("copy-progress", payload);
            
            if is_done_emit.load(Ordering::Relaxed) || cancel_clone_emit.load(Ordering::Relaxed) {
                break;
            }
            
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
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

#[tauri::command]
fn get_initial_source(state: tauri::State<'_, AppState>) -> Option<String> {
    let initial = state.initial_source.lock().unwrap();
    initial.clone()
}

#[tauri::command]
fn get_initial_move(state: tauri::State<'_, AppState>) -> bool {
    *state.initial_move.lock().unwrap()
}

#[tauri::command]
fn get_initial_dest(state: tauri::State<'_, AppState>) -> Option<String> {
    let dest = state.initial_dest.lock().unwrap();
    dest.clone()
}

#[tauri::command]
fn get_auto_start(state: tauri::State<'_, AppState>) -> bool {
    *state.auto_start.lock().unwrap()
}

#[tauri::command]
fn get_clipboard_sources(state: tauri::State<'_, AppState>) -> Option<Vec<String>> {
    state.clipboard_sources.lock().unwrap().clone()
}

#[tauri::command]
fn get_clipboard_files_check() -> Option<(Vec<String>, String)> {
    get_files_from_clipboard().map(|(paths, op)| {
        let path_strs = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
        (path_strs, op)
    })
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

    let mut initial_src = None;
    let mut initial_dest = None;
    let mut initial_move = false;
    let mut auto_start = false;
    let mut clipboard_sources = None;

    if args.len() >= 3 && args[1] == "--paste" {
        let dest = args[2].clone();
        initial_dest = Some(dest);
        if let Some((paths, op)) = get_files_from_clipboard() {
            let path_strs: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
            initial_src = path_strs.first().cloned();
            initial_move = op == "move";
            auto_start = true;
            clipboard_sources = Some(path_strs);
        }
    }

    tauri::Builder::default()
        .manage(AppState {
            active_job: Mutex::new(None),
            initial_source: Mutex::new(initial_src),
            initial_dest: Mutex::new(initial_dest),
            initial_move: Mutex::new(initial_move),
            auto_start: Mutex::new(auto_start),
            clipboard_sources: Mutex::new(clipboard_sources),
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            start_copy,
            start_clipboard_copy,
            cancel_copy,
            toggle_copy_pause,
            get_initial_source,
            get_initial_move,
            get_initial_dest,
            get_auto_start,
            get_clipboard_sources,
            get_clipboard_files_check
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
