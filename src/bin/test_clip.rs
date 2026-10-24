#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(uformat: u32) -> *mut std::ffi::c_void;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn DragQueryFileW(
        hdrop: *mut std::ffi::c_void,
        ifile: u32,
        lpszfile: *mut u16,
        cch: u32,
    ) -> u32;
}

fn main() {
    unsafe {
        let open_res = OpenClipboard(std::ptr::null_mut());
        println!("OpenClipboard: {}", open_res);
        if open_res == 0 {
            return;
        }

        const CF_HDROP: u32 = 15;
        let avail = IsClipboardFormatAvailable(CF_HDROP);
        println!("IsClipboardFormatAvailable: {}", avail);

        let hdrop = GetClipboardData(CF_HDROP);
        println!("GetClipboardData: {:?}", hdrop);

        if !hdrop.is_null() {
            let count = DragQueryFileW(hdrop, 0xFFFFFFFF, std::ptr::null_mut(), 0);
            println!("File count: {}", count);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
                let mut buf = vec![0u16; (len + 1) as usize];
                DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
                let end = buf.iter().position(|unit| *unit == 0).unwrap_or(buf.len());
                let path = String::from_utf16_lossy(&buf[..end]);
                println!("  File {}: {}", i, path);
            }
        }

        CloseClipboard();
    }
}
