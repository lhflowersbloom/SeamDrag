use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetWindowDpiAwarenessContext,
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;

pub const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
pub const DWMWA_BORDER_COLOR: u32 = 34;
pub const DWMWCP_DONOTROUND: i32 = 1;
pub const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
pub const WM_APP_INVOKE: u32 = 0x0400 + 101;
pub const WM_DPICHANGED: u32 = 0x02E0;
pub const WM_GETMINMAXINFO: u32 = 0x0024;
pub const WM_NCHITTEST: u32 = 0x0084;

#[link(name = "user32")]
extern "system" {
    pub fn IsWindowArranged(hwnd: HWND) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwareness {
    Invalid,
    Unaware,
    System,
    PerMonitor,
}

impl DpiAwareness {
    pub fn as_str(self) -> &'static str {
        match self {
            DpiAwareness::Invalid => "Invalid",
            DpiAwareness::Unaware => "Unaware",
            DpiAwareness::System => "System",
            DpiAwareness::PerMonitor => "PerMonitor",
        }
    }
}

pub fn get_window_dpi_awareness(hwnd: HWND) -> DpiAwareness {
    unsafe {
        let ctx = GetWindowDpiAwarenessContext(hwnd);
        if ctx.is_null() {
            return DpiAwareness::Invalid;
        }
        match GetAwarenessFromDpiAwarenessContext(ctx) {
            DPI_AWARENESS_UNAWARE => DpiAwareness::Unaware,
            DPI_AWARENESS_SYSTEM_AWARE => DpiAwareness::System,
            DPI_AWARENESS_PER_MONITOR_AWARE => DpiAwareness::PerMonitor,
            _ => DpiAwareness::Invalid,
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

#[inline]
pub fn rect_w(r: &RECT) -> i32 {
    r.right - r.left
}

#[inline]
pub fn rect_h(r: &RECT) -> i32 {
    r.bottom - r.top
}

pub fn fmt_rect(r: &RECT) -> String {
    format!(
        "({},{})-({},{}) [{}x{}]",
        r.left,
        r.top,
        r.right,
        r.bottom,
        rect_w(r),
        rect_h(r)
    )
}

pub fn get_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

pub fn describe_window(hwnd: HWND) -> String {
    format!("{} (0x{:X})", get_class_name(hwnd), hwnd as usize)
}

pub fn is_window_arranged(hwnd: HWND) -> bool {
    unsafe { IsWindowArranged(hwnd) != 0 }
}

pub fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("SeamDrag.exe"))
}

pub fn is_admin() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}
