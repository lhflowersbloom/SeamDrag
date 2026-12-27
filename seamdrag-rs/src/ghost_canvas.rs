use crate::monitor_mapper::{MonitorMapper, MonitorSlices};
use crate::win::{
    rect_h, rect_w, to_wide, DWMWCP_DONOTROUND, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
    DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Foundation::{HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, RegisterClassExW, SetLayeredWindowAttributes, SetWindowPos,
    ShowWindow, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, WNDCLASSEXW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

pub const CANVAS_CLASS_NAME: &str = "CrossScreenDrag_GlassCanvas_V2";

pub struct GhostOverlayCanvas {
    pub left_hwnd: HWND,
    pub right_hwnd: HWND,
    left_bounds: RECT,
    right_bounds: RECT,
    left_thumb: isize,
    right_thumb: isize,
    session_active: bool,
    left_visible: bool,
    right_visible: bool,
    border_frac_l: f64,
    border_frac_t: f64,
    border_frac_r: f64,
    border_frac_b: f64,
}

impl GhostOverlayCanvas {
    pub fn new(mapper: &MonitorMapper, wnd_proc: WNDPROC) -> Self {
        let z: RECT = unsafe { std::mem::zeroed() };
        let cls = to_wide(CANVAS_CLASS_NAME);
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: wnd_proc,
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
        }
        let mut s = Self {
            left_hwnd: std::ptr::null_mut(),
            right_hwnd: std::ptr::null_mut(),
            left_bounds: z,
            right_bounds: z,
            left_thumb: 0,
            right_thumb: 0,
            session_active: false,
            left_visible: false,
            right_visible: false,
            border_frac_l: 0.0,
            border_frac_t: 0.0,
            border_frac_r: 0.0,
            border_frac_b: 0.0,
        };
        s.rebuild_canvases(mapper);
        s
    }

    pub fn rebuild_canvases(&mut self, mapper: &MonitorMapper) {
        self.end_session();
        self.destroy_canvases();

        self.left_bounds = RECT {
            left: mapper.left.bounds.left - 1,
            top: mapper.left.bounds.top,
            right: mapper.left.bounds.right,
            bottom: mapper.left.bounds.bottom,
        };
        self.left_hwnd = create_glass_window(self.left_bounds);

        if mapper.is_dual_monitor() {
            self.right_bounds = RECT {
                left: mapper.right.bounds.left,
                top: mapper.right.bounds.top,
                right: mapper.right.bounds.right + 1,
                bottom: mapper.right.bounds.bottom,
            };
            self.right_hwnd = create_glass_window(self.right_bounds);
        }
    }

    pub fn begin_session(&mut self, target_hwnd: HWND, initial_raw: RECT, initial_vis: RECT) -> bool {
        self.end_session();
        if self.left_hwnd.is_null() || self.right_hwnd.is_null() {
            return false;
        }
        self.border_frac_l = 0.0;
        self.border_frac_t = 0.0;
        self.border_frac_r = 0.0;
        self.border_frac_b = 0.0;
        let rw = rect_w(&initial_raw);
        let rh = rect_h(&initial_raw);
        if rw > 0 && rh > 0 {
            let bl = (initial_vis.left - initial_raw.left).clamp(0, 24) as f64;
            let bt = (initial_vis.top - initial_raw.top).clamp(0, 24) as f64;
            let br = (initial_raw.right - initial_vis.right).clamp(0, 24) as f64;
            let bb = (initial_raw.bottom - initial_vis.bottom).clamp(0, 24) as f64;
            self.border_frac_l = (bl / rw as f64).min(0.06);
            self.border_frac_t = (bt / rh as f64).min(0.06);
            self.border_frac_r = (br / rw as f64).min(0.06);
            self.border_frac_b = (bb / rh as f64).min(0.06);
        }

        unsafe {
            let mut tl: isize = 0;
            if DwmRegisterThumbnail(self.left_hwnd, target_hwnd, &mut tl) != 0 || tl == 0 {
                self.end_session();
                return false;
            }
            self.left_thumb = tl;

            let mut tr: isize = 0;
            if DwmRegisterThumbnail(self.right_hwnd, target_hwnd, &mut tr) != 0 || tr == 0 {
                self.end_session();
                return false;
            }
            self.right_thumb = tr;

            self.session_active = true;
            SetWindowPos(
                self.left_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            SetWindowPos(
                self.right_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        true
    }

    pub fn update_slices(&mut self, slices: &MonitorSlices, opacity: u8) -> bool {
        if !self.session_active
            || self.left_thumb == 0
            || self.right_thumb == 0
            || (!slices.has_left && !slices.has_right)
        {
            return false;
        }
        let mut src_size: SIZE = unsafe { std::mem::zeroed() };
        let hr = unsafe { DwmQueryThumbnailSourceSize(self.left_thumb, &mut src_size) };
        if hr != 0 || src_size.cx <= 0 || src_size.cy <= 0 {
            return false;
        }
        let inset_l = (src_size.cx as f64 * self.border_frac_l).round() as i32;
        let inset_t = (src_size.cy as f64 * self.border_frac_t).round() as i32;
        let inset_r = (src_size.cx as f64 * self.border_frac_r).round() as i32;
        let inset_b = (src_size.cy as f64 * self.border_frac_b).round() as i32;
        let vis_w = (src_size.cx - inset_l - inset_r).max(1);
        let vis_h = (src_size.cy - inset_t - inset_b).max(1);

        if slices.has_left || self.left_visible {
            let props = build_thumb_props(
                slices.has_left,
                slices.left_rect,
                self.left_bounds,
                inset_l,
                inset_t,
                vis_w,
                vis_h,
                slices.left_frac0,
                slices.left_frac1,
                opacity,
            );
            if unsafe { DwmUpdateThumbnailProperties(self.left_thumb, &props) } != 0 {
                return false;
            }
            self.left_visible = slices.has_left;
        }

        if slices.has_right || self.right_visible {
            let props = build_thumb_props(
                slices.has_right,
                slices.right_rect,
                self.right_bounds,
                inset_l,
                inset_t,
                vis_w,
                vis_h,
                slices.right_frac0,
                slices.right_frac1,
                opacity,
            );
            if unsafe { DwmUpdateThumbnailProperties(self.right_thumb, &props) } != 0 {
                return false;
            }
            self.right_visible = slices.has_right;
        }
        true
    }

    pub fn end_session(&mut self) {
        self.session_active = false;
        self.left_visible = false;
        self.right_visible = false;
        unsafe {
            if self.left_thumb != 0 {
                DwmUnregisterThumbnail(self.left_thumb);
                self.left_thumb = 0;
            }
            if self.right_thumb != 0 {
                DwmUnregisterThumbnail(self.right_thumb);
                self.right_thumb = 0;
            }
            if !self.left_hwnd.is_null() {
                ShowWindow(self.left_hwnd, SW_HIDE);
            }
            if !self.right_hwnd.is_null() {
                ShowWindow(self.right_hwnd, SW_HIDE);
            }
        }
    }

    fn destroy_canvases(&mut self) {
        unsafe {
            if !self.left_hwnd.is_null() {
                DestroyWindow(self.left_hwnd);
                self.left_hwnd = std::ptr::null_mut();
            }
            if !self.right_hwnd.is_null() {
                DestroyWindow(self.right_hwnd);
                self.right_hwnd = std::ptr::null_mut();
            }
        }
    }
}

impl Drop for GhostOverlayCanvas {
    fn drop(&mut self) {
        self.end_session();
        self.destroy_canvases();
    }
}

fn create_glass_window(bounds: RECT) -> HWND {
    let cls = to_wide(CANVAS_CLASS_NAME);
    let title = to_wide("CrossScreenGhostCanvas");
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let hwnd = CreateWindowExW(
            ex_style,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            bounds.left,
            bounds.top,
            rect_w(&bounds).max(1),
            rect_h(&bounds).max(1),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        let corner_pref: i32 = DWMWCP_DONOTROUND;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let border_none: u32 = DWMWA_COLOR_NONE;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_none as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &margins);
        hwnd
    }
}

#[allow(clippy::too_many_arguments)]
fn build_thumb_props(
    visible: bool,
    screen_dest: RECT,
    canvas_bounds: RECT,
    inset_l: i32,
    inset_t: i32,
    vis_w: i32,
    vis_h: i32,
    frac0: f64,
    frac1: f64,
    opacity: u8,
) -> DWM_THUMBNAIL_PROPERTIES {
    if !visible || frac1 <= frac0 {
        let mut p: DWM_THUMBNAIL_PROPERTIES = unsafe { std::mem::zeroed() };
        p.dwFlags = DWM_TNP_VISIBLE;
        p.fVisible = 0;
        return p;
    }
    let src_x0 = inset_l + (vis_w as f64 * frac0).round() as i32;
    let mut src_x1 = inset_l + (vis_w as f64 * frac1).round() as i32;
    if src_x1 <= src_x0 {
        src_x1 = src_x0 + 1;
    }
    DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION
            | DWM_TNP_RECTSOURCE
            | DWM_TNP_OPACITY
            | DWM_TNP_VISIBLE
            | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: RECT {
            left: screen_dest.left - canvas_bounds.left,
            top: screen_dest.top - canvas_bounds.top,
            right: screen_dest.right - canvas_bounds.left,
            bottom: screen_dest.bottom - canvas_bounds.top,
        },
        rcSource: RECT {
            left: src_x0,
            top: inset_t,
            right: src_x1,
            bottom: inset_t + vis_h,
        },
        opacity,
        fVisible: 1,
        fSourceClientAreaOnly: 0,
    }
}
