use crate::ghost_canvas::{GhostOverlayCanvas, CANVAS_CLASS_NAME};
use crate::log::log_line;
use crate::monitor_mapper::{MonitorMapper, ScreenSide, UnifiedRect, SEAM_UNIFIED_X, UNIT_HEIGHT};
use crate::preferences::Preferences;
use crate::safety_guard;
use crate::seam_cursor_hook::{SeamCursorHook, SeamGeometry};
use crate::win::{
    describe_window, fmt_rect, get_class_name, get_window_dpi_awareness, is_window_arranged,
    rect_h, rect_w, DpiAwareness, WM_APP_INVOKE, WM_DPICHANGED,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, VK_ESCAPE, VK_LBUTTON, VK_Q, VK_RBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostThreadMessageW,
    SetWindowPos, TranslateMessage, CHILDID_SELF, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GWL_EXSTYLE, GWL_STYLE, MSG,
    OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_DISPLAYCHANGE, WM_HOTKEY, WM_QUIT, WS_CAPTION, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT, WS_THICKFRAME,
};

const EMERGENCY_HOTKEY_ID: i32 = 0x5201;
const DRAG_TICK_MSG: u32 = WM_APP_INVOKE + 1;
const REFRESH_MSG: u32 = WM_APP_INVOKE + 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMode {
    Undetermined,
    Move,
    Resize,
    Aborted,
    Cancelled,
}

pub struct DragSession {
    pub hwnd: HWND,
    pub awareness: DpiAwareness,
    pub mode: DragMode,
    pub was_zoomed: bool,
    pub had_unsnap_size_change: bool,
    pub consecutive_resize_frames: i32,
    pub started_near_border: bool,
    pub started_snapped: bool,

    pub prev_raw_rect: RECT,
    pub prev_monitor_handle: isize,
    pub initial_monitor_handle: isize,
    pub initial_dpi: u32,
    pub unarranged_during_drag: bool,
    pub touched_top_snap_bar: bool,
    pub prev_cursor_px: POINT,
    pub tracked_cursor_side: ScreenSide,

    pub grab_ratio_x: f64,
    pub grab_ratio_y: f64,
    pub locked_unified_w: f64,
    pub locked_unified_h: f64,
    pub locked_logical_w: f64,
    pub locked_logical_h: f64,
    pub native_size: SIZE,

    pub proxy_active: bool,
    pub last_ghost_rect: UnifiedRect,
    pub last_rendered_ghost_rect: UnifiedRect,
    pub last_rendered_opacity: u8,
    pub last_rendered_raw_size: SIZE,
    pub mouse_released_at: Option<Instant>,
    pub is_simulated_test: bool,
}

#[derive(Debug, Clone)]
pub struct DisplaySummary {
    pub is_dual_monitor: bool,
    pub left_w: i32,
    pub left_h: i32,
    pub right_w: i32,
    pub right_h: i32,
    pub physical_w_mm: i32,
    pub physical_h_mm: i32,
    pub diagonal_inches: f64,
}

impl DisplaySummary {
    fn from_mapper(m: &MonitorMapper) -> Self {
        Self {
            is_dual_monitor: m.is_dual_monitor(),
            left_w: rect_w(&m.left.bounds),
            left_h: rect_h(&m.left.bounds),
            right_w: rect_w(&m.right.bounds),
            right_h: rect_h(&m.right.bounds),
            physical_w_mm: m.physical_width_mm,
            physical_h_mm: m.physical_height_mm,
            diagonal_inches: m.detected_diagonal_inches(),
        }
    }
}

type BoxTask = Box<dyn FnOnce(&mut StaState) + Send>;

pub struct CoordinatorShared {
    pending: Mutex<VecDeque<BoxTask>>,
    displays_changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    display_summary: Mutex<DisplaySummary>,
    ui_thread_id: AtomicU32,
    loop_running: AtomicBool,
    disposed: AtomicBool,
    tick_pending: AtomicBool,
    refresh_pending: AtomicBool,
    hotkey_registered: AtomicBool,
    hooks_installed: AtomicBool,
    self_test: bool,
    trace: bool,
    test_cursor_x: AtomicI32,
    test_cursor_y: AtomicI32,
    input_test_window: AtomicIsize,
    cursor_hook: Mutex<Option<SeamCursorHook>>,
}

pub struct StaState {
    pub mapper: MonitorMapper,
    settings: Preferences,
    paused: bool,
    canvas: GhostOverlayCanvas,
    hook_move_size: HWINEVENTHOOK,
    hook_location: HWINEVENTHOOK,
    hook_destroy: HWINEVENTHOOK,
    timer_stop: Option<Arc<AtomicBool>>,
    timer_thread: Option<JoinHandle<()>>,
    pub session: Option<DragSession>,
    pub shared: Arc<CoordinatorShared>,
}

thread_local! {
    static STA_STATE: RefCell<Option<StaState>> = const { RefCell::new(None) };
}

fn build_geom(m: &MonitorMapper) -> SeamGeometry {
    SeamGeometry {
        is_dual_monitor: m.is_dual_monitor(),
        left_bounds: m.left.bounds,
        right_bounds: m.right.bounds,
        seam_pixel_x: m.seam_pixel_x(),
        right_origin_y: m.right_origin_y,
        unit_height: UNIT_HEIGHT,
    }
}

pub struct DragCoordinator {
    pub shared: Arc<CoordinatorShared>,
    ui_thread: Option<JoinHandle<()>>,
}

impl DragCoordinator {
    pub fn new(initial_mapper: MonitorMapper, trace: bool, self_test: bool) -> Self {
        let summary = DisplaySummary::from_mapper(&initial_mapper);
        let init_geom = build_geom(&initial_mapper);
        let cursor_hook = if self_test {
            None
        } else {
            Some(SeamCursorHook::new(init_geom, false, true))
        };

        let shared = Arc::new(CoordinatorShared {
            pending: Mutex::new(VecDeque::new()),
            displays_changed: Mutex::new(None),
            display_summary: Mutex::new(summary),
            ui_thread_id: AtomicU32::new(0),
            loop_running: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            tick_pending: AtomicBool::new(false),
            refresh_pending: AtomicBool::new(false),
            hotkey_registered: AtomicBool::new(false),
            hooks_installed: AtomicBool::new(false),
            self_test,
            trace,
            test_cursor_x: AtomicI32::new(0),
            test_cursor_y: AtomicI32::new(0),
            input_test_window: AtomicIsize::new(0),
            cursor_hook: Mutex::new(cursor_hook),
        });

        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
        let thread_shared = Arc::clone(&shared);
        let ui_thread = std::thread::Builder::new()
            .name("SeamDrag_Win32Thread".into())
            .spawn(move || ui_loop(initial_mapper, thread_shared, ready_tx))
            .ok();

        let _ = ready_rx.recv();

        let cleanup_shared = Arc::clone(&shared);
        safety_guard::register_cleanup(move || {
            cleanup_shared.shutdown_hook();
        });

        Self { shared, ui_thread }
    }

    pub fn hotkey_registered(&self) -> bool {
        self.shared.hotkey_registered.load(Ordering::Acquire)
    }

    pub fn hooks_installed(&self) -> bool {
        self.shared.hooks_installed.load(Ordering::Acquire)
    }

    pub fn cursor_hook_installed(&self) -> bool {
        self.shared
            .cursor_hook
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|h| h.is_installed()))
            .unwrap_or(false)
    }

    pub fn display_summary(&self) -> DisplaySummary {
        self.shared.display_summary.lock().unwrap().clone()
    }

    pub fn set_displays_changed<F: Fn() + Send + Sync + 'static>(&self, cb: F) {
        if let Ok(mut g) = self.shared.displays_changed.lock() {
            *g = Some(Box::new(cb));
        }
    }

    pub fn clear_displays_changed(&self) {
        if let Ok(mut g) = self.shared.displays_changed.lock() {
            *g = None;
        }
    }

    pub fn set_test_cursor(&self, pt: POINT) {
        self.shared.test_cursor_x.store(pt.x, Ordering::Release);
        self.shared.test_cursor_y.store(pt.y, Ordering::Release);
    }

    pub fn get_test_cursor(&self) -> POINT {
        POINT {
            x: self.shared.test_cursor_x.load(Ordering::Acquire),
            y: self.shared.test_cursor_y.load(Ordering::Acquire),
        }
    }

    pub fn configure(&self, settings: Preferences, paused: bool) {
        self.invoke(move |st| {
            if st.session.is_some() {
                st.abort_current_session("SettingsChanged");
            }
            st.paused = paused;
            st.settings = settings.clone();
            st.mapper.calibrate(&settings);
            let geom = build_geom(&st.mapper);
            st.shared.update_cursor_hook(geom, !paused && settings.smooth_cursor);
            st.shared.set_display_summary(DisplaySummary::from_mapper(&st.mapper));
        });
    }

    pub fn refresh_screens(&self) {
        self.invoke(|st| st.rebuild_displays());
    }

    pub fn invoke<F: FnOnce(&mut StaState) + Send + 'static>(&self, f: F) {
        if self.shared.disposed.load(Ordering::Acquire)
            || !self.shared.loop_running.load(Ordering::Acquire)
        {
            return;
        }
        let tid = self.shared.ui_thread_id.load(Ordering::Acquire);
        if unsafe { GetCurrentThreadId() } == tid {
            STA_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    f(st);
                }
            });
            return;
        }
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        if let Ok(mut q) = self.shared.pending.lock() {
            q.push_back(Box::new(move |st| {
                f(st);
                let _ = tx.send(());
            }));
        }
        if unsafe { PostThreadMessageW(tid, WM_APP_INVOKE, 0, 0) } == 0 {
            return;
        }
        while rx.recv_timeout(Duration::from_millis(50)).is_err() {
            if self.shared.disposed.load(Ordering::Acquire)
                || !self.shared.loop_running.load(Ordering::Acquire)
            {
                return;
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.shared.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        let tid = self.shared.ui_thread_id.load(Ordering::Acquire);
        self.shared.shutdown_hook();
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
        if let Some(h) = self.ui_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DragCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl CoordinatorShared {
    fn update_cursor_hook(&self, geom: SeamGeometry, enabled: bool) {
        if let Ok(g) = self.cursor_hook.lock() {
            if let Some(hook) = g.as_ref() {
                hook.update_config(geom, enabled);
            }
        }
    }

    fn is_cursor_hook_active(&self) -> bool {
        self.cursor_hook
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|h| h.is_active()))
            .unwrap_or(false)
    }

    fn shutdown_hook(&self) {
        if let Ok(mut g) = self.cursor_hook.lock() {
            if let Some(hook) = g.as_mut() {
                hook.shutdown();
            }
        }
    }

    fn set_display_summary(&self, s: DisplaySummary) {
        if let Ok(mut g) = self.display_summary.lock() {
            *g = s;
        }
    }

    pub fn set_test_cursor_stub(&self, x: i32, y: i32) {
        self.test_cursor_x.store(x, Ordering::Release);
        self.test_cursor_y.store(y, Ordering::Release);
    }
}

fn ui_loop(mapper: MonitorMapper, shared: Arc<CoordinatorShared>, ready_tx: mpsc::SyncSender<()>) {
    unsafe {
        let tid = GetCurrentThreadId();
        shared.ui_thread_id.store(tid, Ordering::Release);

        let canvas = GhostOverlayCanvas::new(&mapper, Some(canvas_wnd_proc));
        let hotkey_ok = RegisterHotKey(
            std::ptr::null_mut(),
            EMERGENCY_HOTKEY_ID,
            MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
            VK_Q as u32,
        ) != 0;
        shared.hotkey_registered.store(hotkey_ok, Ordering::Release);

        let hook_flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook_move_size = SetWinEventHook(
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            std::ptr::null_mut(),
            Some(on_win_event),
            0,
            0,
            hook_flags,
        );
        shared.hooks_installed.store(!hook_move_size.is_null(), Ordering::Release);

        STA_STATE.with(|cell| {
            *cell.borrow_mut() = Some(StaState {
                mapper,
                settings: Preferences::default(),
                paused: false,
                canvas,
                hook_move_size,
                hook_location: std::ptr::null_mut(),
                hook_destroy: std::ptr::null_mut(),
                timer_stop: None,
                timer_thread: None,
                session: None,
                shared: Arc::clone(&shared),
            });
        });

        shared.loop_running.store(true, Ordering::Release);
        let _ = ready_tx.send(());

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.hwnd.is_null()
                && msg.message == WM_HOTKEY
                && msg.wParam as i32 == EMERGENCY_HOTKEY_ID
            {
                log_line("[紧急退出] 捕获全局热键 Ctrl+Alt+Shift+Q，正在恢复所有窗口并退出！");
                STA_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.stop_drag_timer();
                        st.canvas.end_session();
                        st.session = None;
                    }
                });
                shared.disposed.store(true, Ordering::Release);
                shared.shutdown_hook();
                safety_guard::restore_all("GlobalHotkey Ctrl+Alt+Shift+Q", false);
                crate::log::shutdown_log();
                std::process::exit(0);
            }
            if msg.hwnd.is_null() && msg.message == REFRESH_MSG {
                STA_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.rebuild_displays();
                    }
                });
                continue;
            }
            if msg.hwnd.is_null() && msg.message == DRAG_TICK_MSG {
                shared.tick_pending.store(false, Ordering::Release);
                STA_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if st.timer_stop.is_some() {
                            st.on_drag_step();
                        }
                    }
                });
                continue;
            }
            if msg.hwnd.is_null() && msg.message == WM_APP_INVOKE {
                loop {
                    let next = shared.pending.lock().ok().and_then(|mut q| q.pop_front());
                    let Some(task) = next else { break };
                    STA_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            task(st);
                        }
                    });
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        shared.loop_running.store(false, Ordering::Release);
        STA_STATE.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.abort_current_session("LoopExit");
                if !st.hook_move_size.is_null() {
                    UnhookWinEvent(st.hook_move_size);
                }
                if shared.hotkey_registered.load(Ordering::Acquire) {
                    UnregisterHotKey(std::ptr::null_mut(), EMERGENCY_HOTKEY_ID);
                }
            }
        });
    }
}

unsafe extern "system" fn canvas_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if msg == WM_DISPLAYCHANGE || msg == WM_DPICHANGED {
        let should_post = STA_STATE.with(|cell| {
            let b = cell.borrow();
            let Some(st) = b.as_ref() else { return false };
            if hwnd == st.canvas.left_hwnd || hwnd == st.canvas.right_hwnd {
                !st.shared.refresh_pending.swap(true, Ordering::AcqRel)
            } else {
                false
            }
        });
        if should_post {
            let tid = STA_STATE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|s| s.shared.ui_thread_id.load(Ordering::Acquire))
                    .unwrap_or(0)
            });
            if tid != 0 {
                PostThreadMessageW(tid, REFRESH_MSG, 0, 0);
            }
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event_type: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if hwnd.is_null() {
        return;
    }
    STA_STATE.with(|cell| {
        let Ok(mut b) = cell.try_borrow_mut() else { return };
        let Some(st) = b.as_mut() else { return };
        if st.paused {
            return;
        }
        if st.shared.self_test {
            let allowed = st.shared.input_test_window.load(Ordering::Acquire) as HWND;
            if hwnd != allowed {
                return;
            }
        }
        match event_type {
            EVENT_SYSTEM_MOVESIZESTART => st.begin_tracking_window(hwnd, false),
            EVENT_OBJECT_LOCATIONCHANGE => {
                if id_object == OBJID_WINDOW
                    && id_child == CHILDID_SELF as i32
                    && st.session.as_ref().map(|s| s.hwnd) == Some(hwnd)
                {
                    st.on_drag_step();
                }
            }
            EVENT_SYSTEM_MOVESIZEEND => {
                if st.session.as_ref().map(|s| s.hwnd) == Some(hwnd) {
                    if (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8000) != 0 {
                        st.abort_current_session("Escape");
                    } else {
                        st.finalize_session("EVENT_SYSTEM_MOVESIZEEND");
                    }
                }
            }
            EVENT_OBJECT_DESTROY => {
                if id_object == OBJID_WINDOW
                    && id_child == CHILDID_SELF as i32
                    && st.session.as_ref().map(|s| s.hwnd) == Some(hwnd)
                {
                    st.abort_current_session("WindowDestroyed");
                }
            }
            _ => {}
        }
    });
}

impl StaState {
    fn rebuild_displays(&mut self) {
        self.abort_current_session("DisplayChange");
        if self.mapper.refresh() {
            self.canvas.rebuild_canvases(&self.mapper);
        }
        let geom = build_geom(&self.mapper);
        self.shared
            .update_cursor_hook(geom, !self.paused && self.settings.smooth_cursor);
        self.shared
            .set_display_summary(DisplaySummary::from_mapper(&self.mapper));
        self.shared.refresh_pending.store(false, Ordering::Release);
        if let Ok(g) = self.shared.displays_changed.lock() {
            if let Some(cb) = g.as_ref() {
                cb();
            }
        }
    }

    pub fn begin_tracking_window(&mut self, hwnd: HWND, simulated_test: bool) {
        if self.session.is_some() {
            self.finalize_session("NewDragSupersedingOld");
        }
        if self.paused || !self.mapper.is_dual_monitor() || !self.is_eligible_window(hwnd) {
            return;
        }
        unsafe {
            let mut raw_rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut raw_rect) == 0
                || rect_w(&raw_rect) <= 0
                || rect_h(&raw_rect) <= 0
            {
                return;
            }
            let vis_rect = get_visible_rect(hwnd, raw_rect);
            let mut cursor_px = POINT {
                x: self.shared.test_cursor_x.load(Ordering::Acquire),
                y: self.shared.test_cursor_y.load(Ordering::Acquire),
            };
            if !simulated_test {
                if GetCursorPos(&mut cursor_px) == 0 {
                    return;
                }
                let down = (GetAsyncKeyState(VK_LBUTTON as i32)
                    | GetAsyncKeyState(VK_RBUTTON as i32)) as u16
                    & 0x8000;
                if down == 0 {
                    return;
                }
            }
            let was_zoomed = IsZoomed(hwnd) != 0;
            let arranged = is_window_arranged(hwnd);
            let work = self.mapper.find_monitor_for_window(hwnd).work_area;
            let near_border = !was_zoomed && is_point_near_resize_border(cursor_px, vis_rect, 10);
            let init_mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) as isize;
            let started_snapped = arranged
                || (((vis_rect.top - work.top).abs() <= 16
                    || (vis_rect.bottom - work.bottom).abs() <= 16)
                    && ((vis_rect.left - work.left).abs() <= 16
                        || (vis_rect.right - work.right).abs() <= 16
                        || (rect_h(&vis_rect) - rect_h(&work)).abs() <= 16));
            let side = self.mapper.get_side_for_pixel_x(cursor_px.x);

            let mut session = DragSession {
                hwnd,
                awareness: get_window_dpi_awareness(hwnd),
                mode: DragMode::Undetermined,
                was_zoomed,
                had_unsnap_size_change: false,
                consecutive_resize_frames: 0,
                started_near_border: near_border,
                started_snapped,
                prev_raw_rect: raw_rect,
                prev_monitor_handle: init_mon,
                initial_monitor_handle: init_mon,
                initial_dpi: GetDpiForWindow(hwnd),
                unarranged_during_drag: !arranged,
                touched_top_snap_bar: false,
                prev_cursor_px: cursor_px,
                tracked_cursor_side: side,
                grab_ratio_x: 0.5,
                grab_ratio_y: 0.05,
                locked_unified_w: 0.0,
                locked_unified_h: 0.0,
                locked_logical_w: 0.0,
                locked_logical_h: 0.0,
                native_size: SIZE { cx: 0, cy: 0 },
                proxy_active: false,
                last_ghost_rect: UnifiedRect::default(),
                last_rendered_ghost_rect: UnifiedRect::default(),
                last_rendered_opacity: 255,
                last_rendered_raw_size: SIZE { cx: 0, cy: 0 },
                mouse_released_at: None,
                is_simulated_test: simulated_test,
            };

            if !was_zoomed {
                self.capture_anchor(&mut session, vis_rect, cursor_px);
                if simulated_test {
                    session.mode = DragMode::Move;
                }
            }
            self.session = Some(session);

            if !simulated_test {
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, &mut pid);
                if pid != 0 {
                    self.hook_location = SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        std::ptr::null_mut(),
                        Some(on_win_event),
                        pid,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    );
                    self.hook_destroy = SetWinEventHook(
                        EVENT_OBJECT_DESTROY,
                        EVENT_OBJECT_DESTROY,
                        std::ptr::null_mut(),
                        Some(on_win_event),
                        pid,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    );
                }
                self.start_drag_timer();
            }
        }
    }

    fn capture_anchor(&self, session: &mut DragSession, vis_rect: RECT, cursor_px: POINT) {
        let src_mon = self.mapper.find_monitor_for_window(session.hwnd);
        if self.shared.trace {
            log_line(format!(
                "[锚点] {} {} cursor={},{} unsnap={}",
                src_mon.device_name,
                fmt_rect(&vis_rect),
                cursor_px.x,
                cursor_px.y,
                session.had_unsnap_size_change
            ));
        }
        unsafe {
            if matches!(session.awareness, DpiAwareness::System | DpiAwareness::Unaware) {
                let dpi = GetDpiForWindow(session.hwnd);
                let mut raw: RECT = std::mem::zeroed();
                if dpi > 0 && src_mon.dpi_x > 0 && src_mon.dpi_y > 0 && GetWindowRect(session.hwnd, &mut raw) != 0 {
                    session.native_size = SIZE {
                        cx: (rect_w(&raw) as f64 * dpi as f64 / src_mon.dpi_x as f64).round() as i32,
                        cy: (rect_h(&raw) as f64 * dpi as f64 / src_mon.dpi_y as f64).round() as i32,
                    };
                }
            }
            let (uw, uh) = self.mapper.window_size_to_unified(&vis_rect, src_mon);
            session.locked_unified_w = uw.max(60.0);
            session.locked_unified_h = uh.max(40.0);
            let win_dpi = GetDpiForWindow(session.hwnd);
            if win_dpi > 0 {
                session.locked_logical_w = rect_w(&vis_rect) as f64 * 96.0 / win_dpi as f64;
                session.locked_logical_h = rect_h(&vis_rect) as f64 * 96.0 / win_dpi as f64;
            }
        }
        session.grab_ratio_x = if rect_w(&vis_rect) > 0 {
            ((cursor_px.x - vis_rect.left) as f64 / rect_w(&vis_rect) as f64).clamp(0.0, 1.0)
        } else {
            0.5
        };
        session.grab_ratio_y = if rect_h(&vis_rect) > 0 {
            ((cursor_px.y - vis_rect.top) as f64 / rect_h(&vis_rect) as f64).clamp(0.0, 1.0)
        } else {
            0.05
        };
    }

    pub fn on_drag_step(&mut self) {
        let Some(mut s) = self.session.take() else { return };
        let keep = self.on_drag_step_inner(&mut s);
        if keep {
            self.session = Some(s);
        }
    }

    fn on_drag_step_inner(&mut self, s: &mut DragSession) -> bool {
        unsafe {
            if IsWindow(s.hwnd) == 0 || IsWindowVisible(s.hwnd) == 0 {
                self.session = Some(std::mem::replace(s, dummy_session()));
                self.abort_current_session("WindowHiddenOrInvalid");
                return false;
            }
            if !is_window_arranged(s.hwnd) {
                s.unarranged_during_drag = true;
            }

            if !s.is_simulated_test && (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8000) != 0 {
                if s.proxy_active {
                    self.canvas.end_session();
                    safety_guard::restore_window(s.hwnd, false);
                    s.proxy_active = false;
                    log_line("[取消拖动] 检测到 Esc，已恢复真实窗口并交还系统复位。");
                }
                s.mode = DragMode::Cancelled;
                return true;
            }

            if !s.is_simulated_test {
                let mouse_down = ((GetAsyncKeyState(VK_LBUTTON as i32)
                    | GetAsyncKeyState(VK_RBUTTON as i32)) as u16
                    & 0x8000)
                    != 0;
                if !mouse_down {
                    if let Some(t0) = s.mouse_released_at {
                        if t0.elapsed() >= Duration::from_millis(90) {
                            self.session = Some(std::mem::replace(s, dummy_session()));
                            self.finalize_session("MouseUpWatchdog");
                            return false;
                        }
                    } else {
                        s.mouse_released_at = Some(Instant::now());
                    }
                } else {
                    s.mouse_released_at = None;
                }
            }

            if matches!(s.mode, DragMode::Resize | DragMode::Aborted | DragMode::Cancelled) {
                return true;
            }

            if IsZoomed(s.hwnd) != 0 {
                s.was_zoomed = true;
                return true;
            }

            let mut cur_raw: RECT = std::mem::zeroed();
            if GetWindowRect(s.hwnd, &mut cur_raw) == 0 || IsIconic(s.hwnd) != 0 {
                self.session = Some(std::mem::replace(s, dummy_session()));
                self.abort_current_session("WindowUnavailable");
                return false;
            }
            let mut cur_vis: RECT = std::mem::zeroed();
            if !s.proxy_active || s.was_zoomed {
                cur_vis = get_visible_rect(s.hwnd, cur_raw);
            }
            let mut cur_cursor = POINT {
                x: self.shared.test_cursor_x.load(Ordering::Acquire),
                y: self.shared.test_cursor_y.load(Ordering::Acquire),
            };
            if !s.is_simulated_test && GetCursorPos(&mut cur_cursor) == 0 {
                return true;
            }

            if s.was_zoomed {
                s.was_zoomed = false;
                s.prev_raw_rect = cur_raw;
                s.prev_monitor_handle = MonitorFromWindow(s.hwnd, MONITOR_DEFAULTTONEAREST) as isize;
                self.capture_anchor(s, cur_vis, cur_cursor);
                s.mode = DragMode::Move;
            }

            if !s.proxy_active && !s.is_simulated_test {
                let dl = cur_raw.left - s.prev_raw_rect.left;
                let dt = cur_raw.top - s.prev_raw_rect.top;
                let dr = cur_raw.right - s.prev_raw_rect.right;
                let db = cur_raw.bottom - s.prev_raw_rect.bottom;
                let dw = rect_w(&cur_raw) - rect_w(&s.prev_raw_rect);
                let dh = rect_h(&cur_raw) - rect_h(&s.prev_raw_rect);
                let cur_mon = MonitorFromWindow(s.hwnd, MONITOR_DEFAULTTONEAREST) as isize;
                let same_mon = cur_mon == s.prev_monitor_handle;

                if dl != 0 || dt != 0 || dr != 0 || db != 0 {
                    if dw == 0 && dh == 0 {
                        if s.had_unsnap_size_change {
                            if s.started_snapped
                                || (cur_mon == s.initial_monitor_handle
                                    && GetDpiForWindow(s.hwnd) == s.initial_dpi)
                            {
                                self.capture_anchor(s, cur_vis, cur_cursor);
                            }
                            s.had_unsnap_size_change = false;
                        }
                        s.mode = DragMode::Move;
                        s.consecutive_resize_frames = 0;
                    } else if same_mon {
                        let anchored = (dl == 0 || dr == 0) && (dt == 0 || db == 0);
                        if anchored {
                            s.consecutive_resize_frames += 1;
                            if s.started_near_border || s.consecutive_resize_frames >= 2 {
                                s.mode = DragMode::Resize;
                                return true;
                            }
                        } else {
                            s.had_unsnap_size_change = true;
                        }
                    }
                    s.prev_raw_rect = cur_raw;
                    s.prev_monitor_handle = cur_mon;
                }
            }

            if s.mode != DragMode::Move {
                return true;
            }

            let raw_cursor = cur_cursor;
            let pre_side = self.mapper.get_side_for_pixel_x(cur_cursor.x);
            let crossed = pre_side != s.tracked_cursor_side;
            let hook_active = !s.is_simulated_test && self.shared.is_cursor_hook_active();
            if hook_active {
                s.tracked_cursor_side = pre_side;
            } else if crossed || cur_cursor.x == self.mapper.seam_pixel_x() - 1 {
                let (mapped, _) = self.mapper.warp_cursor_across_seam_if_needed(
                    cur_cursor,
                    s.prev_cursor_px,
                    &mut s.tracked_cursor_side,
                    s.is_simulated_test,
                );
                cur_cursor = mapped;
                if s.is_simulated_test {
                    self.shared.test_cursor_x.store(cur_cursor.x, Ordering::Release);
                    self.shared.test_cursor_y.store(cur_cursor.y, Ordering::Release);
                }
            }
            s.prev_cursor_px = cur_cursor;

            let (ucx, ucy) = self.mapper.cursor_pixel_to_unified(cur_cursor, s.tracked_cursor_side);
            let mut ghost = UnifiedRect {
                left: ucx - s.grab_ratio_x * s.locked_unified_w,
                top: ucy - s.grab_ratio_y * s.locked_unified_h,
                width: s.locked_unified_w,
                height: s.locked_unified_h,
            };
            s.last_ghost_rect = ghost;
            if self.shared.trace {
                log_line(format!(
                    "[帧] {} 鼠标=({},{})->({},{}) 替身=({:.2},{:.2}) {:.2}x{:.2} 真窗={}",
                    s.awareness.as_str(),
                    raw_cursor.x,
                    raw_cursor.y,
                    cur_cursor.x,
                    cur_cursor.y,
                    ghost.left,
                    ghost.top,
                    ghost.width,
                    ghost.height,
                    fmt_rect(&cur_raw)
                ));
            }

            if !s.proxy_active {
                if !crossed && !self.mapper.touches_seam(ghost, 8.0) {
                    return true;
                }
                if !self.canvas.begin_session(s.hwnd, cur_raw, cur_vis) {
                    s.mode = DragMode::Aborted;
                    return true;
                }
                if !self.render_ghost_frame(s, ghost, cur_raw, 255) || DwmFlush() != 0 {
                    self.session = Some(std::mem::replace(s, dummy_session()));
                    self.abort_current_session("DwmUnavailable");
                    return false;
                }
                if let Err(reason) = safety_guard::try_hide_window_for_proxy(s.hwnd) {
                    self.canvas.end_session();
                    s.mode = DragMode::Aborted;
                    log_line(format!("[跳过接管] {} -> {}", describe_window(s.hwnd), reason));
                    return true;
                }
                s.proxy_active = true;
                log_line(format!(
                    "[跨缝接管] {} | 锁定物理尺寸={:.0}x{:.0}",
                    describe_window(s.hwnd),
                    s.locked_unified_w,
                    s.locked_unified_h
                ));
                return true;
            }

            let in_snap_zone = !s.is_simulated_test
                && !self.mapper.touches_seam(ghost, 2.0)
                && self.is_in_snap_trigger_zone(s, cur_cursor);
            if s.awareness == DpiAwareness::PerMonitor && !in_snap_zone && !is_window_arranged(s.hwnd) {
                let live_mon = self.mapper.find_monitor_for_window(s.hwnd);
                let live_dpi = GetDpiForWindow(s.hwnd);
                if live_dpi == live_mon.dpi_x
                    && live_dpi > 0
                    && cur_raw.left >= live_mon.bounds.left
                    && cur_raw.right <= live_mon.bounds.right
                {
                    let live_vis = get_visible_rect(s.hwnd, cur_raw);
                    let log_w = rect_w(&live_vis) as f64 * 96.0 / live_dpi as f64;
                    let log_h = rect_h(&live_vis) as f64 * 96.0 / live_dpi as f64;
                    if s.locked_logical_w > 0.0
                        && ((log_w - s.locked_logical_w).abs() > (s.locked_logical_w * 0.15).max(36.0)
                            || (log_h - s.locked_logical_h).abs() > (s.locked_logical_h * 0.15).max(36.0))
                    {
                        s.locked_logical_w = log_w;
                        s.locked_logical_h = log_h;
                        let (uw, uh) = self.mapper.window_size_to_unified(&live_vis, live_mon);
                        s.locked_unified_w = uw;
                        s.locked_unified_h = uh;
                        ghost = UnifiedRect {
                            left: ucx - s.grab_ratio_x * s.locked_unified_w,
                            top: ucy - s.grab_ratio_y * s.locked_unified_h,
                            width: s.locked_unified_w,
                            height: s.locked_unified_h,
                        };
                        s.last_ghost_rect = ghost;
                    }
                }
            }

            let opacity = if in_snap_zone { 105 } else { 255 };
            let cur_size = SIZE { cx: rect_w(&cur_raw), cy: rect_h(&cur_raw) };
            if ghost != s.last_rendered_ghost_rect
                || opacity != s.last_rendered_opacity
                || cur_size.cx != s.last_rendered_raw_size.cx
                || cur_size.cy != s.last_rendered_raw_size.cy
            {
                if !self.render_ghost_frame(s, ghost, cur_raw, opacity) {
                    self.session = Some(std::mem::replace(s, dummy_session()));
                    self.abort_current_session("DwmUpdateFailed");
                    return false;
                }
            }
            true
        }
    }

    fn is_in_snap_trigger_zone(&self, s: &mut DragSession, pt: POINT) -> bool {
        let mon = if s.tracked_cursor_side == ScreenSide::Left {
            &self.mapper.left
        } else {
            &self.mapper.right
        };
        let at_top = pt.y <= mon.bounds.top + 12;
        let at_outer_x = (s.tracked_cursor_side == ScreenSide::Left && pt.x <= self.mapper.left.bounds.left + 12)
            || (s.tracked_cursor_side == ScreenSide::Right && pt.x >= self.mapper.right.bounds.right - 12);
        let center_x = (mon.bounds.left + mon.bounds.right) / 2;
        let half_bar_w = (240.0 * mon.scale()).round() as i32;
        let flyout_h = (175.0 * mon.scale()).round() as i32;
        if at_top && (pt.x - center_x).abs() <= half_bar_w {
            s.touched_top_snap_bar = true;
        } else if pt.y > mon.bounds.top + flyout_h || (pt.x - center_x).abs() > (half_bar_w as f64 * 1.4) as i32 {
            s.touched_top_snap_bar = false;
        }
        at_top || at_outer_x || s.touched_top_snap_bar
    }

    fn render_ghost_frame(&mut self, s: &mut DragSession, ghost: UnifiedRect, cur_raw: RECT, opacity: u8) -> bool {
        let slices = self.mapper.compute_monitor_slices(ghost);
        if !self.canvas.update_slices(&slices, opacity) {
            return false;
        }
        s.last_rendered_ghost_rect = ghost;
        s.last_rendered_opacity = opacity;
        s.last_rendered_raw_size = SIZE { cx: rect_w(&cur_raw), cy: rect_h(&cur_raw) };
        true
    }

    pub fn finalize_session(&mut self, trigger: &str) {
        self.stop_drag_timer();
        let Some(mut s) = self.session.take() else { return };
        if !s.proxy_active {
            return;
        }
        unsafe {
            if IsWindow(s.hwnd) != 0 && IsWindowVisible(s.hwnd) != 0 {
                if IsZoomed(s.hwnd) == 0 && IsIconic(s.hwnd) == 0 {
                    self.apply_precision_landing(&s);
                    self.align_ghost_for_handoff(&mut s);
                }
                safety_guard::restore_window(s.hwnd, false);
                let _ = DwmFlush();
            }
            self.canvas.end_session();
            safety_guard::restore_window(s.hwnd, false);

            if IsWindow(s.hwnd) != 0 {
                let mut raw_final: RECT = std::mem::zeroed();
                GetWindowRect(s.hwnd, &mut raw_final);
                let vis_final = get_visible_rect(s.hwnd, raw_final);
                let final_mon = self.mapper.find_monitor_for_window(s.hwnd);
                log_line(format!(
                    "[无缝落位] -> {} ({:.0}%) | 可见矩形={} | 触发={}",
                    final_mon.device_name,
                    final_mon.scale() * 100.0,
                    fmt_rect(&vis_final),
                    trigger
                ));
            }
        }
    }

    fn align_ghost_for_handoff(&mut self, s: &mut DragSession) {
        let ghost = s.last_ghost_rect;
        if ghost.left >= self.mapper.right_origin_x || ghost.right() <= SEAM_UNIFIED_X {
            return;
        }
        let mut raw: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(s.hwnd, &mut raw) } == 0 {
            return;
        }
        let (target_bounds, target_dpi, side, expected) = {
            let (t, side, exp) = self.mapper.compute_landing_visible_rect(ghost);
            (t.clone(), t.dpi_x, side, exp)
        };
        let _ = target_dpi;
        let actual = get_visible_rect(s.hwnd, raw);
        if (actual.left - expected.left).abs() > 12
            || (actual.top - expected.top).abs() > 12
            || (rect_w(&actual) - rect_w(&expected)).abs() > 12
            || (rect_h(&actual) - rect_h(&expected)).abs() > 12
        {
            return;
        }
        let (x, y) = self.mapper.cursor_pixel_to_unified(POINT { x: actual.left, y: actual.top }, side);
        let (w, h) = self.mapper.window_size_to_unified(&actual, &target_bounds);
        let end = UnifiedRect { left: x, top: y, width: w, height: h };
        unsafe {
            if self.settings.animate
                && (x - ghost.left).abs() > 40.0
                && !s.is_simulated_test
                && (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) == 0
            {
                let started = Instant::now();
                for frac in [0.50, 0.85] {
                    let step = UnifiedRect {
                        left: ghost.left + (x - ghost.left) * frac,
                        ..ghost
                    };
                    self.render_ghost_frame(s, step, raw, 255);
                    if DwmFlush() != 0
                        || started.elapsed() >= Duration::from_millis(15)
                        || (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0
                    {
                        break;
                    }
                }
            }
        }
        self.render_ghost_frame(s, end, raw, 255);
    }

    fn apply_precision_landing(&self, s: &DragSession) {
        let (target_mon, target_side, target_vis) = self.mapper.compute_landing_visible_rect(s.last_ghost_rect);
        let mut raw_before: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(s.hwnd, &mut raw_before) } == 0 {
            return;
        }
        let vis_before = get_visible_rect(s.hwnd, raw_before);

        if s.unarranged_during_drag && is_window_arranged(s.hwnd) {
            log_line(format!("[保留贴靠] IsWindowArranged {}", describe_window(s.hwnd)));
            return;
        }
        let cursor_at_snap_edge = s.prev_cursor_px.x <= self.mapper.left.bounds.left + 8
            || s.prev_cursor_px.x >= self.mapper.right.bounds.right - 8
            || s.prev_cursor_px.y <= target_mon.bounds.top + 8;
        let actual_mon = self.mapper.find_monitor_for_window(s.hwnd);
        let work = actual_mon.work_area;
        let full_work_h = (vis_before.top - work.top).abs() <= 12 && (vis_before.bottom - work.bottom).abs() <= 12;
        let corner_or_half = ((vis_before.top - work.top).abs() <= 12 || (vis_before.bottom - work.bottom).abs() <= 12)
            && ((vis_before.left - work.left).abs() <= 12 || (vis_before.right - work.right).abs() <= 12)
            && ((rect_h(&vis_before) - rect_h(&work) / 2).abs() <= 20 || (rect_w(&vis_before) - rect_w(&work)).abs() <= 20);
        let (sx, sy) = if actual_mon.handle == self.mapper.left.handle {
            (self.mapper.left_scale_x(), self.mapper.left_scale_y())
        } else {
            (self.mapper.right_scale_x(), self.mapper.right_scale_y())
        };
        let exp_w = s.locked_unified_w * sx;
        let exp_h = s.locked_unified_h * sy;
        let size_changed_by_snap = (rect_w(&vis_before) as f64 - exp_w).abs() > 36.0
            || (rect_h(&vis_before) as f64 - exp_h).abs() > 36.0;
        let cursor_near_snap = s.prev_cursor_px.x <= self.mapper.left.bounds.left + 16
            || s.prev_cursor_px.x >= self.mapper.right.bounds.right - 16
            || s.prev_cursor_px.y <= actual_mon.bounds.top + (180.0 * actual_mon.scale()).round() as i32
            || (s.prev_cursor_px.x - self.mapper.seam_pixel_x()).abs() <= 16;
        if (full_work_h || corner_or_half) && size_changed_by_snap && cursor_near_snap {
            log_line(format!("[保留贴靠] {} | {}", describe_window(s.hwnd), fmt_rect(&vis_before)));
            return;
        }

        unsafe {
            if s.awareness != DpiAwareness::PerMonitor {
                let dpi = GetDpiForWindow(s.hwnd);
                if dpi == 0 || target_mon.dpi_x == 0 || target_mon.dpi_y == 0 {
                    return;
                }
                let src = self.mapper.find_monitor_for_window(s.hwnd);
                let inset_x = (vis_before.left - raw_before.left).clamp(0, 24) as f64 / src.scale();
                let inset_y = (vis_before.top - raw_before.top).clamp(0, 24) as f64 / src.scale();
                let x = ((target_vis.left as f64 / target_mon.dpi_x as f64 - inset_x / 96.0) * dpi as f64).round() as i32;
                let y = ((target_vis.top as f64 / target_mon.dpi_y as f64 - inset_y / 96.0) * dpi as f64).round() as i32;
                let prev_ctx = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(s.hwnd));
                if prev_ctx.is_null() {
                    return;
                }
                let ok = SetWindowPos(s.hwnd, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                if ok == 0 {
                    log_line(format!("[落位失败] {}", s.awareness.as_str()));
                } else {
                    let locked = s.native_size;
                    let resizable = (GetWindowLongPtrW(s.hwnd, GWL_STYLE) & WS_THICKFRAME as isize) != 0;
                    if !cursor_at_snap_edge && locked.cx > 0 && locked.cy > 0 && IsZoomed(s.hwnd) == 0 && resizable {
                        let mut actual: RECT = std::mem::zeroed();
                        if GetWindowRect(s.hwnd, &mut actual) != 0
                            && ((rect_w(&actual) - locked.cx).abs() > 3 || (rect_h(&actual) - locked.cy).abs() > 3)
                        {
                            log_line(format!(
                                "[还原异常尺寸] {}x{} -> {}x{}",
                                rect_w(&actual),
                                rect_h(&actual),
                                locked.cx,
                                locked.cy
                            ));
                            SetWindowPos(
                                s.hwnd,
                                std::ptr::null_mut(),
                                x,
                                y,
                                locked.cx,
                                locked.cy,
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                    }
                }
                SetThreadDpiAwarenessContext(prev_ctx);
                return;
            }

            let prev_mon = MonitorFromWindow(s.hwnd, MONITOR_DEFAULTTONEAREST) as isize;
            let max_x = target_mon.bounds.left.max(target_mon.bounds.right - rect_w(&raw_before).min(rect_w(&target_mon.bounds)));
            let max_y = target_mon.bounds.top.max(target_mon.bounds.bottom - rect_h(&raw_before).min(rect_h(&target_mon.bounds)));
            let step1_x = target_vis.left.clamp(target_mon.bounds.left, max_x);
            let step1_y = target_vis.top.clamp(target_mon.bounds.top, max_y);
            SetWindowPos(s.hwnd, std::ptr::null_mut(), step1_x, step1_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);

            if prev_mon != target_mon.handle || GetDpiForWindow(s.hwnd) != target_mon.dpi_x {
                let _ = DwmFlush();
            }

            let mut raw_after: RECT = std::mem::zeroed();
            GetWindowRect(s.hwnd, &mut raw_after);
            let vis_after = get_visible_rect(s.hwnd, raw_after);
            let raw_diff_w = rect_w(&raw_after) - rect_w(&vis_after);
            let raw_diff_h = rect_h(&raw_after) - rect_h(&vis_after);
            let (inset_l, inset_t, extra_w, extra_h) = if (0..=48).contains(&raw_diff_w) && (0..=32).contains(&raw_diff_h) {
                (
                    (vis_after.left - raw_after.left).clamp(0, 24),
                    (vis_after.top - raw_after.top).clamp(0, 24),
                    raw_diff_w,
                    raw_diff_h,
                )
            } else {
                let b = (7.0 * target_mon.scale()).round() as i32;
                (b, 0, b * 2, b)
            };

            let final_x = target_vis.left - inset_l;
            let final_y = target_vis.top - inset_t;
            let final_w = (rect_w(&target_vis) + extra_w).max(80);
            let final_h = (rect_h(&target_vis) + extra_h).max(50);

            let resizable = (GetWindowLongPtrW(s.hwnd, GWL_STYLE) & WS_THICKFRAME as isize) != 0;
            if resizable {
                SetWindowPos(s.hwnd, std::ptr::null_mut(), final_x, final_y, final_w, final_h, SWP_NOZORDER | SWP_NOACTIVATE);
                if self.mapper.is_dual_monitor() {
                    let mut raw_post: RECT = std::mem::zeroed();
                    if GetWindowRect(s.hwnd, &mut raw_post) != 0 {
                        let vis_post = get_visible_rect(s.hwnd, raw_post);
                        if target_side == ScreenSide::Left && vis_post.right > self.mapper.left.bounds.right {
                            let cl = self.mapper.left.bounds.left.max(self.mapper.left.bounds.right - rect_w(&vis_post))
                                - (vis_post.left - raw_post.left);
                            SetWindowPos(s.hwnd, std::ptr::null_mut(), cl, raw_post.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                        } else if target_side == ScreenSide::Right && vis_post.left < self.mapper.right.bounds.left {
                            let cl = self.mapper.right.bounds.left - (vis_post.left - raw_post.left);
                            SetWindowPos(s.hwnd, std::ptr::null_mut(), cl, raw_post.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                        }
                    }
                }
            } else {
                SetWindowPos(s.hwnd, std::ptr::null_mut(), final_x, final_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    pub fn abort_current_session(&mut self, _reason: &str) {
        self.stop_drag_timer();
        let s = self.session.take();
        self.canvas.end_session();
        if let Some(session) = s {
            safety_guard::restore_window(session.hwnd, false);
        }
    }

    fn start_drag_timer(&mut self) {
        if self.timer_stop.is_some() || self.canvas.left_hwnd.is_null() {
            return;
        }
        unsafe { timeBeginPeriod(1) };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let shared = Arc::clone(&self.shared);
        let handle = std::thread::Builder::new()
            .name("SeamDrag_DragTick".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(4));
                    if stop_clone.load(Ordering::Acquire) {
                        break;
                    }
                    if !shared.tick_pending.swap(true, Ordering::AcqRel) {
                        let tid = shared.ui_thread_id.load(Ordering::Acquire);
                        if unsafe { PostThreadMessageW(tid, DRAG_TICK_MSG, 0, 0) } == 0 {
                            shared.tick_pending.store(false, Ordering::Release);
                        }
                    }
                }
            })
            .ok();
        self.timer_stop = Some(stop);
        self.timer_thread = handle;
    }

    fn stop_drag_timer(&mut self) {
        unsafe {
            if !self.hook_location.is_null() {
                UnhookWinEvent(self.hook_location);
                self.hook_location = std::ptr::null_mut();
            }
            if !self.hook_destroy.is_null() {
                UnhookWinEvent(self.hook_destroy);
                self.hook_destroy = std::ptr::null_mut();
            }
        }
        if let Some(stop) = self.timer_stop.take() {
            stop.store(true, Ordering::Release);
            if let Some(h) = self.timer_thread.take() {
                let _ = h.join();
            }
            unsafe { timeEndPeriod(1) };
        }
    }

    fn is_eligible_window(&self, hwnd: HWND) -> bool {
        unsafe {
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return false;
            }
            let mut cloaked: i32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut _ as *mut _,
                std::mem::size_of::<i32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return false;
            }
            if hwnd == self.canvas.left_hwnd || hwnd == self.canvas.right_hwnd {
                return false;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() {
                return false;
            }
            if !self.settings.excluded.is_empty() {
                let Some(name) = get_process_stem(pid) else { return false };
                if self.settings.excluded.iter().any(|ex| ex.eq_ignore_ascii_case(&name)) {
                    return false;
                }
            }
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            if (style & WS_CHILD as isize) != 0 {
                return false;
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (ex_style & (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) as isize) != 0 {
                return false;
            }
            let cls = get_class_name(hwnd);
            if matches!(
                cls.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "XamlExplorerHostIslandWindow"
                    | "TopLevelWindowForOverflowXamlIsland"
                    | "Windows.UI.Core.CoreWindow"
                    | "MultitaskingViewFrame"
                    | "ForegroundStaging"
                    | CANVAS_CLASS_NAME
            ) {
                return false;
            }
            if IsZoomed(hwnd) == 0 && (style & WS_CAPTION as isize) == 0 {
                let mut wr: RECT = std::mem::zeroed();
                if GetWindowRect(hwnd, &mut wr) != 0 {
                    let mon = self.mapper.find_monitor_for_window(hwnd);
                    if wr.left <= mon.bounds.left
                        && wr.top <= mon.bounds.top
                        && wr.right >= mon.bounds.right
                        && wr.bottom >= mon.bounds.bottom
                    {
                        return false;
                    }
                }
            }
            true
        }
    }
}

fn get_process_stem(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(h);
        if ok == 0 || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let file = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        let stem = if file.len() >= 4 && file[file.len() - 4..].eq_ignore_ascii_case(".exe") {
            &file[..file.len() - 4]
        } else {
            file
        };
        Some(stem.to_string())
    }
}

fn dummy_session() -> DragSession {
    let z: RECT = unsafe { std::mem::zeroed() };
    DragSession {
        hwnd: std::ptr::null_mut(),
        awareness: DpiAwareness::Invalid,
        mode: DragMode::Aborted,
        was_zoomed: false,
        had_unsnap_size_change: false,
        consecutive_resize_frames: 0,
        started_near_border: false,
        started_snapped: false,
        prev_raw_rect: z,
        prev_monitor_handle: 0,
        initial_monitor_handle: 0,
        initial_dpi: 96,
        unarranged_during_drag: false,
        touched_top_snap_bar: false,
        prev_cursor_px: POINT { x: 0, y: 0 },
        tracked_cursor_side: ScreenSide::Left,
        grab_ratio_x: 0.5,
        grab_ratio_y: 0.05,
        locked_unified_w: 0.0,
        locked_unified_h: 0.0,
        locked_logical_w: 0.0,
        locked_logical_h: 0.0,
        native_size: SIZE { cx: 0, cy: 0 },
        proxy_active: false,
        last_ghost_rect: UnifiedRect::default(),
        last_rendered_ghost_rect: UnifiedRect::default(),
        last_rendered_opacity: 255,
        last_rendered_raw_size: SIZE { cx: 0, cy: 0 },
        mouse_released_at: None,
        is_simulated_test: false,
    }
}

fn is_point_near_resize_border(pt: POINT, vis: RECT, margin: i32) -> bool {
    (pt.x - vis.left).abs() <= margin
        || (pt.x - vis.right).abs() <= margin
        || (pt.y - vis.bottom).abs() <= margin
        || (pt.y - vis.top).abs() <= 5
}

pub fn get_visible_rect(hwnd: HWND, fallback: RECT) -> RECT {
    let mut vis: RECT = unsafe { std::mem::zeroed() };
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut vis as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr == 0 { vis } else { fallback }
}
