#![windows_subsystem = "windows"]

mod drag_coordinator;
mod ghost_canvas;
mod log;
mod monitor_mapper;
mod preferences;
mod safety_guard;
mod seam_cursor_hook;
mod tray;
mod win;

use drag_coordinator::{DragCoordinator, DragMode};
use log::log_line;
use monitor_mapper::{MonitorMapper, ScreenSide, UnifiedRect, UNIT_HEIGHT};
use preferences::Preferences;
use seam_cursor_hook::{SeamCursorHook, SeamGeometry};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use win::{
    fmt_rect, get_window_dpi_awareness, rect_h, rect_w, to_wide, DpiAwareness, DWMWCP_DONOTROUND,
    DWMWA_WINDOW_CORNER_PREFERENCE, WM_GETMINMAXINFO, WM_NCHITTEST,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject,
    EndPaint, FillRect, GetDC, GetStockObject, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLACK_BRUSH, DIB_RGB_COLORS, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, GetWindowDpiAwarenessContext, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, DPI_AWARENESS_CONTEXT_UNAWARE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, MessageBoxW, RegisterClassExW, SetWindowPos, ShowWindow, TranslateMessage,
    GWL_EXSTYLE, MB_ICONINFORMATION, MB_OK, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};

const DUMMY_CLASS: &str = "CrossScreenDrag_SelfTestDummy";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a.eq_ignore_ascii_case(flag));

    if has("--dummy-window") {
        let ctx = if has("--system") {
            DPI_AWARENESS_CONTEXT_SYSTEM_AWARE
        } else if has("--unaware") {
            DPI_AWARENESS_CONTEXT_UNAWARE
        } else {
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        };
        let code = run_dummy_window(ctx, has("--minwidth"), has("--noactivate"), has("--large"));
        std::process::exit(code);
    }

    let self_test = has("--self-test");
    let console_mode = has("--console") || has("--trace");
    let is_tray = has("--tray") || (!self_test && !console_mode);

    if !is_tray {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let mutex_handle = if self_test {
        std::ptr::null_mut()
    } else {
        unsafe {
            let h = CreateMutexW(
                std::ptr::null(),
                0,
                to_wide(r"Local\CrossScreenDrag.Desktop.v1").as_ptr(),
            );
            if h.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
                if !h.is_null() {
                    CloseHandle(h);
                }
                if is_tray {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        to_wide("跨屏拖动已运行。请在任务栏的隐藏图标中找到双屏图标。").as_ptr(),
                        to_wide("SeamDrag").as_ptr(),
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
                std::process::exit(3);
            }
            h
        }
    };

    if is_tray {
        preferences::refresh_startup_path_if_enabled();
        log::init_tray_log();
    }

    safety_guard::initialize();

    log_line("================================================================");
    log_line("  SeamDrag 0.5 (Rust) · 跨屏拖动");
    log_line("================================================================");

    let Some(mapper) = MonitorMapper::detect() else {
        log_line("[错误] 无法读取显示器信息！");
        log::shutdown_log();
        std::process::exit(1);
    };

    for (i, m) in mapper.all.iter().enumerate() {
        log_line(format!(
            "  屏幕 #{}: {} {} | {} | DPI={} ({:.0}%)",
            i + 1,
            m.device_name,
            if m.is_primary { "[主屏]" } else { "      " },
            fmt_rect(&m.bounds),
            m.dpi_x,
            m.scale() * 100.0
        ));
    }
    if mapper.is_dual_monitor() {
        log_line(format!(
            "  统一物理坐标空间: 左屏 [0..2560, 0..1440] ({:.2}x) <-> 中缝 X={} <-> 右屏 [2560..5120, 0..1440] ({:.2}x, Y偏移={}px 已消除)",
            mapper.left_scale_x(),
            mapper.seam_pixel_x(),
            mapper.right_scale_x(),
            mapper.right.bounds.top
        ));
    }

    let coordinator = Arc::new(DragCoordinator::new(mapper, has("--trace"), self_test));
    log_line(format!(
        "  全局紧急恢复退出热键 [Ctrl + Alt + Shift + Q]: {}",
        if coordinator.hotkey_registered() { "已就绪" } else { "注册失败" }
    ));
    log_line(format!(
        "  WinEvent 拖动钩子监听: {}",
        if coordinator.hooks_installed() { "已挂载" } else { "挂载失败" }
    ));
    if !self_test {
        log_line(format!(
            "  全局光标跨缝钩子 (WH_MOUSE_LL): {}",
            if coordinator.cursor_hook_installed() { "已挂载" } else { "未挂载" }
        ));
    }
    log_line("----------------------------------------------------------------");

    if self_test {
        let code = run_all_self_tests(Arc::clone(&coordinator));
        safety_guard::restore_all("SelfTestExit", false);
        drop(coordinator);
        if !mutex_handle.is_null() {
            unsafe { CloseHandle(mutex_handle) };
        }
        std::process::exit(code);
    }

    if !coordinator.hooks_installed() || !coordinator.hotkey_registered() {
        if is_tray {
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    to_wide("未能注册拖动监听或紧急热键，请检查是否已有实例运行。").as_ptr(),
                    to_wide("SeamDrag").as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
        }
        log::shutdown_log();
        std::process::exit(4);
    }

    if is_tray {
        tray::run_tray(Arc::clone(&coordinator));
    } else {
        coordinator.configure(Preferences::load(), false);
        log_line(">>> 后台跨屏拖动代理正在运行中！按 Ctrl+Alt+Shift+Q 退出。");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    drop(coordinator);
    safety_guard::restore_all("CleanShutdown", false);
    log::shutdown_log();
    if !mutex_handle.is_null() {
        unsafe { CloseHandle(mutex_handle) };
    }
}

fn spawn_dummy(flags: &[&str]) -> Option<(std::process::Child, HWND)> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--dummy-window").args(flags).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let trimmed = line.trim();
    let hex = trimmed.strip_prefix("HWND=0x")?;
    let val = usize::from_str_radix(hex, 16).ok()?;
    std::thread::sleep(Duration::from_millis(220));
    Some((child, val as HWND))
}

fn run_all_self_tests(coordinator: Arc<DragCoordinator>) -> i32 {
    let Some(mut mapper) = MonitorMapper::detect() else { return 1 };
    if !mapper.is_dual_monitor()
        || mapper.seam_pixel_x() != 3840
        || rect_w(&mapper.left.bounds) != 3840
        || rect_w(&mapper.right.bounds) != 2560
    {
        log_line("自检需要项目所用的 4K + 2K 双屏布局。");
        return 1;
    }

    let mut code = run_e2e_test(&mapper, &coordinator);
    for (aw, flags) in [
        (DpiAwareness::System, vec!["--system"]),
        (DpiAwareness::Unaware, vec!["--unaware"]),
        (DpiAwareness::System, vec!["--system", "--large"]),
    ] {
        if !test_repeated_landing(&mapper, &coordinator, aw, &flags) {
            code = 2;
        }
    }
    if !test_calibration(&mut mapper, &coordinator) {
        code = 2;
    }
    if !test_pause_and_exclusion(&coordinator) {
        code = 2;
    }
    if !test_snap_and_compat(&mapper, &coordinator) {
        code = 2;
    }
    if !test_seam_cursor_hook(&mapper) {
        code = 2;
    }
    if !tray::smoke_test(coordinator) {
        code = 2;
    }
    code
}

fn run_e2e_test(mapper: &MonitorMapper, coordinator: &Arc<DragCoordinator>) -> i32 {
    log_line("[端到端自检] 启动跨进程模拟窗口，测试「左屏 4K -> 跨中缝拼接 -> 右屏 2K 落位尺寸校准」全链路...");
    let Some((mut child, hwnd)) = spawn_dummy(&[]) else {
        log_line("[自检失败] 无法启动测试子进程");
        return 1;
    };
    let rt = mapper.right.bounds.top;
    let expected_warp_y = rt + 420;
    let hv = hwnd as isize;

    coordinator.set_test_cursor(POINT { x: 3050, y: 630 });
    coordinator.invoke(move |st| st.begin_tracking_window(hv as HWND, true));
    coordinator.set_test_cursor(POINT { x: 3810, y: 630 });
    coordinator.invoke(|st| st.on_drag_step());
    std::thread::sleep(Duration::from_millis(250));

    let left_rgb = read_screen_rgb(3700, 750);
    let right_rgb = read_screen_rgb(3950, rt + 490);
    let origin_rgb = read_screen_rgb(2750, 750);
    let origin_hidden = !(origin_rgb.0 > 200 && origin_rgb.1 < 90 && origin_rgb.2 < 100);
    let left_red = left_rgb.0 > 200 && left_rgb.1 < 90 && left_rgb.2 < 100;
    let right_blue = right_rgb.2 > 200 && right_rgb.0 < 80;
    let seam_ok = origin_hidden && left_red && right_blue;
    log_line(format!(
        "  [1. 跨缝期校验] 原位已隐身={} {:?} | 左屏4K替身={:?} | 右屏2K替身={:?} -> {}",
        origin_hidden,
        origin_rgb,
        left_rgb,
        right_rgb,
        if seam_ok { "PASS" } else { "FAIL" }
    ));

    coordinator.set_test_cursor(POINT { x: 3845, y: 630 });
    coordinator.invoke(|st| st.on_drag_step());
    let warped = coordinator.get_test_cursor();
    let warp_ok = (warped.y - expected_warp_y).abs() <= 3;
    log_line(format!(
        "  [2. 鼠标跨缝水平补偿] 输入(3845,630) -> 补偿后({},{}) (期望 Y≈{}) -> {}",
        warped.x,
        warped.y,
        expected_warp_y,
        if warp_ok { "PASS" } else { "FAIL" }
    ));

    coordinator.set_test_cursor(POINT { x: 3900, y: expected_warp_y });
    coordinator.invoke(|st| st.on_drag_step());
    std::thread::sleep(Duration::from_millis(60));
    coordinator.invoke(|st| st.finalize_session("SimulatedDropOnSeam"));
    std::thread::sleep(Duration::from_millis(250));

    let mut landed: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(hwnd, &mut landed) };
    let landed_rgb = read_screen_rgb(landed.left + 100, landed.top + 100);
    let size_ok = (rect_w(&landed) - 600).abs() <= 4 && (rect_h(&landed) - 400).abs() <= 4;
    let seam_clamped = landed.left >= mapper.right.bounds.left - 16;
    let vis_ok = landed_rgb.0 > 200;
    log_line(format!(
        "  [3. 中缝松手防爆炸与校准] 落位矩形={} | 恢复不透明采样={:?} -> {}",
        fmt_rect(&landed),
        landed_rgb,
        if size_ok && seam_clamped && vis_ok { "PASS" } else { "FAIL" }
    ));

    safety_guard::restore_window(hwnd, false);
    let _ = child.kill();
    let _ = child.wait();

    let stable = test_seam_drift(mapper);
    let walls = test_blind_zones(mapper);
    let diag = test_diagonal(mapper);
    if seam_ok && warp_ok && size_ok && seam_clamped && vis_ok && stable && walls && diag {
        0
    } else {
        2
    }
}

fn test_seam_drift(mapper: &MonitorMapper) -> bool {
    let seam = mapper.seam_pixel_x();
    let rt = mapper.right.bounds.top;
    let mut side = ScreenSide::Left;
    let mut prev = POINT { x: seam - 1, y: 1500 };
    let mut max_err = 0;
    for i in 0..100 {
        let right = i % 2 == 0;
        let sample = POINT { x: if right { seam } else { seam - 1 }, y: prev.y };
        let (mapped, warped) = mapper.warp_cursor_across_seam_if_needed(sample, prev, &mut side, true);
        if !warped || mapped.x != sample.x {
            return false;
        }
        prev = mapped;
        let exp = if right { rt + 1000 } else { 1500 };
        max_err = max_err.max((prev.y - exp).abs());
    }
    log_line(format!(
        "  [4. 中缝 1px 往返 50 次] 最大 Y 偏差={max_err}px -> {}",
        if max_err <= 1 { "PASS" } else { "FAIL" }
    ));
    max_err <= 1
}

fn test_blind_zones(mapper: &MonitorMapper) -> bool {
    let seam = mapper.seam_pixel_x();
    let rt = mapper.right.bounds.top;
    let rb = mapper.right.bounds.bottom;
    let lb = mapper.left.bounds.bottom;
    let mut ys = Vec::new();
    if rt > 20 {
        ys.push(0);
        ys.push(rt / 2);
    }
    if rb < lb - 20 {
        ys.push((rb + 55).min(lb - 1));
        ys.push(lb - 1);
    }
    let mut ok = !ys.is_empty();
    for y in ys {
        let mut side = ScreenSide::Left;
        let (mapped, crossed) = mapper.warp_cursor_across_seam_if_needed(
            POINT { x: seam - 1, y },
            POINT { x: seam - 2, y },
            &mut side,
            true,
        );
        ok &= crossed && mapped.x == seam && mapped.y >= rt && mapped.y < rb;
        let (back, returned) = mapper.warp_cursor_across_seam_if_needed(
            POINT { x: seam - 1, y: mapped.y },
            mapped,
            &mut side,
            true,
        );
        ok &= returned && side == ScreenSide::Left && (back.y - y).abs() <= 1;
    }
    log_line(format!("  [5. 上下盲区往返] {}", if ok { "PASS" } else { "FAIL" }));
    ok
}

fn test_diagonal(mapper: &MonitorMapper) -> bool {
    let rt = mapper.right.bounds.top;
    let mut ok = true;
    for (x0, y0, x1, y1, exp) in [
        (3838, 630, 3842, 633, rt + 422),
        (3900, rt + 495, 3600, rt + 445, 668),
        (2900, 600, 4900, 750, rt + 500),
        (3838, 250, 3841, rt + 57, rt + 167),
        (3837, 250, 3839, 265, rt + 177),
    ] {
        let mut side = mapper.get_side_for_pixel_x(x0);
        let (mapped, warped) = mapper.warp_cursor_across_seam_if_needed(
            POINT { x: x1, y: y1 },
            POINT { x: x0, y: y0 },
            &mut side,
            true,
        );
        ok &= warped && mapped.y == exp;
    }
    log_line(format!("  [6. 斜拖、快速跨缝、系统推移] {}", if ok { "PASS" } else { "FAIL" }));
    ok
}

fn test_repeated_landing(
    mapper: &MonitorMapper,
    coordinator: &Arc<DragCoordinator>,
    awareness: DpiAwareness,
    flags: &[&str],
) -> bool {
    let Some((mut child, hwnd)) = spawn_dummy(flags) else {
        return false;
    };
    let large = flags.contains(&"--large");
    let ok = (|| {
        if get_window_dpi_awareness(hwnd) != awareness {
            return false;
        }
        let mut start: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(hwnd, &mut start) };
        let rt = mapper.right.bounds.top;
        let hv = hwnd as isize;
        let mut all_ok = true;
        for i in 0..5 {
            let right = i % 2 == 0;
            let mut r: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(hwnd, &mut r) };
            coordinator.set_test_cursor(POINT {
                x: r.left + rect_w(&r) / 2,
                y: r.top + if right { 30 } else { 20 },
            });
            coordinator.invoke(move |st| st.begin_tracking_window(hv as HWND, true));
            coordinator.set_test_cursor(POINT {
                x: mapper.seam_pixel_x() + if right { -20 } else { 20 },
                y: if right { 630 } else { rt + 420 },
            });
            coordinator.invoke(|st| st.on_drag_step());
            coordinator.set_test_cursor(POINT {
                x: mapper.seam_pixel_x() + if right { 60 } else { -60 },
                y: if right { 630 } else { rt + 420 },
            });
            coordinator.invoke(|st| st.on_drag_step());
            if large && i == 0 {
                unsafe {
                    let prev = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd));
                    if prev.is_null() {
                        return false;
                    }
                    let mut changed: RECT = std::mem::zeroed();
                    let ok_resize = SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 2169, 1400, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) != 0
                        && GetWindowRect(hwnd, &mut changed) != 0
                        && rect_w(&changed) == 2169
                        && rect_h(&changed) == 1400;
                    SetThreadDpiAwarenessContext(prev);
                    if !ok_resize {
                        return false;
                    }
                }
            }
            coordinator.invoke(|st| st.finalize_session("RepeatedDrop"));
            std::thread::sleep(Duration::from_millis(120));
            let mut end: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(hwnd, &mut end) };
            let scale = if right { mapper.right_scale_x() / mapper.left_scale_x() } else { 1.0 };
            let pass = (rect_w(&end) as f64 - rect_w(&start) as f64 * scale).abs() <= 3.0
                && (rect_h(&end) as f64 - rect_h(&start) as f64 * scale).abs() <= 3.0
                && ((if right { end.left } else { end.right }) - mapper.seam_pixel_x()).abs() <= 16
                && (end.top - if right { rt + 400 } else { 600 }).abs() <= 8;
            log_line(format!(
                "  [{} {}/5] {} -> {} {}",
                awareness.as_str(),
                i + 1,
                fmt_rect(&start),
                fmt_rect(&end),
                if pass { "PASS" } else { "FAIL" }
            ));
            all_ok &= pass;
        }
        all_ok
    })();
    let _ = child.kill();
    let _ = child.wait();
    ok
}

fn test_calibration(mapper: &mut MonitorMapper, coordinator: &Arc<DragCoordinator>) -> bool {
    let settings = Preferences { gap_mm: 12.0, offset_mm: 7.5, ..Preferences::default() };
    mapper.calibrate(&settings);
    coordinator.configure(settings, false);
    let mut side = ScreenSide::Left;
    let before = POINT { x: 3838, y: 630 };
    let (across, _) = mapper.warp_cursor_across_seam_if_needed(POINT { x: 3841, y: 630 }, before, &mut side, true);
    let unified = mapper.cursor_pixel_to_unified(across, side);
    let (back, _) = mapper.warp_cursor_across_seam_if_needed(POINT { x: 3839, y: across.y }, across, &mut side, true);
    let ghost = UnifiedRect { left: 2300.0, top: 420.0, width: 660.0, height: 400.0 };
    let slices = mapper.compute_monitor_slices(ghost);
    let (_, _, landing) = mapper.compute_landing_visible_rect(ghost);
    let pass = (unified.1 - 420.0).abs() <= 0.5
        && (back.y - 630).abs() <= 1
        && slices.has_left
        && slices.has_right
        && ((slices.right_frac0 - slices.left_frac1) * ghost.width - 12.0 * mapper.units_per_mm).abs() < 0.01
        && slices.left_rect.top == 630
        && slices.right_rect.top == across.y
        && landing.top == slices.right_rect.top
        && landing.left == 3840;
    mapper.calibrate(&Preferences::default());
    coordinator.configure(Preferences::default(), false);
    log_line(format!("[Calibration] {}", if pass { "PASS" } else { "FAIL" }));
    pass
}

fn test_pause_and_exclusion(coordinator: &Arc<DragCoordinator>) -> bool {
    let Some((mut child, hwnd)) = spawn_dummy(&[]) else { return false };
    let hv = hwnd as isize;
    let orig_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
    coordinator.set_test_cursor(POINT { x: 3050, y: 630 });
    coordinator.invoke(move |st| {
        st.begin_tracking_window(hv as HWND, true);
        st.shared.set_test_cursor_stub(3820, 630);
        st.on_drag_step();
        let _ = tx.send(st.session.as_ref().map(|s| s.proxy_active).unwrap_or(false));
    });
    let active = rx.recv().unwrap_or(false);
    coordinator.configure(Preferences::default(), true);
    let restored = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } == orig_style;

    let (tx2, rx2) = std::sync::mpsc::sync_channel::<bool>(1);
    coordinator.invoke(move |st| {
        st.begin_tracking_window(hv as HWND, true);
        let _ = tx2.send(st.session.is_none());
    });
    let skipped_paused = rx2.recv().unwrap_or(false);

    let exe_stem = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "SeamDrag".into());
    coordinator.configure(
        Preferences { excluded: Preferences::normalize([format!("{}.exe", exe_stem.to_uppercase())]), ..Preferences::default() },
        false,
    );
    let (tx3, rx3) = std::sync::mpsc::sync_channel::<bool>(1);
    coordinator.invoke(move |st| {
        st.begin_tracking_window(hv as HWND, true);
        let _ = tx3.send(st.session.is_none());
    });
    let skipped_excl = rx3.recv().unwrap_or(false);

    coordinator.configure(Preferences::default(), false);
    let _ = child.kill();
    let _ = child.wait();
    let pass = active && restored && skipped_paused && skipped_excl;
    log_line(format!("[Pause, restore, exclude] {}", if pass { "PASS" } else { "FAIL" }));
    pass
}

fn test_snap_and_compat(mapper: &MonitorMapper, coordinator: &Arc<DragCoordinator>) -> bool {
    // 1. overlaySkip
    let overlay_skip = if let Some((mut child, hwnd)) = spawn_dummy(&["--noactivate"]) {
        let hv = hwnd as isize;
        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        coordinator.set_test_cursor(POINT { x: 3050, y: 630 });
        coordinator.invoke(move |st| {
            st.begin_tracking_window(hv as HWND, true);
            let _ = tx.send(st.session.is_none());
        });
        let _ = child.kill();
        let _ = child.wait();
        rx.recv().unwrap_or(false)
    } else {
        false
    };

    // 2. snapPreserved
    let snap_preserved = if let Some((mut child, hwnd)) = spawn_dummy(&[]) {
        let hv = hwnd as isize;
        let orig_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let work = mapper.right.work_area;
        let snap_w = 853;
        let snap_l = work.left + 850;
        let rt = mapper.right.bounds.top;
        let center_r = (mapper.right.bounds.left + mapper.right.bounds.right) / 2;
        coordinator.invoke(move |st| {
            st.shared.set_test_cursor_stub(3050, 630);
            st.begin_tracking_window(hv as HWND, true);
            st.shared.set_test_cursor_stub(3820, 630);
            st.on_drag_step();
            st.shared.set_test_cursor_stub(3900, rt + 420);
            st.on_drag_step();
            st.shared.set_test_cursor_stub(center_r, rt + 40);
            st.on_drag_step();
            unsafe {
                let mut r0: RECT = std::mem::zeroed();
                let mut v0: RECT = std::mem::zeroed();
                GetWindowRect(hv as HWND, &mut r0);
                DwmGetWindowAttribute(hv as HWND, DWMWA_EXTENDED_FRAME_BOUNDS as u32, &mut v0 as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32);
                let inset_l = v0.left - r0.left;
                let inset_t = v0.top - r0.top;
                let extra_w = rect_w(&r0) - rect_w(&v0);
                let extra_h = rect_h(&r0) - rect_h(&v0);
                SetWindowPos(hv as HWND, std::ptr::null_mut(), snap_l - inset_l, work.top - inset_t, snap_w + extra_w, rect_h(&work) + extra_h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            st.finalize_session("SimulatedSnapLayout");
        });
        std::thread::sleep(Duration::from_millis(150));
        let mut vis_after: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32, &mut vis_after as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32);
        }
        let ok = (rect_h(&vis_after) - rect_h(&work)).abs() <= 16
            && (rect_w(&vis_after) - snap_w).abs() <= 24
            && unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } == orig_style;
        let _ = child.kill();
        let _ = child.wait();
        ok
    } else {
        false
    };

    // 3. minWidthClamped
    let min_width_clamped = if let Some((mut child, hwnd)) = spawn_dummy(&["--minwidth"]) {
        let rt = mapper.right.bounds.top;
        unsafe {
            SetWindowPos(hwnd, std::ptr::null_mut(), 3900, rt + 200, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            std::thread::sleep(Duration::from_millis(80));
            SetWindowPos(hwnd, std::ptr::null_mut(), 3900, rt + 200, 600, 400, SWP_NOZORDER | SWP_NOACTIVATE);
            std::thread::sleep(Duration::from_millis(100));
        }
        let hv = hwnd as isize;
        coordinator.invoke(move |st| {
            st.shared.set_test_cursor_stub(4200, rt + 230);
            st.begin_tracking_window(hv as HWND, true);
            st.shared.set_test_cursor_stub(3810, rt + 230);
            st.on_drag_step();
            st.shared.set_test_cursor_stub(3780, rt + 230);
            st.on_drag_step();
            st.finalize_session("MinWidthClampTest");
        });
        std::thread::sleep(Duration::from_millis(150));
        let mut vis_after: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32, &mut vis_after as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32);
        }
        let ok = vis_after.right <= mapper.left.bounds.right + 2 && rect_w(&vis_after) >= 1080;
        let _ = child.kill();
        let _ = child.wait();
        ok
    } else {
        false
    };

    // 4. hiddenAborted
    let hidden_aborted = if let Some((mut child, hwnd)) = spawn_dummy(&[]) {
        let hv = hwnd as isize;
        let orig_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        coordinator.invoke(move |st| {
            st.shared.set_test_cursor_stub(3050, 630);
            st.begin_tracking_window(hv as HWND, true);
            st.shared.set_test_cursor_stub(3820, 630);
            st.on_drag_step();
            let proxy_on = st.session.as_ref().map(|s| s.proxy_active).unwrap_or(false);
            unsafe { ShowWindow(hv as HWND, SW_HIDE) };
            st.on_drag_step();
            let ok = proxy_on && st.session.is_none() && unsafe { GetWindowLongPtrW(hv as HWND, GWL_EXSTYLE) } == orig_style;
            let _ = tx.send(ok);
        });
        let _ = child.kill();
        let _ = child.wait();
        rx.recv().unwrap_or(false)
    } else {
        false
    };

    let pass = overlay_skip && snap_preserved && min_width_clamped && hidden_aborted;
    log_line(format!(
        "[Snap & compatibility] overlaySkip={overlay_skip} snapPreserved={snap_preserved} minWidthClamped={min_width_clamped} hiddenAborted={hidden_aborted} -> {}",
        if pass { "PASS" } else { "FAIL" }
    ));
    pass
}

fn test_seam_cursor_hook(mapper: &MonitorMapper) -> bool {
    let rt = mapper.right.bounds.top;
    let geom = SeamGeometry {
        is_dual_monitor: mapper.is_dual_monitor(),
        left_bounds: mapper.left.bounds,
        right_bounds: mapper.right.bounds,
        seam_pixel_x: mapper.seam_pixel_x(),
        right_origin_y: 0.0,
        unit_height: UNIT_HEIGHT,
    };
    let hook = SeamCursorHook::new(geom, true, false);

    let init_ok = hook.try_evaluate_move(POINT { x: 3838, y: 630 }, geom, false).is_none();

    let lr = hook.try_evaluate_move(POINT { x: 3842, y: 633 }, geom, false);
    let lr_ok = matches!(lr, Some(p) if p.x == 3842 && p.y == rt + 422);
    if let Some(p) = lr {
        hook.commit_position(p, geom.seam_pixel_x);
    }
    let rl = hook.try_evaluate_move(POINT { x: 3839, y: rt + 422 }, geom, false);
    let rl_ok = matches!(rl, Some(p) if p.x == 3839 && (p.y - 633).abs() <= 1);
    if let Some(p) = rl {
        hook.commit_position(p, geom.seam_pixel_x);
    }

    hook.update_config(geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3838, y: 250 }, geom, false);
    let wall = hook.try_evaluate_move(POINT { x: 3839, y: 250 }, geom, false);
    let wall_ok = matches!(wall, Some(p) if p.x == 3840 && p.y == rt + 167);

    hook.update_config(geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3839, y: 250 }, geom, false);
    let wall_stick = hook.try_evaluate_move(POINT { x: 3839, y: 250 }, geom, false);
    let wall_stick_ok = matches!(wall_stick, Some(p) if p.x == 3840 && p.y == rt + 167);

    hook.update_config(geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3840, y: rt + 167 }, geom, false);
    let back_dead = hook.try_evaluate_move(POINT { x: 3839, y: rt + 167 }, geom, false);
    let back_dead_ok = matches!(back_dead, Some(p) if p.x <= 3838 && (p.y - 250).abs() <= 1);

    hook.update_config(geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3838, y: 250 }, geom, false);
    let pushed = hook.try_evaluate_move(POINT { x: 3842, y: rt + 57 }, geom, false);
    let pushed_ok = matches!(pushed, Some(p) if p.x == 3842 && p.y == rt + 167);

    hook.update_config(geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3838, y: 630 }, geom, false);
    let clip_ok = hook.try_evaluate_move(POINT { x: 3842, y: 633 }, geom, true).is_none();

    let offset_units = 7.5 * mapper.units_per_mm;
    let cal_geom = SeamGeometry { right_origin_y: offset_units, ..geom };
    hook.update_config(cal_geom, true);
    let _ = hook.try_evaluate_move(POINT { x: 3838, y: 630 }, cal_geom, false);
    let cal = hook.try_evaluate_move(POINT { x: 3842, y: 630 }, cal_geom, false);
    let exp_cal_y = rt + (((630.0 / 2160.0) - (offset_units / UNIT_HEIGHT)) * 1440.0).round() as i32;
    let cal_ok = matches!(cal, Some(p) if p.x == 3842 && (p.y - exp_cal_y).abs() <= 1);

    hook.update_config(geom, true);
    let reset_ok = hook.try_evaluate_move(POINT { x: 3842, y: 630 }, geom, false).is_none();

    let pass = init_ok && lr_ok && rl_ok && wall_ok && wall_stick_ok && back_dead_ok && pushed_ok && clip_ok && cal_ok && reset_ok;
    log_line(format!(
        "[SeamCursorHook] init={init_ok} lr={lr_ok} rl={rl_ok} wall={wall_ok} wallStick={wall_stick_ok} backDead={back_dead_ok} pushed={pushed_ok} clip={clip_ok} cal={cal_ok} reset={reset_ok} -> {}",
        if pass { "PASS" } else { "FAIL" }
    ));
    pass
}

thread_local! {
    static DUMMY_MINWIDTH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "system" fn dummy_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if msg == WM_GETMINMAXINFO && DUMMY_MINWIDTH.with(|c| c.get()) && GetDpiForWindow(hwnd) >= 144 {
        let ptr = (l_param as *mut u8).add(24) as *mut i32;
        *ptr = 1100;
        return 0;
    }
    if msg == WM_NCHITTEST {
        let mut bounds: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut bounds);
        let x = (l_param & 0xFFFF) as i16 as i32;
        return if x >= bounds.right - 6 { 11 } else { 2 };
    }
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut wr: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut wr);
        let w = rect_w(&wr);
        let h = rect_h(&wr);
        let r_l = RECT { left: 0, top: 0, right: w / 2, bottom: h };
        let r_r = RECT { left: w / 2, top: 0, right: w, bottom: h };
        let bl = CreateSolidBrush(0x003C_28F0);
        let br = CreateSolidBrush(0x00F5_821E);
        FillRect(hdc, &r_l, bl);
        FillRect(hdc, &r_r, br);
        DeleteObject(bl);
        DeleteObject(br);
        EndPaint(hwnd, &ps);
        return 0;
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

fn run_dummy_window(ctx: windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT, min_width: bool, no_activate: bool, large: bool) -> i32 {
    unsafe {
        if SetProcessDpiAwarenessContext(ctx) == 0 {
            return 1;
        }
        DUMMY_MINWIDTH.with(|c| c.set(min_width));
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = to_wide(DUMMY_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(dummy_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: GetStockObject(BLACK_BRUSH),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);
        let is_unaware = ctx == DPI_AWARENESS_CONTEXT_UNAWARE;
        let x = if large { 1093 } else if is_unaware { 1700 } else { 2600 };
        let y = if large { 292 } else if is_unaware { 400 } else { 600 };
        let w = if large { 1869 } else if is_unaware { 600 } else { 900 };
        let h = if large { 1100 } else if is_unaware { 400 } else { 600 };
        let ex = WS_EX_TOPMOST | if no_activate { WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW } else { 0 };
        let hwnd = CreateWindowExW(
            ex,
            cls.as_ptr(),
            to_wide("SelfTestResizableDummy").as_ptr(),
            WS_POPUP | WS_THICKFRAME | WS_VISIBLE,
            x,
            y,
            w,
            h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        let corner_pref: i32 = DWMWCP_DONOTROUND;
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner_pref as *const _ as *const _, 4);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let _ = writeln!(std::io::stdout(), "HWND=0x{:X}", hwnd as usize);
        let _ = std::io::stdout().flush();

        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(40));
            std::process::exit(0);
        });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DragMode::Move;
        0
    }
}

fn read_screen_rgb(x: i32, y: i32) -> (u8, u8, u8) {
    unsafe {
        let sdc = GetDC(std::ptr::null_mut());
        let mdc = CreateCompatibleDC(sdc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 1,
                biHeight: -1,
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
        let dib = CreateDIBSection(sdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let old = SelectObject(mdc, dib);
        windows_sys::Win32::Graphics::Gdi::BitBlt(mdc, 0, 0, 1, 1, sdc, x, y, SRCCOPY);
        let px = if !bits.is_null() { *(bits as *const u32) } else { 0 };
        SelectObject(mdc, old);
        DeleteObject(dib);
        DeleteDC(mdc);
        ReleaseDC(std::ptr::null_mut(), sdc);
        (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
    }
}
