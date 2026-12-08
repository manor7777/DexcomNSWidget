//! Windows front end state (port of the window-related parts of FormMain.vb). The monitoring and alarm
//! logic lives in `monitor.rs` (shared with Linux); `App` derefs to it.
//!
//! Rule: methods here never run a modal loop or block (drag, menus and dialogs live in `window.rs`),
//! so the `RefCell` borrow is never held while other window messages must be processed.

use crate::audio::is_linux_or_wine;
pub use crate::monitor::Rgb;
use crate::monitor::Monitor;
use crate::render::Renderer;
use crate::settings::{self, AppSettings};
use std::ops::{Deref, DerefMut};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, InvalidateRect, MONITORINFO};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

pub const WM_FETCH_DONE: u32 = WM_APP + 1;
pub const WM_TRAY: u32 = WM_APP + 2;

pub const T_API: usize = 1;
pub const T_CLOCK: usize = 2;
pub const T_RGB: usize = 3;
pub const T_ANIM: usize = 4;
pub const T_FADE: usize = 5;
pub const T_POS: usize = 6;

pub const ANIM_DURATION_MS: f64 = 320.0;
pub const FADE_DURATION_MS: f64 = 1000.0;
pub const BANNER_HEIGHT: f32 = 20.0;
pub const BASE_WIDTH: f32 = 205.0;
pub const COLLAPSED_HEIGHT: f32 = 96.0;
/// Room for the details, the source lines and the trend graph below them.
pub const EXPANDED_HEIGHT: f32 = crate::monitor::GRAPH_TOP + crate::monitor::GRAPH_HEIGHT + 8.0;

pub struct App {
    pub mon: Monitor,
    pub hwnd: HWND,
    pub dpi: u32,
    pub renderer: Option<Renderer>,
    pub mouse_tracking: bool,

    // --- window size / animation ---
    pub width_px: i32,
    pub height_px: i32,
    anim_start: Instant,
    anim_start_height: f32,
    anim_target_height: f32,
    anim_running: bool,
    pub rgb_start: Instant,
    pub rgb_hue: f32,
    fade_start: Instant,
    pub fade_alpha: f32,

    // --- low reservoir banner animation ---
    pub banner_frac: f32,
    /// Tooltip last sent to the tray icon, so it is only updated when the text changes.
    last_tray_tip: String,
    banner_start_frac: f32,
    banner_target_frac: f32,

    // --- mouse ---
    pub is_mouse_over: bool,
    pub mouse_pos: (f32, f32), // DIP
    pub is_expanded: bool,
    pub is_hover_expanded: bool,
}

impl Deref for App {
    type Target = Monitor;
    fn deref(&self) -> &Monitor {
        &self.mon
    }
}
impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Monitor {
        &mut self.mon
    }
}

impl App {
    pub fn new(hwnd: HWND, settings: AppSettings, dpi: u32) -> Self {
        let t0 = Instant::now();
        let wake_hwnd = hwnd.0 as isize;
        let wake: crate::monitor::Waker = std::sync::Arc::new(move || unsafe {
            let _ = PostMessageW(Some(HWND(wake_hwnd as *mut _)), WM_FETCH_DONE, Default::default(), Default::default());
        });
        Self {
            mon: Monitor::new(settings, wake),
            hwnd,
            dpi,
            renderer: None,
            mouse_tracking: false,
            width_px: 0,
            height_px: 0,
            anim_start: t0,
            anim_start_height: COLLAPSED_HEIGHT,
            anim_target_height: COLLAPSED_HEIGHT,
            anim_running: false,
            rgb_start: t0,
            rgb_hue: 0.0,
            fade_start: t0,
            fade_alpha: 0.0,
            banner_frac: 0.0,
            last_tray_tip: String::new(),
            banner_start_frac: 0.0,
            banner_target_frac: 0.0,
            is_mouse_over: false,
            mouse_pos: (-1000.0, -1000.0),
            is_expanded: false,
            is_hover_expanded: false,
        }
    }

    /// Applies what the monitor asked for (repaint / relayout). Called after every UI entry point.
    pub fn sync(&mut self) {
        if let Some(animate) = self.mon.relayout.take() {
            self.apply_scaling(animate);
        }
        if std::mem::take(&mut self.mon.first_load_event) && self.is_expanded {
            self.apply_scaling(true);
        }
        if std::mem::take(&mut self.mon.dirty) {
            self.invalidate();
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Derived properties
    // ---------------------------------------------------------------------------------------------

    pub fn scale_dip(&self) -> f32 {
        self.dpi as f32 / 96.0
    }
    fn px(&self, dip: f32) -> i32 {
        (dip * self.scale_dip()).round() as i32
    }
    pub fn ui_scale(&self) -> f32 {
        self.settings.ui_scale
    }
    pub fn client_w_dip(&self) -> f32 {
        self.width_px as f32 / self.scale_dip()
    }
    pub fn client_h_dip(&self) -> f32 {
        self.height_px as f32 / self.scale_dip()
    }
    /// Current height in DIPs taken by the (possibly animating) warning banner.
    pub fn banner_offset(&self) -> f32 {
        (BANNER_HEIGHT * self.settings.ui_scale * self.banner_frac).round()
    }
    pub fn expand_button_rect(&self) -> (f32, f32, f32, f32) {
        let s = self.settings.ui_scale;
        let size = (20.0 * s).round();
        let pad = (4.0 * s).round();
        (self.client_w_dip() - size - pad, pad + self.banner_offset(), size, size)
    }
    pub fn over_expand_button(&self) -> bool {
        let (x, y, w, h) = self.expand_button_rect();
        let (mx, my) = self.mouse_pos;
        mx >= x && mx < x + w && my >= y && my < y + h
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn set_timer(&self, id: usize, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd), id, ms, None);
        }
    }
    fn kill_timer(&self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Startup / shutdown
    // ---------------------------------------------------------------------------------------------

    pub fn on_load(&mut self) {
        enable_acrylic(self.hwnd);

        self.is_expanded = false;
        self.apply_scaling(false);
        self.is_expanded = self.settings.is_expanded;

        self.set_timer(T_API, (self.settings.refresh_interval_seconds.max(settings::MIN_REFRESH_SECONDS) as u32) * 1000);

        if !is_linux_or_wine() && self.settings.rgb_mode_enabled {
            self.rgb_start = Instant::now();
            self.set_timer(T_RGB, 30);
        }

        self.mon.restore_snooze();

        // Negative coordinates are valid (monitors left of / above the primary one).
        let mut placed = false;
        if let (Some(x), Some(y)) = (self.settings.window_x, self.settings.window_y) {
            let probe = POINT { x: x + 10, y: y + 10 };
            if work_areas().iter().any(|r| probe.x >= r.left && probe.x < r.right && probe.y >= r.top && probe.y < r.bottom) {
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                placed = true;
            }
        }
        if !placed {
            self.center_on_screen();
        }

        self.fade_start = Instant::now();
        self.set_timer(T_FADE, 15);
        self.set_timer(T_CLOCK, 1000);

        self.mon.begin();
    }

    pub fn on_close(&mut self) {
        if self.loaded {
            self.save_window_position();
        }
        self.stop_alarm_sound();
        disable_acrylic(self.hwnd);
        for t in [T_API, T_CLOCK, T_RGB, T_ANIM, T_FADE, T_POS] {
            self.kill_timer(t);
        }
    }

    fn center_on_screen(&mut self) {
        let areas = work_areas();
        let mut cur = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut cur);
        }
        let (cx, cy) = ((cur.left + cur.right) / 2, (cur.top + cur.bottom) / 2);
        let area = areas
            .iter()
            .find(|r| cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom)
            .or(areas.first())
            .copied()
            .unwrap_or(RECT { left: 0, top: 0, right: 1280, bottom: 720 });
        let x = area.left + ((area.right - area.left) - self.width_px) / 2;
        let y = area.top + ((area.bottom - area.top) - self.height_px) / 2;
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub fn reset_position(&mut self) {
        self.center_on_screen();
        self.save_window_position();
    }

    pub fn on_moved(&mut self) {
        if !self.loaded {
            return;
        }
        // Restart the one-shot timer: the position is written once the window stops moving.
        self.set_timer(T_POS, 800);
    }

    fn save_window_position(&mut self) {
        unsafe {
            if IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() {
                let mut r = RECT::default();
                if GetWindowRect(self.hwnd, &mut r).is_ok() {
                    self.settings.window_x = Some(r.left);
                    self.settings.window_y = Some(r.top);
                    self.settings.save();
                }
            }
        }
    }

    pub fn on_dpi_changed(&mut self, dpi: u32, suggested: RECT) {
        self.dpi = dpi;
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, suggested.left, suggested.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.apply_scaling(false);
    }

    // ---------------------------------------------------------------------------------------------
    // Sizing / animation
    // ---------------------------------------------------------------------------------------------

    fn set_size(&mut self, w: i32, h: i32) {
        self.width_px = w;
        self.height_px = h;
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub fn apply_scaling(&mut self, animate: bool) {
        let factor = self.settings.ui_scale.clamp(0.8, 3.0);
        let show_details = self.is_expanded || self.is_hover_expanded;
        let target_h = ((if show_details { EXPANDED_HEIGHT } else { COLLAPSED_HEIGHT })
            + if self.banner_wanted { BANNER_HEIGHT } else { 0.0 })
            * factor;
        let w = self.px(BASE_WIDTH * factor);

        if animate {
            // Width changes immediately, height animates.
            let h_now = self.height_px.max(1);
            self.set_size(w, h_now);
            self.start_height_animation(target_h);
        } else {
            let t = if self.banner_wanted { 1.0 } else { 0.0 };
            self.banner_frac = t;
            self.banner_start_frac = t;
            self.banner_target_frac = t;
            self.anim_running = false;
            self.kill_timer(T_ANIM);
            self.set_size(w, self.px(target_h));
            self.invalidate();
        }
    }

    fn start_height_animation(&mut self, target_h: f32) {
        self.anim_start_height = self.client_h_dip();
        self.anim_target_height = target_h;
        self.banner_start_frac = self.banner_frac;
        self.banner_target_frac = if self.banner_wanted { 1.0 } else { 0.0 };
        if (self.anim_start_height - self.anim_target_height).abs() > 1.0 {
            self.anim_start = Instant::now();
            self.anim_running = true;
            self.set_timer(T_ANIM, 10);
        } else {
            self.banner_frac = self.banner_target_frac;
            let (w, h) = (self.width_px, self.px(self.anim_target_height));
            self.set_size(w, h);
        }
    }

    fn anim_tick(&mut self) {
        let t = (self.anim_start.elapsed().as_secs_f64() * 1000.0 / ANIM_DURATION_MS).min(1.0) as f32;
        let ease = if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
        let new_h = self.anim_start_height + (self.anim_target_height - self.anim_start_height) * ease;
        self.banner_frac = self.banner_start_frac + (self.banner_target_frac - self.banner_start_frac) * ease;
        let (w, h) = (self.width_px, self.px(new_h));
        self.set_size(w, h);
        self.invalidate();
        if t >= 1.0 {
            self.anim_running = false;
            self.kill_timer(T_ANIM);
            self.banner_frac = self.banner_target_frac;
            let h = self.px(self.anim_target_height);
            self.set_size(w, h);
        }
    }

    fn fade_tick(&mut self) {
        let t = (self.fade_start.elapsed().as_secs_f64() * 1000.0 / FADE_DURATION_MS).min(1.0) as f32;
        self.fade_alpha = t;
        self.invalidate();
        if t >= 1.0 {
            self.kill_timer(T_FADE);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Timers
    // ---------------------------------------------------------------------------------------------

    pub fn on_timer(&mut self, id: usize) {
        match id {
            T_API => self.fetch_all(false),
            T_CLOCK => self.clock_tick(),
            T_RGB => {
                if is_linux_or_wine() || !unsafe { IsWindowVisible(self.hwnd).as_bool() } {
                    return; // no point repainting a hidden window
                }
                self.rgb_hue = (self.rgb_start.elapsed().as_secs_f32() * 40.0) % 360.0;
                self.invalidate();
            }
            T_ANIM => self.anim_tick(),
            T_FADE => self.fade_tick(),
            T_POS => {
                self.kill_timer(T_POS);
                self.save_window_position();
            }
            _ => {}
        }
    }

    /// Re-claims the top of the topmost band (taskbar, Start or other topmost windows can end up above
    /// us otherwise) without stealing focus.
    pub fn reassert_topmost(&self) {
        unsafe {
            if self.settings.top_most && IsWindowVisible(self.hwnd).as_bool() {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn clock_tick(&mut self) {
        self.reassert_topmost();
        self.mon.monitor_tick();
        let tip = self.mon.tray_tip();
        if tip != self.last_tray_tip {
            crate::window::tray_set_tip(self.hwnd, &tip);
            self.last_tray_tip = tip;
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Mouse
    // ---------------------------------------------------------------------------------------------

    pub fn on_mouse_move(&mut self, x_px: i32, y_px: i32) {
        self.is_mouse_over = true;
        let s = self.scale_dip();
        self.mouse_pos = (x_px as f32 / s, y_px as f32 / s);
        let over = self.over_expand_button();
        if over != self.is_hover_expanded {
            self.is_hover_expanded = over;
            self.apply_scaling(true);
        } else if self.settings.magnifier_enabled {
            self.invalidate();
        }
    }

    pub fn on_mouse_leave(&mut self) {
        self.is_mouse_over = false;
        self.mouse_tracking = false;
        self.mouse_pos = (-1000.0, -1000.0);
        if self.is_hover_expanded {
            self.is_hover_expanded = false;
            self.apply_scaling(true);
        }
        self.invalidate();
    }

    /// Returns true if the click should start dragging the window.
    pub fn on_left_down(&mut self, x_px: i32, y_px: i32) -> bool {
        let s = self.scale_dip();
        self.mouse_pos = (x_px as f32 / s, y_px as f32 / s);
        if self.over_expand_button() {
            self.is_expanded = !self.is_expanded;
            self.settings.is_expanded = self.is_expanded;
            self.settings.save();
            self.apply_scaling(true);
            return false;
        }
        true
    }


    pub fn toggle_rgb(&mut self) {
        if is_linux_or_wine() {
            return;
        }
        self.settings.rgb_mode_enabled = !self.settings.rgb_mode_enabled;
        self.settings.save();
        if self.settings.rgb_mode_enabled {
            self.rgb_start = Instant::now();
            self.set_timer(T_RGB, 30);
        } else {
            self.kill_timer(T_RGB);
            self.invalidate();
        }
    }

    pub fn toggle_magnifier(&mut self) {
        self.settings.magnifier_enabled = !self.settings.magnifier_enabled;
        self.settings.save();
        self.invalidate();
    }

    pub fn toggle_visible(&mut self) {
        unsafe {
            if IsWindowVisible(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = BringWindowToTop(self.hwnd);
            }
        }
    }

    /// Called after the settings dialog was accepted (`self.settings` already replaced).
    pub fn settings_changed(&mut self, source_changed: bool) {
        // Different account / server: don't keep showing the old account's reading.
        self.mon.settings_source_changed(source_changed);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(if self.settings.top_most { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        self.apply_scaling(false);
        self.kill_timer(T_RGB);
        if self.settings.rgb_mode_enabled && !is_linux_or_wine() {
            self.rgb_start = Instant::now();
            self.set_timer(T_RGB, 30);
        }
        self.set_timer(T_API, (self.settings.refresh_interval_seconds.max(settings::MIN_REFRESH_SECONDS) as u32) * 1000);
        self.mon.settings_applied();
    }
}

// -------------------------------------------------------------------------------------------------
// Monitors
// -------------------------------------------------------------------------------------------------

fn work_areas() -> Vec<RECT> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: windows::Win32::Foundation::LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(data.0 as *mut Vec<RECT>);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(m, &mut mi).as_bool() {
                v.push(mi.rcWork);
            }
        }
        BOOL(1)
    }
    let mut v: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), windows::Win32::Foundation::LPARAM(&mut v as *mut _ as isize));
    }
    v
}

// -------------------------------------------------------------------------------------------------
// Windows 11 acrylic
// -------------------------------------------------------------------------------------------------

#[repr(C)]
struct AccentPolicy {
    accent_state: i32,
    accent_flags: i32,
    gradient_color: i32,
    animation_id: i32,
}

#[repr(C)]
struct WindowCompositionAttributeData {
    attribute: i32,
    data: *mut core::ffi::c_void,
    size_of_data: usize,
}

type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttributeData) -> BOOL;

/// Undocumented user32 export (not in the import library), so it is resolved at runtime.
fn set_window_composition_attribute() -> Option<SetWcaFn> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{PCSTR, w};
    unsafe {
        let h = GetModuleHandleW(w!("user32.dll")).ok()?;
        let p = GetProcAddress(h, PCSTR(b"SetWindowCompositionAttribute\0".as_ptr()))?;
        Some(std::mem::transmute::<_, SetWcaFn>(p))
    }
}

const WCA_ACCENT_POLICY: i32 = 19;
const ACCENT_DISABLED: i32 = 0;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: i32 = 4;
const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
const DWMWCP_ROUND: i32 = 2;
/// ABGR: alpha 0x08, colour #101010 - a barely-there tint so the blur dominates.
const ACRYLIC_GRADIENT_COLOR: i32 = 0x0810_1010;

pub fn enable_acrylic(hwnd: HWND) {
    if is_linux_or_wine() {
        return; // solid background is painted instead
    }
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(DWMWA_WINDOW_CORNER_PREFERENCE), &corner as *const _ as _, 4);
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE), &dark as *const _ as _, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
    set_accent(hwnd, ACCENT_ENABLE_ACRYLICBLURBEHIND, ACRYLIC_GRADIENT_COLOR);
}

pub fn disable_acrylic(hwnd: HWND) {
    if !is_linux_or_wine() {
        set_accent(hwnd, ACCENT_DISABLED, 0);
    }
}

fn set_accent(hwnd: HWND, state: i32, abgr: i32) {
    let mut accent = AccentPolicy { accent_state: state, accent_flags: 2, gradient_color: abgr, animation_id: 0 };
    let mut data = WindowCompositionAttributeData {
        attribute: WCA_ACCENT_POLICY,
        data: &mut accent as *mut _ as *mut _,
        size_of_data: std::mem::size_of::<AccentPolicy>(),
    };
    if let Some(f) = set_window_composition_attribute() {
        unsafe {
            let _ = f(hwnd, &mut data);
        }
    }
}
