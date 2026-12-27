use crate::drag_coordinator::DragCoordinator;
use crate::log::log_line;
use crate::preferences::{self, Preferences};
use crate::win::{is_admin, to_wide};
use std::cell::RefCell;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    GetDC, ReleaseDC, SelectObject, SetBkMode, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, FF_SWISS,
    FW_NORMAL, GDI_ERROR, HBRUSH, HFONT, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetWindowTextW,
    ShowWindow, TrackPopupMenu, TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CW_USEDEFAULT, ES_AUTOHSCROLL, ES_AUTOVSCROLL,
    ES_MULTILINE, ES_WANTRETURN, HICON, IDC_ARROW, MB_ICONWARNING, MB_OK, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_NULL, WM_SETFONT,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_OVERLAPPED,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL, ICONINFO,
};

const TRAY_CLASS: &str = "SeamDrag_TrayWnd";
const SETTINGS_CLASS: &str = "SeamDrag_SettingsWnd";
const WM_TRAYICON: u32 = 0x0400 + 201;
const WM_REFRESH_TRAY: u32 = 0x0400 + 202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;
const BST_CHECKED: u32 = 1;

const CMD_TOGGLE_PAUSE: usize = 1001;
const CMD_SMOOTH_CURSOR: usize = 1002;
const CMD_SETTINGS: usize = 1003;
const CMD_REFRESH_SCREENS: usize = 1004;
const CMD_STARTUP: usize = 1005;
const CMD_OPEN_FOLDER: usize = 1006;
const CMD_EXIT: usize = 1007;

const ID_OFFSET: usize = 2001;
const ID_GAP: usize = 2002;
const ID_SMOOTH: usize = 2003;
const ID_ANIMATE: usize = 2004;
const ID_EXCLUDED: usize = 2005;
const ID_RESET: usize = 2006;
const ID_SAVE: usize = 2007;
const ID_CANCEL: usize = 2008;

struct TrayState {
    coordinator: Arc<DragCoordinator>,
    hwnd: HWND,
    settings_hwnd: HWND,
    settings_font: HFONT,
    white_brush: HBRUSH,
    icon_on: HICON,
    icon_off: HICON,
    taskbar_created_msg: u32,
    settings: Preferences,
    paused: bool,
    admin: bool,
    edit_offset: HWND,
    edit_gap: HWND,
    chk_smooth: HWND,
    chk_animate: HWND,
    edit_excluded: HWND,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

pub fn run_tray(coordinator: Arc<DragCoordinator>) {
    let hwnd = create_tray(Arc::clone(&coordinator));
    if hwnd.is_null() {
        return;
    }
    let coord_cb = Arc::clone(&coordinator);
    let hwnd_val = hwnd as isize;
    coord_cb.set_displays_changed(move || unsafe {
        PostMessageW(hwnd_val as HWND, WM_REFRESH_TRAY, 0, 0);
    });

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    coordinator.clear_displays_changed();
    cleanup_tray();
}

pub fn smoke_test(coordinator: Arc<DragCoordinator>) -> bool {
    let hwnd = create_tray(Arc::clone(&coordinator));
    if hwnd.is_null() {
        log_line("[Tray and settings] FAIL");
        return false;
    }
    toggle_pause();
    let paused = TRAY_STATE.with(|c| c.borrow().as_ref().map(|s| s.paused).unwrap_or(false));
    toggle_pause();
    let resumed = TRAY_STATE.with(|c| c.borrow().as_ref().map(|s| !s.paused).unwrap_or(false));
    open_settings_dialog();
    pump_events();
    let dialog_ok = TRAY_STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| !s.settings_hwnd.is_null())
            .unwrap_or(false)
    });
    let shwnd = TRAY_STATE.with(|c| {
        c.borrow().as_ref().map(|s| s.settings_hwnd).unwrap_or(std::ptr::null_mut())
    });
    if !shwnd.is_null() {
        unsafe { DestroyWindow(shwnd) };
    }
    pump_events();
    cleanup_tray();
    coordinator.configure(Preferences::default(), false);
    let pass = paused && resumed && dialog_ok;
    log_line(format!("[Tray and settings] {}", if pass { "PASS" } else { "FAIL" }));
    pass
}

fn pump_events() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE};
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_QUIT {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn create_tray(coordinator: Arc<DragCoordinator>) -> HWND {
    let settings = Preferences::load();
    coordinator.configure(settings.clone(), false);
    let admin = is_admin();

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls_tray = to_wide(TRAY_CLASS);
    let cls_set = to_wide(SETTINGS_CLASS);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls_tray.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let wc_set = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(settings_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW as usize + 1) as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls_set.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc_set);

        let title = to_wide("SeamDrag_Tray");
        let hwnd = CreateWindowExW(
            0,
            cls_tray.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return std::ptr::null_mut();
        }
        let icon_on = make_dual_monitor_icon(0xFF_20_C9_B7); // teal #20C9B7
        let icon_off = make_dual_monitor_icon(0xFF_A9_A9_A9); // dark gray
        let tb_msg = RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr());
        let white_brush = CreateSolidBrush(0x00FF_FFFF);

        TRAY_STATE.with(|c| {
            *c.borrow_mut() = Some(TrayState {
                coordinator,
                hwnd,
                settings_hwnd: std::ptr::null_mut(),
                settings_font: std::ptr::null_mut(),
                white_brush,
                icon_on,
                icon_off,
                taskbar_created_msg: tb_msg,
                settings,
                paused: false,
                admin,
                edit_offset: std::ptr::null_mut(),
                edit_gap: std::ptr::null_mut(),
                chk_smooth: std::ptr::null_mut(),
                chk_animate: std::ptr::null_mut(),
                edit_excluded: std::ptr::null_mut(),
            });
        });

        add_or_modify_icon(NIM_ADD);
        log_line(format!("托盘已就绪 PID={} admin={admin}", std::process::id()));
        hwnd
    }
}

fn cleanup_tray() {
    let opt = TRAY_STATE.with(|c| c.borrow_mut().take());
    if let Some(s) = opt {
        unsafe {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = s.hwnd;
            nid.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &nid);
            if !s.settings_hwnd.is_null() {
                DestroyWindow(s.settings_hwnd);
            }
            if !s.hwnd.is_null() {
                DestroyWindow(s.hwnd);
            }
            if !s.settings_font.is_null() {
                DeleteObject(s.settings_font);
            }
            if !s.white_brush.is_null() {
                DeleteObject(s.white_brush);
            }
            if !s.icon_on.is_null() {
                DestroyIcon(s.icon_on);
            }
            if !s.icon_off.is_null() {
                DestroyIcon(s.icon_off);
            }
        }
    }
}

fn add_or_modify_icon(action: u32) {
    TRAY_STATE.with(|c| {
        let b = c.borrow();
        let Some(s) = b.as_ref() else { return };
        let summary = s.coordinator.display_summary();
        let state_text = if s.paused {
            "已暂停"
        } else if !summary.is_dual_monitor {
            "等待左右双屏"
        } else {
            "已启用"
        };
        let tip = format!("SeamDrag · {state_text}");
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = s.hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = if s.paused || !summary.is_dual_monitor { s.icon_off } else { s.icon_on };
        let wtip = to_wide(&tip);
        let len = wtip.len().min(nid.szTip.len());
        nid.szTip[..len].copy_from_slice(&wtip[..len]);
        unsafe { Shell_NotifyIconW(action, &nid) };
    });
}

fn toggle_pause() {
    TRAY_STATE.with(|c| {
        let mut b = c.borrow_mut();
        let Some(s) = b.as_mut() else { return };
        s.paused = !s.paused;
        s.coordinator.configure(s.settings.clone(), s.paused);
    });
    add_or_modify_icon(NIM_MODIFY);
}

fn show_context_menu() {
    let (hwnd, paused, smooth, admin, summary) = TRAY_STATE.with(|c| {
        let b = c.borrow();
        let Some(s) = b.as_ref() else { return (std::ptr::null_mut(), false, true, false, None) };
        (s.hwnd, s.paused, s.settings.smooth_cursor, s.admin, Some(s.coordinator.display_summary()))
    });
    if hwnd.is_null() {
        return;
    }
    let Some(summary) = summary else { return };
    let state_text = if paused {
        "已暂停"
    } else if !summary.is_dual_monitor {
        "等待左右双屏"
    } else {
        "已启用"
    };
    let header = format!("SeamDrag 0.5  ·  {}", if admin { "管理员" } else { "普通权限" });
    let status = if summary.is_dual_monitor {
        format!("{state_text}    {} × {}  /  {} × {}", summary.left_w, summary.left_h, summary.right_w, summary.right_h)
    } else {
        state_text.to_string()
    };
    let toggle_label = if paused { "恢复跨屏拖动" } else { "暂停跨屏拖动" };
    let startup_on = preferences::get_startup();

    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, to_wide(&header).as_ptr());
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, to_wide(&status).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_TOGGLE_PAUSE, to_wide(toggle_label).as_ptr());
        let smooth_flags = MF_STRING
            | if smooth { MF_CHECKED } else { MF_UNCHECKED }
            | if paused || !summary.is_dual_monitor { MF_GRAYED } else { 0 };
        AppendMenuW(menu, smooth_flags, CMD_SMOOTH_CURSOR, to_wide("全局光标平滑跨屏").as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_SETTINGS, to_wide("屏幕校准和应用排除…").as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_REFRESH_SCREENS, to_wide("重新检测显示器").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING | if startup_on { MF_CHECKED } else { MF_UNCHECKED },
            CMD_STARTUP,
            to_wide("登录时启动（普通权限）").as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, CMD_OPEN_FOLDER, to_wide("打开配置和日志目录").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_EXIT, to_wide("退出    Ctrl+Alt+Shift+Q").as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}

fn show_warning(hwnd: HWND, msg: &str) {
    unsafe {
        MessageBoxW(hwnd, to_wide(msg).as_ptr(), to_wide("SeamDrag").as_ptr(), MB_OK | MB_ICONWARNING);
    }
}

fn open_settings_dialog() {
    let existing = TRAY_STATE.with(|c| c.borrow().as_ref().map(|s| s.settings_hwnd).unwrap_or(std::ptr::null_mut()));
    if !existing.is_null() {
        unsafe { SetForegroundWindow(existing) };
        return;
    }
    let (settings, summary, icon) = TRAY_STATE.with(|c| {
        let b = c.borrow();
        let Some(s) = b.as_ref() else { return (Preferences::default(), None, std::ptr::null_mut()) };
        (s.settings.clone(), Some(s.coordinator.display_summary()), s.icon_on)
    });
    let Some(summary) = summary else { return };

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = to_wide(SETTINGS_CLASS);
        let title = to_wide("SeamDrag · 跨屏拖动设置");
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            470,
            465,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let sc = |v: i32| (v * dpi + 48) / 96;
        // Resize client to DPI-scaled 450x422
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOMOVE, SWP_NOZORDER};
        let mut rc = RECT { left: 0, top: 0, right: sc(450), bottom: sc(422) };
        AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, WS_EX_DLGMODALFRAME, dpi as u32);
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, rc.right - rc.left, rc.bottom - rc.top, SWP_NOMOVE | SWP_NOZORDER);
        if !icon.is_null() {
            SendMessageW(hwnd, 0x0080 /* WM_SETICON */, 1, icon as isize);
            SendMessageW(hwnd, 0x0080 /* WM_SETICON */, 0, icon as isize);
        }

        let font_h = -((9 * dpi + 36) / 72);
        let font = CreateFontW(
            font_h,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            0,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_SWISS) as u32,
            to_wide("Segoe UI").as_ptr(),
        );

        let make = |cls: &str, text: &str, style: u32, ex: u32, x: i32, y: i32, w: i32, h: i32, id: usize| -> HWND {
            let child = CreateWindowExW(
                ex,
                to_wide(cls).as_ptr(),
                to_wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                sc(x),
                sc(y),
                sc(w),
                sc(h),
                hwnd,
                id as _,
                hinst,
                std::ptr::null(),
            );
            SendMessageW(child, WM_SETFONT, font as WPARAM, 1);
            child
        };

        let header = format!(
            "已按当前屏幕尺寸（{}×{} mm，约 {:.1} 英寸）校准，保存后生效。",
            summary.physical_w_mm, summary.physical_h_mm, summary.diagonal_inches
        );
        make("STATIC", &header, 0, 0, 22, 19, 410, 22, 0);
        make("STATIC", "右屏低于左屏（毫米，高于左屏填负数）", 0, 0, 22, 58, 280, 22, 0);
        let edit_offset = make("EDIT", &format!("{:.1}", settings.offset_mm), ES_AUTOHSCROLL as u32 | WS_TABSTOP, 0x0000_0200, 310, 54, 115, 24, ID_OFFSET);
        make("STATIC", "两块屏幕发光区域之间的间距（毫米）", 0, 0, 22, 97, 280, 22, 0);
        let edit_gap = make("EDIT", &format!("{:.1}", settings.gap_mm), ES_AUTOHSCROLL as u32 | WS_TABSTOP, 0x0000_0200, 310, 93, 115, 24, ID_GAP);
        let chk_smooth = make("BUTTON", "全局光标平滑跨屏（单光标与拖动均生效）", BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 22, 135, 360, 24, ID_SMOOTH);
        SendMessageW(chk_smooth, BM_SETCHECK, if settings.smooth_cursor { BST_CHECKED as usize } else { 0 }, 0);
        let chk_animate = make("BUTTON", "骑缝松手时平滑贴边", BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 22, 165, 280, 24, ID_ANIMATE);
        SendMessageW(chk_animate, BM_SETCHECK, if settings.animate { BST_CHECKED as usize } else { 0 }, 0);
        make("STATIC", "排除的进程名（每行一个，如 game.exe）", 0, 0, 22, 199, 320, 22, 0);
        let excl_text = settings.excluded.join("\r\n");
        let edit_excluded = make(
            "EDIT",
            &excl_text,
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32 | WS_VSCROLL | WS_BORDER | WS_TABSTOP,
            0x0000_0200,
            22,
            227,
            403,
            112,
            ID_EXCLUDED,
        );
        make("BUTTON", "重置校准", BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 22, 368, 105, 30, ID_RESET);
        make("BUTTON", "保存", BS_DEFPUSHBUTTON as u32 | WS_TABSTOP, 0, 240, 368, 85, 30, ID_SAVE);
        make("BUTTON", "取消", BS_PUSHBUTTON as u32 | WS_TABSTOP, 0, 340, 368, 85, 30, ID_CANCEL);

        TRAY_STATE.with(|c| {
            if let Some(s) = c.borrow_mut().as_mut() {
                if !s.settings_font.is_null() {
                    DeleteObject(s.settings_font);
                }
                s.settings_hwnd = hwnd;
                s.settings_font = font;
                s.edit_offset = edit_offset;
                s.edit_gap = edit_gap;
                s.chk_smooth = chk_smooth;
                s.chk_animate = chk_animate;
                s.edit_excluded = edit_excluded;
            }
        });

        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

fn read_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if got > 0 {
            String::from_utf16_lossy(&buf[..got as usize])
        } else {
            String::new()
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    let tb_msg = TRAY_STATE.with(|c| c.borrow().as_ref().map(|s| s.taskbar_created_msg).unwrap_or(0));
    if tb_msg != 0 && msg == tb_msg {
        add_or_modify_icon(NIM_ADD);
        return 0;
    }
    match msg {
        WM_REFRESH_TRAY => {
            add_or_modify_icon(NIM_MODIFY);
            0
        }
        WM_TRAYICON => {
            let ev = (l_param as usize) & 0xFFFF;
            if ev == WM_RBUTTONUP as usize {
                show_context_menu();
            } else if ev == WM_LBUTTONDBLCLK as usize {
                open_settings_dialog();
            }
            0
        }
        WM_COMMAND => {
            let id = w_param & 0xFFFF;
            match id {
                CMD_TOGGLE_PAUSE => toggle_pause(),
                CMD_SMOOTH_CURSOR => {
                    let res: Result<(), String> = TRAY_STATE.with(|c| {
                        let mut b = c.borrow_mut();
                        let Some(s) = b.as_mut() else { return Ok(()) };
                        let mut next = s.settings.clone();
                        next.smooth_cursor = !next.smooth_cursor;
                        next.save()?;
                        s.settings = next.clone();
                        s.coordinator.configure(next, s.paused);
                        Ok(())
                    });
                    if let Err(e) = res {
                        show_warning(hwnd, &e);
                    }
                    add_or_modify_icon(NIM_MODIFY);
                }
                CMD_SETTINGS => open_settings_dialog(),
                CMD_REFRESH_SCREENS => {
                    TRAY_STATE.with(|c| {
                        if let Some(s) = c.borrow().as_ref() {
                            s.coordinator.refresh_screens();
                        }
                    });
                    add_or_modify_icon(NIM_MODIFY);
                }
                CMD_STARTUP => {
                    let next = !preferences::get_startup();
                    if let Err(e) = preferences::set_startup(next) {
                        show_warning(hwnd, &e);
                    }
                }
                CMD_OPEN_FOLDER => {
                    let dir = preferences::folder();
                    let _ = std::fs::create_dir_all(&dir);
                    ShellExecuteW(
                        std::ptr::null_mut(),
                        to_wide("open").as_ptr(),
                        to_wide(&dir.display().to_string()).as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        SW_SHOW,
                    );
                }
                CMD_EXIT => PostQuitMessage(0),
                _ => {}
            }
            0
        }
        WM_DESTROY => 0,
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC => {
            let hdc = w_param as _;
            SetBkMode(hdc, TRANSPARENT as i32);
            TRAY_STATE.with(|c| {
                c.borrow().as_ref().map(|s| s.white_brush as LRESULT).unwrap_or(0)
            })
        }
        WM_COMMAND => {
            let id = w_param & 0xFFFF;
            match id {
                ID_RESET => {
                    TRAY_STATE.with(|c| {
                        if let Some(s) = c.borrow().as_ref() {
                            SetWindowTextW(s.edit_offset, to_wide("0.0").as_ptr());
                            SetWindowTextW(s.edit_gap, to_wide("0.0").as_ptr());
                        }
                    });
                }
                ID_SAVE => {
                    let result: Result<(), String> = TRAY_STATE.with(|c| {
                        let mut b = c.borrow_mut();
                        let Some(s) = b.as_mut() else { return Ok(()) };
                        let offset = read_window_text(s.edit_offset)
                            .trim()
                            .parse::<f64>()
                            .map_err(|_| "高度差请输入有效数字（-60 到 60）。".to_string())?
                            .clamp(-60.0, 60.0);
                        let gap = read_window_text(s.edit_gap)
                            .trim()
                            .parse::<f64>()
                            .map_err(|_| "屏幕间距请输入有效数字（0 到 40）。".to_string())?
                            .clamp(0.0, 40.0);
                        let smooth = SendMessageW(s.chk_smooth, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
                        let animate = SendMessageW(s.chk_animate, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
                        let lines = read_window_text(s.edit_excluded)
                            .lines()
                            .map(|l| l.to_string())
                            .collect::<Vec<_>>();
                        let next = Preferences {
                            offset_mm: offset,
                            gap_mm: gap,
                            animate,
                            smooth_cursor: smooth,
                            excluded: Preferences::normalize(lines),
                        };
                        next.save()?;
                        s.settings = next.clone();
                        s.coordinator.configure(next, s.paused);
                        Ok(())
                    });
                    match result {
                        Ok(()) => {
                            add_or_modify_icon(NIM_MODIFY);
                            DestroyWindow(hwnd);
                        }
                        Err(e) => show_warning(hwnd, &e),
                    }
                }
                ID_CANCEL => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            TRAY_STATE.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut() {
                    if let Some(s) = b.as_mut() {
                        if s.settings_hwnd == hwnd {
                            s.settings_hwnd = std::ptr::null_mut();
                        }
                    }
                }
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

fn make_dual_monitor_icon(accent_argb: u32) -> HICON {
    const W: i32 = 32;
    const H: i32 = 32;
    let mut pixels = vec![0u32; (W * H) as usize];
    let bg = 0xFF_19_19_70u32; // MidnightBlue
    let white = 0xFF_FF_FF_FFu32;

    let mut fill_rect = |x0: i32, y0: i32, w: i32, h: i32, color: u32| {
        for y in y0.max(0)..(y0 + h).min(H) {
            for x in x0.max(0)..(x0 + w).min(W) {
                pixels[(y * W + x) as usize] = color;
            }
        }
    };
    fill_rect(0, 4, 32, 21, bg);
    fill_rect(1, 5, 14, 19, accent_argb);
    fill_rect(17, 5, 14, 19, accent_argb);
    fill_rect(5, 26, 7, 2, white);
    fill_rect(20, 26, 7, 2, white);
    // Arrow polygon: shaft (5..20, 12..17) + triangle tip (20,8)->(27,15)->(20,21)
    fill_rect(5, 12, 16, 6, bg);
    for dy in 0..=6 {
        let x_end = 27 - dy;
        for x in 20..=x_end {
            let yt = 15 - dy;
            let yb = 15 + dy;
            if yt >= 8 {
                pixels[(yt * W + x) as usize] = bg;
            }
            if yb <= 21 {
                pixels[(yb * W + x) as usize] = bg;
            }
        }
    }

    unsafe {
        let sdc = GetDC(std::ptr::null_mut());
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: W,
                biHeight: -H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(sdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if !hbm_color.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());
        }
        let mask_bytes = vec![0u8; ((W * H) / 8) as usize];
        let hbm_mask = windows_sys::Win32::Graphics::Gdi::CreateBitmap(W, H, 1, 1, mask_bytes.as_ptr() as *const _);
        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii);
        if !hbm_color.is_null() {
            DeleteObject(hbm_color);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask);
        }
        ReleaseDC(std::ptr::null_mut(), sdc);
        let _ = (GDI_ERROR, CreateCompatibleDC, DeleteDC, SelectObject);
        icon
    }
}
