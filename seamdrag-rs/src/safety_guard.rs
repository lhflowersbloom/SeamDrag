use crate::log::log_line;
use crate::win::{rect_h, rect_w};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetLayeredWindowAttributes, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, LWA_ALPHA,
    SWP_NOACTIVATE, SWP_NOZORDER, WS_EX_LAYERED,
};

#[derive(Clone)]
struct WindowSnapshot {
    hwnd: isize,
    pid: u32,
    initial_raw: RECT,
    orig_ex_style: isize,
    had_layered_flag: bool,
    had_layered_attrs: bool,
    orig_color_key: u32,
    orig_alpha: u8,
    orig_layered_flags: u32,
    modified_layered: bool,
}

struct GuardState {
    snapshots: HashMap<isize, WindowSnapshot>,
    cleanups: Vec<Box<dyn Fn() + Send + 'static>>,
}

static GUARD: OnceLock<Mutex<GuardState>> = OnceLock::new();

fn state() -> &'static Mutex<GuardState> {
    GUARD.get_or_init(|| {
        Mutex::new(GuardState {
            snapshots: HashMap::new(),
            cleanups: Vec::new(),
        })
    })
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    restore_all("ConsoleCtrlHandler", false);
    0
}

pub fn initialize() {
    let _ = state();
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_all("Panic", false);
        prev(info);
    }));
}

pub fn register_cleanup<F: Fn() + Send + 'static>(cleanup: F) {
    if let Ok(mut g) = state().lock() {
        g.cleanups.push(Box::new(cleanup));
    }
}

pub fn try_hide_window_for_proxy(hwnd: HWND) -> Result<(), String> {
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Err("无效窗口句柄".into());
        }
        let key = hwnd as isize;
        let (had_layered, orig_ex) = {
            let mut g = state().lock().map_err(|_| "锁异常".to_string())?;
            if let Some(existing) = g.snapshots.get(&key) {
                (existing.had_layered_flag, existing.orig_ex_style)
            } else {
                let mut raw: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut raw);
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let had_layered = (ex_style & (WS_EX_LAYERED as isize)) != 0;
                let mut cr_key: u32 = 0;
                let mut alpha: u8 = 255;
                let mut flags: u32 = 0;
                let mut had_attrs = false;
                if had_layered {
                    had_attrs = GetLayeredWindowAttributes(hwnd, &mut cr_key, &mut alpha, &mut flags) != 0;
                    if !had_attrs {
                        return Err("目标窗口使用 UpdateLayeredWindow 自绘分层位图".into());
                    }
                }
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, &mut pid);
                g.snapshots.insert(
                    key,
                    WindowSnapshot {
                        hwnd: key,
                        pid,
                        initial_raw: raw,
                        orig_ex_style: ex_style,
                        had_layered_flag: had_layered,
                        had_layered_attrs: had_attrs,
                        orig_color_key: cr_key,
                        orig_alpha: alpha,
                        orig_layered_flags: flags,
                        modified_layered: false,
                    },
                );
                (had_layered, ex_style)
            }
        };

        if !had_layered {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, orig_ex | (WS_EX_LAYERED as isize));
            let new_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (new_ex & (WS_EX_LAYERED as isize)) == 0 {
                if let Ok(mut g) = state().lock() {
                    g.snapshots.remove(&key);
                }
                return Err("无权限修改目标窗口样式 (目标可能以管理员身份运行)".into());
            }
        }

        if let Ok(mut g) = state().lock() {
            if let Some(s) = g.snapshots.get_mut(&key) {
                s.modified_layered = true;
            }
        }

        if SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA) == 0 {
            restore_window(hwnd, false);
            return Err("SetLayeredWindowAttributes 调用被拒绝 (UIPI 权限隔离)".into());
        }

        Ok(())
    }
}

pub fn restore_window(hwnd: HWND, revert_position: bool) {
    let snap = {
        let Ok(mut g) = state().lock() else {
            return;
        };
        g.snapshots.remove(&(hwnd as isize))
    };
    if let Some(s) = snap {
        restore_snapshot(&s, revert_position);
    }
}

pub fn restore_all(reason: &str, revert_position: bool) {
    let (to_restore, count) = {
        let Ok(mut g) = state().lock() else {
            return;
        };
        let snaps: Vec<_> = g.snapshots.values().cloned().collect();
        let n = snaps.len();
        g.snapshots.clear();
        for c in &g.cleanups {
            c();
        }
        (snaps, n)
    };
    for s in &to_restore {
        restore_snapshot(s, revert_position);
    }
    if count > 0 {
        log_line(format!("[SafetyGuard] 已执行安全还原 ({reason})，恢复窗口数: {count}"));
    }
}

fn restore_snapshot(snap: &WindowSnapshot, revert_position: bool) {
    unsafe {
        let hwnd = snap.hwnd as HWND;
        if IsWindow(hwnd) == 0 {
            return;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != snap.pid {
            return;
        }
        if revert_position {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                snap.initial_raw.left,
                snap.initial_raw.top,
                rect_w(&snap.initial_raw),
                rect_h(&snap.initial_raw),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        if snap.modified_layered {
            if snap.had_layered_flag {
                if snap.had_layered_attrs {
                    SetLayeredWindowAttributes(
                        hwnd,
                        snap.orig_color_key,
                        snap.orig_alpha,
                        snap.orig_layered_flags,
                    );
                }
            } else {
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cur & !(WS_EX_LAYERED as isize));
            }
        }
        RedrawWindow(
            hwnd,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}
