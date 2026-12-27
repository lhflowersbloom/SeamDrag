use crate::monitor_mapper::ScreenSide;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetClipCursor, GetMessageW, PostThreadMessageW,
    SetCursorPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, MSG, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT,
};

#[derive(Clone, Copy)]
pub struct SeamGeometry {
    pub is_dual_monitor: bool,
    pub left_bounds: RECT,
    pub right_bounds: RECT,
    pub seam_pixel_x: i32,
    pub right_origin_y: f64,
    pub unit_height: f64,
}

struct TrackingState {
    has_prev: bool,
    prev_pt: POINT,
    prev_side: ScreenSide,
}

struct HookInner {
    geometry: Mutex<SeamGeometry>,
    tracking: Mutex<TrackingState>,
    enabled: AtomicBool,
    reset_tracking: AtomicBool,
    hook_handle: AtomicIsize,
    hook_thread_id: AtomicU32,
}

static ACTIVE_HOOK: OnceLock<Mutex<Option<Arc<HookInner>>>> = OnceLock::new();

fn active_slot() -> &'static Mutex<Option<Arc<HookInner>>> {
    ACTIVE_HOOK.get_or_init(|| Mutex::new(None))
}

pub struct SeamCursorHook {
    inner: Arc<HookInner>,
    thread: Option<JoinHandle<()>>,
    disposed: bool,
}

impl SeamCursorHook {
    pub fn new(initial_geometry: SeamGeometry, enabled: bool, install_os_hook: bool) -> Self {
        let inner = Arc::new(HookInner {
            geometry: Mutex::new(initial_geometry),
            tracking: Mutex::new(TrackingState {
                has_prev: false,
                prev_pt: POINT { x: 0, y: 0 },
                prev_side: ScreenSide::Left,
            }),
            enabled: AtomicBool::new(enabled),
            reset_tracking: AtomicBool::new(true),
            hook_handle: AtomicIsize::new(0),
            hook_thread_id: AtomicU32::new(0),
        });

        if !install_os_hook {
            return Self {
                inner,
                thread: None,
                disposed: false,
            };
        }

        if let Ok(mut slot) = active_slot().lock() {
            *slot = Some(Arc::clone(&inner));
        }

        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let thread_inner = Arc::clone(&inner);
        let thread = std::thread::Builder::new()
            .name("SeamDrag_MouseHookThread".into())
            .spawn(move || unsafe {
                SetThreadPriority(
                    windows_sys::Win32::System::Threading::GetCurrentThread(),
                    THREAD_PRIORITY_ABOVE_NORMAL,
                );
                let tid = GetCurrentThreadId();
                thread_inner.hook_thread_id.store(tid, Ordering::Release);
                let hmod = GetModuleHandleW(std::ptr::null());
                let handle = SetWindowsHookExW(WH_MOUSE_LL, Some(hook_callback), hmod, 0);
                thread_inner.hook_handle.store(handle as isize, Ordering::Release);
                let _ = tx.send(());

                if handle.is_null() {
                    return;
                }

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let cur = thread_inner.hook_handle.swap(0, Ordering::AcqRel);
                if cur != 0 {
                    UnhookWindowsHookEx(cur as _);
                }
            })
            .ok();

        let _ = rx.recv();

        Self {
            inner,
            thread,
            disposed: false,
        }
    }

    pub fn is_installed(&self) -> bool {
        self.inner.hook_handle.load(Ordering::Acquire) != 0
    }

    pub fn is_active(&self) -> bool {
        self.inner.enabled.load(Ordering::Acquire)
            && self.is_installed()
            && self.inner.geometry.lock().map(|g| g.is_dual_monitor).unwrap_or(false)
    }

    pub fn update_config(&self, geometry: SeamGeometry, enabled: bool) {
        if let Ok(mut g) = self.inner.geometry.lock() {
            *g = geometry;
        }
        self.inner.enabled.store(enabled, Ordering::Release);
        self.inner.reset_tracking.store(true, Ordering::Release);
    }

    pub fn try_evaluate_move(
        &self,
        raw_pt: POINT,
        geom: SeamGeometry,
        cursor_clipped_single: bool,
    ) -> Option<POINT> {
        self.inner.try_evaluate_move(raw_pt, geom, cursor_clipped_single)
    }

    pub fn commit_position(&self, pt: POINT, seam_pixel_x: i32) {
        self.inner.commit_position(pt, seam_pixel_x);
    }

    pub fn shutdown(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        self.inner.enabled.store(false, Ordering::Release);
        let tid = self.inner.hook_thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if let Ok(mut slot) = active_slot().lock() {
            if let Some(cur) = slot.as_ref() {
                if Arc::ptr_eq(cur, &self.inner) {
                    *slot = None;
                }
            }
        }
    }
}

impl Drop for SeamCursorHook {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl HookInner {
    fn try_evaluate_move(
        &self,
        raw_pt: POINT,
        geom: SeamGeometry,
        cursor_clipped_single: bool,
    ) -> Option<POINT> {
        let actual_side = if raw_pt.x < geom.seam_pixel_x {
            ScreenSide::Left
        } else {
            ScreenSide::Right
        };
        let mut st = self.tracking.lock().ok()?;
        let reset = self.reset_tracking.swap(false, Ordering::AcqRel);
        if !geom.is_dual_monitor || cursor_clipped_single || reset || !st.has_prev {
            st.prev_pt = raw_pt;
            st.prev_side = actual_side;
            st.has_prev = true;
            return None;
        }

        let from_left = st.prev_side == ScreenSide::Left;
        let wall = from_left
            && raw_pt.x == geom.seam_pixel_x - 1
            && (st.prev_pt.x < raw_pt.x || (st.prev_pt.x == raw_pt.x && raw_pt.y == st.prev_pt.y))
            && (raw_pt.y < geom.right_bounds.top || raw_pt.y >= geom.right_bounds.bottom);
        if !wall && actual_side == st.prev_side {
            st.prev_pt = raw_pt;
            return None;
        }

        let source = if from_left { geom.left_bounds } else { geom.right_bounds };
        let target = if from_left { geom.right_bounds } else { geom.left_bounds };
        let prev_side_from_x = if st.prev_pt.x < geom.seam_pixel_x {
            ScreenSide::Left
        } else {
            ScreenSide::Right
        };
        let pushed = !wall
            && prev_side_from_x == st.prev_side
            && (st.prev_pt.y < target.top || st.prev_pt.y >= target.bottom);
        let src_y = if pushed { st.prev_pt.y } else { raw_pt.y };
        let src_h = (source.bottom - source.top) as f64;
        let tgt_h = (target.bottom - target.top) as f64;
        let offset = if from_left { -geom.right_origin_y } else { geom.right_origin_y };
        let ratio = (src_y - source.top) as f64 / src_h + offset / geom.unit_height;
        let y = (target.top + (ratio * tgt_h).round() as i32).clamp(target.top, target.bottom - 1);
        let mut x = (if wall { geom.seam_pixel_x } else { raw_pt.x }).clamp(target.left, target.right - 1);
        if !from_left && (y < geom.right_bounds.top || y >= geom.right_bounds.bottom) {
            x = target.left.max(x.min(geom.seam_pixel_x - 2));
        }

        if x == raw_pt.x && y == raw_pt.y {
            st.prev_pt = raw_pt;
            st.prev_side = actual_side;
            return None;
        }

        Some(POINT { x, y })
    }

    fn commit_position(&self, pt: POINT, seam_pixel_x: i32) {
        if let Ok(mut st) = self.tracking.lock() {
            st.prev_pt = pt;
            st.prev_side = if pt.x < seam_pixel_x {
                ScreenSide::Left
            } else {
                ScreenSide::Right
            };
            st.has_prev = true;
        }
    }
}

unsafe extern "system" fn hook_callback(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    let maybe_inner = active_slot().lock().ok().and_then(|s| s.clone());
    let Some(inner) = maybe_inner else {
        return CallNextHookEx(std::ptr::null_mut(), n_code, w_param, l_param);
    };

    if n_code >= 0 && w_param == WM_MOUSEMOVE as usize && inner.enabled.load(Ordering::Acquire) {
        let info = *(l_param as *const MSLLHOOKSTRUCT);
        let geom = *inner.geometry.lock().unwrap();
        let mut clip: RECT = std::mem::zeroed();
        let clipped_single = geom.is_dual_monitor
            && GetClipCursor(&mut clip) != 0
            && (clip.right <= geom.seam_pixel_x || clip.left >= geom.seam_pixel_x);
        if let Some(target_pt) = inner.try_evaluate_move(info.pt, geom, clipped_single) {
            if SetCursorPos(target_pt.x, target_pt.y) != 0 {
                inner.commit_position(target_pt, geom.seam_pixel_x);
                return 1;
            }
            inner.commit_position(info.pt, geom.seam_pixel_x);
        }
    }

    let hhk = inner.hook_handle.load(Ordering::Acquire) as _;
    CallNextHookEx(hhk, n_code, w_param, l_param)
}
