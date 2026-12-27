use crate::preferences::Preferences;
use crate::win::{from_wide_nul, rect_h, rect_w, to_wide};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayMonitors, GetDeviceCaps, GetMonitorInfoW, MonitorFromWindow,
    HDC, HMONITOR, HORZSIZE, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST, VERTSIZE,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;

pub const UNIT_WIDTH: f64 = 2560.0;
pub const UNIT_HEIGHT: f64 = 1440.0;
pub const SEAM_UNIFIED_X: f64 = UNIT_WIDTH;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnifiedRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Default for UnifiedRect {
    fn default() -> Self {
        Self { left: 0.0, top: 0.0, width: 0.0, height: 0.0 }
    }
}

impl UnifiedRect {
    #[inline]
    pub fn right(&self) -> f64 {
        self.left + self.width
    }
    #[inline]
    pub fn bottom(&self) -> f64 {
        self.top + self.height
    }
    #[inline]
    pub fn center_x(&self) -> f64 {
        self.left + self.width * 0.5
    }
}

#[derive(Clone)]
pub struct MonitorDesc {
    pub handle: isize,
    pub device_name: String,
    pub bounds: RECT,
    pub work_area: RECT,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub is_primary: bool,
}

impl MonitorDesc {
    #[inline]
    pub fn scale(&self) -> f64 {
        self.dpi_x as f64 / 96.0
    }
}

#[derive(Clone, Copy)]
pub struct MonitorSlices {
    pub has_left: bool,
    pub left_rect: RECT,
    pub left_frac0: f64,
    pub left_frac1: f64,
    pub has_right: bool,
    pub right_rect: RECT,
    pub right_frac0: f64,
    pub right_frac1: f64,
}

pub struct MonitorMapper {
    calibration: Preferences,
    pub physical_width_mm: i32,
    pub physical_height_mm: i32,
    pub units_per_mm: f64,
    pub right_origin_x: f64,
    pub right_origin_y: f64,
    pub all: Vec<MonitorDesc>,
    pub left: MonitorDesc,
    pub right: MonitorDesc,
}

fn default_units_per_mm() -> f64 {
    (UNIT_WIDTH * UNIT_WIDTH + UNIT_HEIGHT * UNIT_HEIGHT).sqrt() / (27.0 * 25.4)
}

fn empty_monitor() -> MonitorDesc {
    let z: RECT = unsafe { std::mem::zeroed() };
    MonitorDesc {
        handle: 0,
        device_name: String::new(),
        bounds: z,
        work_area: z,
        dpi_x: 96,
        dpi_y: 96,
        is_primary: false,
    }
}

unsafe extern "system" fn enum_mon_proc(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data as *mut Vec<MonitorDesc>);
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut mi.monitorInfo) != 0 {
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) != 0 {
            dpi_x = 96;
            dpi_y = 96;
        }
        list.push(MonitorDesc {
            handle: hmon as isize,
            device_name: from_wide_nul(&mi.szDevice),
            bounds: mi.monitorInfo.rcMonitor,
            work_area: mi.monitorInfo.rcWork,
            dpi_x,
            dpi_y,
            is_primary: (mi.monitorInfo.dwFlags & 1) != 0,
        });
    }
    1
}

impl MonitorMapper {
    pub fn detect() -> Option<Self> {
        let mut mapper = Self {
            calibration: Preferences::default(),
            physical_width_mm: 598,
            physical_height_mm: 336,
            units_per_mm: default_units_per_mm(),
            right_origin_x: UNIT_WIDTH,
            right_origin_y: 0.0,
            all: Vec::new(),
            left: empty_monitor(),
            right: empty_monitor(),
        };
        if mapper.refresh() {
            Some(mapper)
        } else {
            None
        }
    }

    pub fn detected_diagonal_inches(&self) -> f64 {
        let w = self.physical_width_mm as f64;
        let h = self.physical_height_mm as f64;
        (w * w + h * h).sqrt() / 25.4
    }

    pub fn calibrate(&mut self, settings: &Preferences) {
        self.calibration = settings.clone();
        self.right_origin_x = UNIT_WIDTH + settings.gap_mm * self.units_per_mm;
        self.right_origin_y = settings.offset_mm * self.units_per_mm;
    }

    pub fn is_dual_monitor(&self) -> bool {
        self.all.len() == 2
            && self.left.bounds.right == self.right.bounds.left
            && self.left.bounds.top.max(self.right.bounds.top)
                < self.left.bounds.bottom.min(self.right.bounds.bottom)
    }

    #[inline]
    pub fn seam_pixel_x(&self) -> i32 {
        self.left.bounds.right
    }

    #[inline]
    pub fn left_scale_x(&self) -> f64 {
        rect_w(&self.left.bounds) as f64 / UNIT_WIDTH
    }
    #[inline]
    pub fn left_scale_y(&self) -> f64 {
        rect_h(&self.left.bounds) as f64 / UNIT_HEIGHT
    }
    #[inline]
    pub fn right_scale_x(&self) -> f64 {
        rect_w(&self.right.bounds) as f64 / UNIT_WIDTH
    }
    #[inline]
    pub fn right_scale_y(&self) -> f64 {
        rect_h(&self.right.bounds) as f64 / UNIT_HEIGHT
    }

    pub fn refresh(&mut self) -> bool {
        let mut list: Vec<MonitorDesc> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(enum_mon_proc),
                &mut list as *mut _ as LPARAM,
            );
        }
        if list.is_empty() {
            self.all.clear();
            return false;
        }
        list.sort_by_key(|m| m.bounds.left);
        self.left = list[0].clone();
        self.right = if list.len() >= 2 { list[1].clone() } else { list[0].clone() };
        self.all = list;

        let mut w_mm = 0;
        let mut h_mm = 0;
        let wdev = to_wide(&self.left.device_name);
        unsafe {
            let hdc = CreateDCW(std::ptr::null(), wdev.as_ptr(), std::ptr::null(), std::ptr::null());
            if !hdc.is_null() {
                w_mm = GetDeviceCaps(hdc, HORZSIZE as i32);
                h_mm = GetDeviceCaps(hdc, VERTSIZE as i32);
                DeleteDC(hdc);
            }
        }
        if (200..=2000).contains(&w_mm) && (120..=1200).contains(&h_mm) {
            self.physical_width_mm = w_mm;
            self.physical_height_mm = h_mm;
            self.units_per_mm = UNIT_WIDTH / w_mm as f64;
        } else {
            self.physical_width_mm = 598;
            self.physical_height_mm = 336;
            self.units_per_mm = default_units_per_mm();
        }
        let cal = self.calibration.clone();
        self.calibrate(&cal);
        true
    }

    pub fn find_monitor_for_window(&self, hwnd: HWND) -> &MonitorDesc {
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) } as isize;
        self.all.iter().find(|m| m.handle == hmon).unwrap_or(&self.left)
    }

    #[inline]
    pub fn get_side_for_pixel_x(&self, pixel_x: i32) -> ScreenSide {
        if pixel_x < self.seam_pixel_x() {
            ScreenSide::Left
        } else {
            ScreenSide::Right
        }
    }

    pub fn warp_cursor_across_seam_if_needed(
        &self,
        cur_px: POINT,
        prev_px: POINT,
        tracked_side: &mut ScreenSide,
        simulate: bool,
    ) -> (POINT, bool) {
        if !self.is_dual_monitor() {
            return (cur_px, false);
        }
        let seam_x = self.seam_pixel_x();
        let from_left = *tracked_side == ScreenSide::Left;
        let wall = from_left
            && cur_px.x == seam_x - 1
            && prev_px.x < cur_px.x
            && (cur_px.y < self.right.bounds.top || cur_px.y >= self.right.bounds.bottom);
        let actual_side = self.get_side_for_pixel_x(cur_px.x);
        if !wall && actual_side == *tracked_side {
            return (cur_px, false);
        }
        let source = if from_left { self.left.bounds } else { self.right.bounds };
        let target = if from_left { self.right.bounds } else { self.left.bounds };
        let pushed = !wall
            && self.get_side_for_pixel_x(prev_px.x) == *tracked_side
            && (prev_px.y < target.top || prev_px.y >= target.bottom);
        let src_y = if pushed { prev_px.y } else { cur_px.y };
        let offset = if from_left { -self.right_origin_y } else { self.right_origin_y };
        let ratio = (src_y - source.top) as f64 / rect_h(&source) as f64 + offset / UNIT_HEIGHT;
        let y = (target.top + (ratio * rect_h(&target) as f64).round() as i32)
            .clamp(target.top, target.bottom - 1);
        let x = if wall { seam_x } else { cur_px.x };
        let warped = simulate || unsafe { SetCursorPos(x, y) != 0 };
        *tracked_side = if warped { self.get_side_for_pixel_x(x) } else { actual_side };
        if warped {
            (POINT { x, y }, true)
        } else {
            (cur_px, false)
        }
    }

    pub fn cursor_pixel_to_unified(&self, pt: POINT, side: ScreenSide) -> (f64, f64) {
        if !self.is_dual_monitor() || side == ScreenSide::Left {
            let ux = (pt.x - self.left.bounds.left) as f64 / self.left_scale_x();
            let uy = (pt.y - self.left.bounds.top) as f64 / self.left_scale_y();
            (ux, uy)
        } else {
            let ux = self.right_origin_x + (pt.x - self.right.bounds.left) as f64 / self.right_scale_x();
            let uy = self.right_origin_y + (pt.y - self.right.bounds.top) as f64 / self.right_scale_y();
            (ux, uy)
        }
    }

    pub fn window_size_to_unified(&self, vis_rect: &RECT, src_mon: &MonitorDesc) -> (f64, f64) {
        let sx = rect_w(&src_mon.bounds) as f64 / UNIT_WIDTH;
        let sy = rect_h(&src_mon.bounds) as f64 / UNIT_HEIGHT;
        (rect_w(vis_rect) as f64 / sx, rect_h(vis_rect) as f64 / sy)
    }

    pub fn touches_seam(&self, ghost: UnifiedRect, margin_unified: f64) -> bool {
        self.is_dual_monitor()
            && ghost.left < self.right_origin_x + margin_unified
            && ghost.right() > SEAM_UNIFIED_X - margin_unified
    }

    pub fn compute_monitor_slices(&self, ghost: UnifiedRect) -> MonitorSlices {
        let z: RECT = unsafe { std::mem::zeroed() };
        let mut out = MonitorSlices {
            has_left: false,
            left_rect: z,
            left_frac0: 0.0,
            left_frac1: 0.0,
            has_right: false,
            right_rect: z,
            right_frac0: 0.0,
            right_frac1: 0.0,
        };
        if ghost.width <= 1.0 || ghost.height <= 1.0 {
            return out;
        }
        if ghost.left < SEAM_UNIFIED_X {
            let u0 = ghost.left;
            let u1 = SEAM_UNIFIED_X.min(ghost.right());
            if u1 > u0 {
                out.left_frac0 = 0.0;
                out.left_frac1 = ((u1 - ghost.left) / ghost.width).clamp(0.0, 1.0);
                let sx = self.left_scale_x();
                let sy = self.left_scale_y();
                let r = RECT {
                    left: self.left.bounds.left + (u0 * sx).round() as i32,
                    top: self.left.bounds.top + (ghost.top * sy).round() as i32,
                    right: if u1 >= SEAM_UNIFIED_X {
                        self.seam_pixel_x()
                    } else {
                        self.left.bounds.left + (u1 * sx).round() as i32
                    },
                    bottom: self.left.bounds.top + (ghost.bottom() * sy).round() as i32,
                };
                out.left_rect = r;
                out.has_left = rect_w(&r) > 0 && rect_h(&r) > 0;
            }
        }
        if self.is_dual_monitor() && ghost.right() > self.right_origin_x {
            let u0 = self.right_origin_x.max(ghost.left);
            let u1 = ghost.right();
            if u1 > u0 {
                out.right_frac0 = ((u0 - ghost.left) / ghost.width).clamp(0.0, 1.0);
                out.right_frac1 = 1.0;
                let sx = self.right_scale_x();
                let sy = self.right_scale_y();
                let r = RECT {
                    left: self.right.bounds.left + ((u0 - self.right_origin_x) * sx).round() as i32,
                    top: self.right.bounds.top + ((ghost.top - self.right_origin_y) * sy).round() as i32,
                    right: self.right.bounds.left + ((u1 - self.right_origin_x) * sx).round() as i32,
                    bottom: self.right.bounds.top + ((ghost.bottom() - self.right_origin_y) * sy).round() as i32,
                };
                out.right_rect = r;
                out.has_right = rect_w(&r) > 0 && rect_h(&r) > 0;
            }
        }
        out
    }

    pub fn compute_landing_visible_rect(&self, ghost: UnifiedRect) -> (&MonitorDesc, ScreenSide, RECT) {
        if !self.is_dual_monitor() || ghost.center_x() < (SEAM_UNIFIED_X + self.right_origin_x) * 0.5 {
            let w = (ghost.width * self.left_scale_x()).round() as i32;
            let h = (ghost.height * self.left_scale_y()).round() as i32;
            let mut left = self.left.bounds.left + (ghost.left * self.left_scale_x()).round() as i32;
            let top = self.left.bounds.top + (ghost.top * self.left_scale_y()).round() as i32;
            if self.is_dual_monitor() && left + w > self.left.bounds.right {
                left = self.left.bounds.right - w;
            }
            (&self.left, ScreenSide::Left, RECT { left, top, right: left + w, bottom: top + h })
        } else {
            let w = (ghost.width * self.right_scale_x()).round() as i32;
            let h = (ghost.height * self.right_scale_y()).round() as i32;
            let mut left = self.right.bounds.left + ((ghost.left - self.right_origin_x) * self.right_scale_x()).round() as i32;
            let top = self.right.bounds.top + ((ghost.top - self.right_origin_y) * self.right_scale_y()).round() as i32;
            if left < self.right.bounds.left {
                left = self.right.bounds.left;
            }
            (&self.right, ScreenSide::Right, RECT { left, top, right: left + w, bottom: top + h })
        }
    }
}
