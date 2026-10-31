//! Application state and behaviour (port of the non-painting parts of FormMain.vb).
//!
//! Rule: methods here never run a modal loop or block (drag, menus and dialogs live in `window.rs`),
//! so the `RefCell` borrow is never held while other window messages must be processed.

use crate::audio::{AlarmPlayer, SystemSound, is_linux_or_wine, play_system_sound};
use crate::dexcom::{DexcomData, DexcomService, DexcomStatus};
use crate::nightscout::{self, NightscoutData, NightscoutService};
use crate::render::Renderer;
use crate::settings::{self, AppSettings, MG_DL_PER_MMOL};
use chrono::{DateTime, Duration as CDuration, Local, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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

// --- behaviour constants ---
const FETCH_TIMEOUT_SECONDS: u64 = 25;
const STALE_MINUTES: f64 = 20.0; // no new reading for this long = signal-loss alert
const STALE_BEEP_MINUTES: f64 = 5.0;
const ERROR_AFTER_FAILURES: u32 = 2; // transient failures tolerated before showing ERROR
const FALLBACK_BEEP_SECONDS: f64 = 4.0; // repeat interval of the built-in alarm sound
const NS_DATA_MAX_AGE_MINUTES: f64 = 10.0; // how long old Nightscout values are kept on failure
pub const ANIM_DURATION_MS: f64 = 320.0;
pub const FADE_DURATION_MS: f64 = 1000.0;
pub const BANNER_HEIGHT: f32 = 20.0;
pub const BASE_WIDTH: f32 = 205.0;
pub const COLLAPSED_HEIGHT: f32 = 96.0;
pub const EXPANDED_HEIGHT: f32 = 168.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);
impl Rgb {
    pub const LIME: Rgb = Rgb(0, 255, 0);
    pub const ORANGE: Rgb = Rgb(255, 165, 0);
    pub const RED: Rgb = Rgb(255, 0, 0);
    pub const DARK_RED: Rgb = Rgb(139, 0, 0);
    pub const DARK_GRAY: Rgb = Rgb(169, 169, 169);
    pub const GRAY: Rgb = Rgb(128, 128, 128);
}

pub enum FetchMsg {
    Dex(DexcomData),
    Ns(NightscoutData, bool),
}

pub struct App {
    pub hwnd: HWND,
    pub settings: AppSettings,
    pub dpi: u32,
    pub renderer: Option<Renderer>,
    pub mouse_tracking: bool,

    dex: Arc<Mutex<DexcomService>>,
    ns: Arc<Mutex<NightscoutService>>,
    dex_busy: Arc<AtomicBool>,
    ns_busy: Arc<AtomicBool>,
    tx: Sender<FetchMsg>,
    rx: Receiver<FetchMsg>,
    alarm_player: AlarmPlayer,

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
    loaded: bool,

    // --- low reservoir banner ---
    pub reservoir_units: Option<f64>,
    reservoir_text: String,
    banner_test: bool,
    banner_wanted: bool,
    pub banner_frac: f32,
    banner_start_frac: f32,
    banner_target_frac: f32,

    // --- mouse ---
    pub is_mouse_over: bool,
    pub mouse_pos: (f32, f32), // DIP
    pub is_expanded: bool,
    pub is_hover_expanded: bool,

    // --- glucose / alarm state ---
    monitor_start: DateTime<Local>,
    last_glucose_time: Option<DateTime<Local>>,
    last_raw_reading_time: Option<DateTime<Local>>,
    time_estimated: bool,
    last_reading_mgdl: f64,
    snoozed_until: Option<DateTime<Local>>,
    extreme_low_ack_until: Option<DateTime<Local>>,
    urgent_low_sounding: bool,
    is_error_state: bool,
    error_flash_toggle: bool,
    is_stale: bool,
    last_stale_beep: Option<DateTime<Local>>,
    consecutive_failures: u32,
    is_first_load: bool,

    active_alarm_path: Option<String>,
    fallback_active: bool,
    last_fallback_beep: Instant,
    ns_last_success: Option<DateTime<Local>>,

    // --- displayed text ---
    pub glucose_text: String,
    pub glucose_color: Rgb,
    current_delta: String,
    current_iob: String,
    current_cob: String,
    pub stats_text: String,
    pub hardware_text: String,
    pub pred_text: String,
    pub tir_text: String,
    pub insulin_text: String,
    pub last_update_text: String,
    dex_last_update: Option<DateTime<Local>>,
    pub dex_source_text: String,
    pub ns_source_text: String,
}

fn now() -> DateTime<Local> {
    Local::now()
}
fn minutes_between(a: DateTime<Local>, b: DateTime<Local>) -> f64 {
    (a - b).num_milliseconds() as f64 / 60000.0
}

impl App {
    pub fn new(hwnd: HWND, settings: AppSettings, dpi: u32) -> Self {
        let (tx, rx) = channel();
        let t0 = Instant::now();
        Self {
            hwnd,
            settings,
            dpi,
            renderer: None,
            mouse_tracking: false,
            dex: Arc::new(Mutex::new(DexcomService::new())),
            ns: Arc::new(Mutex::new(NightscoutService::new())),
            dex_busy: Arc::new(AtomicBool::new(false)),
            ns_busy: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            alarm_player: AlarmPlayer::new(),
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
            loaded: false,
            reservoir_units: None,
            reservoir_text: String::new(),
            banner_test: false,
            banner_wanted: false,
            banner_frac: 0.0,
            banner_start_frac: 0.0,
            banner_target_frac: 0.0,
            is_mouse_over: false,
            mouse_pos: (-1000.0, -1000.0),
            is_expanded: false,
            is_hover_expanded: false,
            monitor_start: now(),
            last_glucose_time: None,
            last_raw_reading_time: None,
            time_estimated: false,
            last_reading_mgdl: 0.0,
            snoozed_until: None,
            extreme_low_ack_until: None,
            urgent_low_sounding: false,
            is_error_state: false,
            error_flash_toggle: false,
            is_stale: false,
            last_stale_beep: None,
            consecutive_failures: 0,
            is_first_load: true,
            active_alarm_path: None,
            fallback_active: false,
            last_fallback_beep: t0,
            ns_last_success: None,
            glucose_text: "...".into(),
            glucose_color: Rgb::DARK_GRAY,
            current_delta: "--".into(),
            current_iob: "--".into(),
            current_cob: "--".into(),
            stats_text: "Δ --   IOB: --   COB: --".into(),
            hardware_text: String::new(),
            pred_text: String::new(),
            tir_text: String::new(),
            insulin_text: String::new(),
            last_update_text: "Last update: Connecting...".into(),
            dex_last_update: None,
            dex_source_text: "Dexcom: waiting...".into(),
            ns_source_text: "Nightscout: waiting...".into(),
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
    pub fn is_mmol(&self) -> bool {
        self.settings.is_mmol()
    }
    fn dex_configured(&self) -> bool {
        !self.settings.dexcom_username.trim().is_empty()
    }
    fn ns_configured(&self) -> bool {
        !self.settings.nightscout_url.trim().is_empty()
    }
    /// Nightscout supplies the glucose when Dexcom isn't configured.
    fn ns_is_glucose_source(&self) -> bool {
        !self.dex_configured() && self.ns_configured()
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
    pub fn banner_text(&self) -> String {
        if self.banner_test {
            "\u{26A0} Low Reservoir (test)".into()
        } else if self.reservoir_text.is_empty() {
            "\u{26A0} Low Reservoir".into()
        } else {
            format!("\u{26A0} Low Reservoir: {}", self.reservoir_text)
        }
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

        // Restore a snooze that was active when the app was last closed.
        if let Some(until) = self.settings.snoozed_until() {
            if until > Utc::now() {
                self.snoozed_until = Some(until.with_timezone(&Local));
            }
        }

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

        self.monitor_start = now();
        self.loaded = true;
        self.fetch_all(true);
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
        self.check_staleness();
        self.update_source_texts();

        // Repeat the built-in alarm sound while an alarm is active (custom sounds loop on their own).
        if self.active_alarm_path.is_some()
            && self.fallback_active
            && self.last_fallback_beep.elapsed().as_secs_f64() >= FALLBACK_BEEP_SECONDS
        {
            self.beep_fallback();
        }

        if self.is_error_state {
            self.error_flash_toggle = !self.error_flash_toggle;
            self.glucose_color = if self.error_flash_toggle { Rgb::RED } else { Rgb::DARK_RED };
        } else {
            self.update_last_updated_text();
        }
        self.invalidate();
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

    // ---------------------------------------------------------------------------------------------
    // Menu actions
    // ---------------------------------------------------------------------------------------------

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

    pub fn snooze_menu_text(&self) -> String {
        if self.urgent_low_sounding {
            format!("Silence Urgent Low ({}m)", self.settings.snooze_minutes)
        } else if let Some(until) = self.snoozed_until.filter(|u| now() < *u) {
            let ms = (until - now()).num_milliseconds().max(0);
            format!("Cancel Snooze ({}m left)", (ms as f64 / 60000.0).ceil() as i64)
        } else {
            "Snooze Alarm".into()
        }
    }

    /// Toggles snooze. While an urgent-low alarm is sounding, this explicitly silences it (and snoozes
    /// everything else) for the snooze period; otherwise an urgent low can never be snoozed by accident.
    pub fn toggle_snooze(&mut self) {
        let now_l = now();
        if self.urgent_low_sounding {
            let until = now_l + CDuration::minutes(self.settings.snooze_minutes as i64);
            self.extreme_low_ack_until = Some(until);
            self.snoozed_until = Some(until);
        } else if self.snoozed_until.is_some_and(|u| now_l < u) {
            self.snoozed_until = None;
            self.extreme_low_ack_until = None;
        } else {
            self.snoozed_until = Some(now_l + CDuration::minutes(self.settings.snooze_minutes as i64));
        }

        match self.snoozed_until.filter(|u| *u > now_l) {
            Some(u) => self.settings.set_snoozed_until(Some(u.with_timezone(&Utc))),
            None => self.settings.set_snoozed_until(None),
        }
        self.settings.save();

        self.stop_alarm_sound();

        // Re-evaluate right away (e.g. cancelling a snooze while still out of range resumes the alarm).
        if self.last_reading_mgdl > 0.0 && !self.is_stale {
            self.process_thresholds_and_alarms(self.last_reading_mgdl);
        }
        self.invalidate();
    }

    pub fn refresh(&mut self) {
        self.fetch_all(true);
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
        if source_changed {
            // Different account / server: don't keep showing the old account's reading.
            self.reset_reading_state();
        }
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
        self.update_banner_state();
        self.fetch_all(true);
    }

    fn reset_reading_state(&mut self) {
        self.stop_alarm_sound();
        self.last_glucose_time = None;
        self.last_raw_reading_time = None;
        self.dex_last_update = None;
        self.last_reading_mgdl = 0.0;
        self.is_stale = false;
        self.is_error_state = false;
        self.consecutive_failures = 0;
        self.monitor_start = now();
        self.glucose_text = "...".into();
        self.glucose_color = Rgb::DARK_GRAY;
        self.current_delta = "--".into();
        self.last_update_text = "Last update: Connecting...".into();
        self.invalidate();
    }

    // ---------------------------------------------------------------------------------------------
    // Low reservoir warning
    // ---------------------------------------------------------------------------------------------

    /// Re-evaluates whether the banner should be showing and animates the window if that changed.
    fn update_banner_state(&mut self) {
        let low = self.settings.reservoir_warning_enabled
            && self.reservoir_units.is_some_and(|u| u <= self.settings.reservoir_warning_units);
        let want = self.banner_test || low;
        if want != self.banner_wanted {
            self.banner_wanted = want;
            self.apply_scaling(self.loaded);
        }
        self.invalidate();
    }

    pub fn set_banner_test(&mut self, active: bool) {
        self.banner_test = active;
        self.update_banner_state();
    }

    // ---------------------------------------------------------------------------------------------
    // Fetching (results are applied on the UI thread via WM_FETCH_DONE)
    // ---------------------------------------------------------------------------------------------

    pub fn fetch_all(&mut self, force: bool) {
        self.fetch_dexcom(force);
        self.fetch_nightscout(force);
    }

    fn fetch_dexcom(&mut self, force: bool) {
        if self.dex_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let user = self.settings.dexcom_username.clone();
        let pass = self.settings.dexcom_password.clone();
        let server = self.settings.dexcom_server.clone();

        let immediate = if user.trim().is_empty() {
            Some(DexcomData::fail(DexcomStatus::NotConfigured, ""))
        } else if pass.trim().is_empty() {
            Some(DexcomData::fail(DexcomStatus::AuthFailed, "Dexcom password missing"))
        } else {
            None
        };
        if let Some(r) = immediate {
            self.dex_busy.store(false, Ordering::SeqCst);
            self.apply_dexcom_result(r);
            return;
        }

        let (svc, busy, tx, hwnd) = (self.dex.clone(), self.dex_busy.clone(), self.tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECONDS);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut s = svc.lock().unwrap_or_else(|e| e.into_inner());
                s.get_latest_glucose(&user, &pass, &server, force, deadline)
            }))
            .unwrap_or_else(|_| DexcomData::fail(DexcomStatus::DataError, "Dexcom data error"));
            let _ = tx.send(FetchMsg::Dex(r));
            busy.store(false, Ordering::SeqCst);
            post_done(hwnd);
        });
    }

    fn fetch_nightscout(&mut self, force: bool) {
        if self.ns_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.ns_configured() {
            self.ns_busy.store(false, Ordering::SeqCst);
            self.apply_nightscout_not_configured();
            return;
        }
        let need_glucose = !self.dex_configured();
        let (url, token) = (self.settings.nightscout_url.clone(), self.settings.nightscout_token.clone());
        let (low, high) = (self.settings.thresh_low, self.settings.thresh_high);
        let (svc, busy, tx, hwnd) = (self.ns.clone(), self.ns_busy.clone(), self.tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECONDS);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut s = svc.lock().unwrap_or_else(|e| e.into_inner());
                s.get_data(&url, &token, low, high, need_glucose, force, deadline)
            }));
            let data = r.unwrap_or_else(|_| nightscout::failed("Nightscout error"));
            let _ = tx.send(FetchMsg::Ns(data, need_glucose));
            busy.store(false, Ordering::SeqCst);
            post_done(hwnd);
        });
    }

    pub fn drain_fetch_results(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                FetchMsg::Dex(d) => self.apply_dexcom_result(d),
                FetchMsg::Ns(d, is_glucose_source) => self.apply_nightscout_result(d, is_glucose_source),
            }
        }
    }

    fn apply_dexcom_result(&mut self, r: DexcomData) {
        match r.status {
            DexcomStatus::Ok => {
                self.consecutive_failures = 0;
                self.show_reading(r.value as f64, r.trend_arrow, r.delta, r.has_delta, r.timestamp);
                self.dex_last_update = self.last_glucose_time;
            }
            DexcomStatus::NotConfigured => {
                self.consecutive_failures = 0;
                if !self.ns_configured() {
                    self.show_unconfigured();
                }
            }
            DexcomStatus::AuthFailed | DexcomStatus::NoData => self.handle_glucose_failure(&r.error_message, true),
            _ => self.handle_glucose_failure(&r.error_message, false),
        }
        self.finish_update();
    }

    fn apply_nightscout_not_configured(&mut self) {
        self.current_iob = "--".into();
        self.current_cob = "--".into();
        self.hardware_text.clear();
        self.pred_text.clear();
        self.tir_text.clear();
        self.insulin_text.clear();
        self.reservoir_units = None;
        self.reservoir_text.clear();
        self.update_stats_text();
        self.update_banner_state();
        self.invalidate();
    }

    fn apply_nightscout_result(&mut self, data: NightscoutData, is_glucose_source: bool) {
        if data.ok {
            self.ns_last_success = Some(now());

            self.current_iob = data.iob.map_or("--".into(), fmt_iob);
            self.current_cob = data.cob.map_or("--".into(), fmt_cob);

            self.reservoir_text = data.reservoir.clone();
            self.reservoir_units = data.reservoir_units;

            let mut hw: Vec<String> = Vec::new();
            if !data.reservoir.is_empty() {
                hw.push(format!("Reservoir: {}", data.reservoir));
            }
            if !data.pump_battery.is_empty() {
                hw.push(format!("Pump: {}", data.pump_battery));
            }
            if !data.sensor_age.is_empty() {
                hw.push(format!("Sensor: {}", data.sensor_age));
            }
            self.hardware_text = hw.join("   ");

            self.pred_text = if data.eventual_mgdl > 0.0 {
                if self.is_mmol() {
                    format!("Predicted: {:.1}", data.eventual_mgdl / MG_DL_PER_MMOL)
                } else {
                    format!("Predicted: {:.0}", data.eventual_mgdl.round())
                }
            } else {
                String::new()
            };
            self.tir_text = if data.tir_percent >= 0 { format!("TIR: {}%", data.tir_percent) } else { String::new() };
            let ins = nightscout::insulin_name(data.insulin_id);
            self.insulin_text = if ins.is_empty() { String::new() } else { format!("Insulin: {ins}") };

            if is_glucose_source {
                if data.has_glucose {
                    self.consecutive_failures = 0;
                    self.show_reading(data.sgv, data.trend_arrow, data.delta, data.has_delta, data.timestamp);
                } else {
                    self.handle_glucose_failure("No Nightscout glucose data", false);
                }
            }
        } else {
            // Keep recent values for a short while, but never present old or missing data as "0 IOB".
            let too_old = self.ns_last_success.map_or(true, |t| minutes_between(now(), t) > NS_DATA_MAX_AGE_MINUTES);
            if too_old {
                self.current_iob = "--".into();
                self.current_cob = "--".into();
                self.pred_text.clear();
                self.tir_text.clear();
                self.insulin_text.clear();
                self.reservoir_units = None;
                self.reservoir_text.clear();
                self.hardware_text = data.error_message.clone();
            }
            if is_glucose_source {
                self.handle_glucose_failure(&data.error_message, false);
            }
        }
        self.finish_update();
    }

    fn finish_update(&mut self) {
        self.update_stats_text();
        self.update_source_texts();
        if !self.is_error_state {
            self.update_last_updated_text();
        }
        self.update_banner_state();
        if self.is_first_load {
            self.is_first_load = false;
            if self.is_expanded {
                self.apply_scaling(true);
            }
        }
        self.invalidate();
    }

    fn show_unconfigured(&mut self) {
        self.is_error_state = false;
        self.is_stale = false;
        self.glucose_text = "--- →".into();
        self.glucose_color = Rgb::LIME;
        self.last_update_text = "Last update: Not configured".into();
        self.stop_alarm_sound();
    }

    /// A failed fetch no longer silences a running alarm. A single transient failure keeps showing the last
    /// reading; ERROR is shown for rejected credentials, no data, or repeated failures. If no new reading
    /// arrives for STALE_MINUTES the signal-loss alert takes over (see `check_staleness`).
    fn handle_glucose_failure(&mut self, message: &str, immediate: bool) {
        self.consecutive_failures += 1;
        if immediate || self.last_glucose_time.is_none() || self.consecutive_failures >= ERROR_AFTER_FAILURES {
            self.is_error_state = true;
            self.glucose_text = "ERROR".into();
            self.glucose_color = Rgb::RED;
            self.last_update_text = if message.is_empty() { "Offline / Connection Error".into() } else { message.into() };
        }
    }

    fn show_reading(
        &mut self,
        value_mgdl: f64,
        trend_arrow: &str,
        delta_mgdl: f64,
        has_delta: bool,
        timestamp: Option<DateTime<Local>>,
    ) {
        self.is_error_state = false;
        let now_l = now();

        match timestamp {
            None => {
                // No usable timestamp at all: the best we can do is the time we received it.
                self.last_glucose_time = Some(now_l);
                self.time_estimated = true;
            }
            Some(ts) if ts > now_l + CDuration::minutes(2) => {
                // Timestamp in the future (clock / time-zone mismatch): fall back to when we first saw this
                // reading, so a frozen reading can't look fresh forever.
                if Some(ts) != self.last_raw_reading_time || self.last_glucose_time.is_none() {
                    self.last_glucose_time = Some(now_l);
                }
                self.time_estimated = true;
            }
            Some(ts) => {
                self.last_glucose_time = Some(ts);
                self.time_estimated = false;
            }
        }
        self.last_raw_reading_time = timestamp;
        self.last_reading_mgdl = value_mgdl;

        let display = if self.is_mmol() { format!("{:.1}", value_mgdl / MG_DL_PER_MMOL) } else { format!("{:.0}", value_mgdl.round()) };

        self.current_delta = if has_delta {
            if self.is_mmol() { format_signed(delta_mgdl / MG_DL_PER_MMOL, 1) } else { format_signed(delta_mgdl, 0) }
        } else {
            "--".into()
        };

        self.glucose_text = format!("{display} {trend_arrow}");

        if self.is_reading_stale() {
            self.enter_stale_state();
        } else {
            self.is_stale = false;
            self.process_thresholds_and_alarms(value_mgdl);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Alarms
    // ---------------------------------------------------------------------------------------------

    fn process_thresholds_and_alarms(&mut self, raw: f64) {
        if raw <= 0.0 {
            self.stop_alarm_sound();
            return;
        }
        let s = &self.settings;
        let mut sound = String::new();
        let mut alarm_enabled = false;
        let mut is_urgent_low = false;
        let color;

        // If the specific "extreme" alarm is switched off, the plain low/high alarm still covers the reading.
        if raw < s.thresh_extreme_low {
            color = Rgb::RED;
            is_urgent_low = true;
            if s.alarm_extreme_low_enabled {
                alarm_enabled = true;
                sound = s.alarm_extreme_low_sound.clone();
            } else if s.alarm_low_enabled {
                alarm_enabled = true;
                sound = s.alarm_low_sound.clone();
            }
        } else if raw < s.thresh_low {
            color = Rgb::ORANGE;
            alarm_enabled = s.alarm_low_enabled;
            sound = s.alarm_low_sound.clone();
        } else if raw > s.thresh_extreme_high {
            color = Rgb::RED;
            if s.alarm_extreme_high_enabled {
                alarm_enabled = true;
                sound = s.alarm_extreme_high_sound.clone();
            } else if s.alarm_high_enabled {
                alarm_enabled = true;
                sound = s.alarm_high_sound.clone();
            }
        } else if raw > s.thresh_high {
            color = Rgb::ORANGE;
            alarm_enabled = s.alarm_high_enabled;
            sound = s.alarm_high_sound.clone();
        } else {
            self.glucose_color = Rgb::LIME;
            self.stop_alarm_sound();
            return;
        }
        self.glucose_color = color;

        // Snooze never silences an urgent low; only an explicit acknowledgement does.
        let now_l = now();
        let suppressed = if is_urgent_low {
            self.extreme_low_ack_until.is_some_and(|u| now_l < u)
        } else {
            self.snoozed_until.is_some_and(|u| now_l < u)
        };

        if alarm_enabled && !suppressed {
            self.play_alarm_sound(&sound);
            self.urgent_low_sounding = is_urgent_low;
        } else {
            self.stop_alarm_sound();
        }
    }

    fn play_alarm_sound(&mut self, path: &str) {
        if self.active_alarm_path.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(path))
            && (self.alarm_player.is_playing() || self.fallback_active)
        {
            return;
        }
        self.stop_alarm_sound();
        self.active_alarm_path = Some(path.to_string());

        if !path.is_empty() && std::path::Path::new(path).is_file() && self.alarm_player.play(path) {
            self.fallback_active = false;
            return;
        }
        // No / invalid custom sound: built-in sound, repeated by the clock timer until the alarm ends.
        self.fallback_active = true;
        self.beep_fallback();
    }

    fn beep_fallback(&mut self) {
        play_system_sound(SystemSound::Exclamation);
        self.last_fallback_beep = Instant::now();
    }

    fn stop_alarm_sound(&mut self) {
        self.alarm_player.stop();
        self.fallback_active = false;
        self.active_alarm_path = None;
        self.urgent_low_sounding = false;
    }

    // ---------------------------------------------------------------------------------------------
    // Stale data / signal loss
    // ---------------------------------------------------------------------------------------------

    fn is_reading_stale(&self) -> bool {
        self.last_glucose_time.is_some_and(|t| minutes_between(now(), t) >= STALE_MINUTES)
    }

    fn enter_stale_state(&mut self) {
        if !self.is_stale {
            self.is_stale = true;
            self.last_stale_beep = None;
            self.stop_alarm_sound(); // the old reading is no longer trustworthy; the signal-loss alert replaces it
        }
        self.glucose_color = Rgb::GRAY;

        let now_l = now();
        let snoozed = self.snoozed_until.is_some_and(|u| now_l < u);
        let beep_due = self.last_stale_beep.map_or(true, |t| minutes_between(now_l, t) >= STALE_BEEP_MINUTES);
        if !snoozed && beep_due {
            play_system_sound(SystemSound::Hand);
            self.last_stale_beep = Some(now_l);
        }
    }

    /// Runs every clock tick: detects a missing signal even when fetches keep failing or return old data.
    fn check_staleness(&mut self) {
        if !(self.dex_configured() || self.ns_is_glucose_source()) {
            return;
        }
        let reference = self.last_glucose_time.unwrap_or(self.monitor_start);
        if minutes_between(now(), reference) >= STALE_MINUTES {
            self.enter_stale_state();
        }
    }

    fn update_stats_text(&mut self) {
        let iob = if self.current_iob == "--" { "IOB: --".to_string() } else { format!("IOB: {}U", self.current_iob) };
        let cob = if self.current_cob == "--" { "COB: --".to_string() } else { format!("COB: {}g", self.current_cob) };
        self.stats_text = format!("Δ {}   {}   {}", self.current_delta, iob, cob);
    }

    fn update_source_texts(&mut self) {
        self.dex_source_text = if !self.dex_configured() {
            "Dexcom: not configured".into()
        } else if let Some(t) = self.dex_last_update {
            format!("Dexcom: {}", format_age(t))
        } else {
            "Dexcom: no data yet".into()
        };
        self.ns_source_text = if !self.ns_configured() {
            "Nightscout: not configured".into()
        } else if let Some(t) = self.ns_last_success {
            format!("Nightscout: {}", format_age(t))
        } else {
            "Nightscout: no data yet".into()
        };
    }

    fn update_last_updated_text(&mut self) {
        if self.is_error_state {
            return;
        }
        let Some(t) = self.last_glucose_time else {
            self.last_update_text = "Last update: Waiting for data...".into();
            return;
        };
        let elapsed = (now() - t).max(CDuration::zero());
        let minutes = elapsed.num_minutes();
        let approx = if self.time_estimated { "~" } else { "" };

        self.last_update_text = if self.is_stale {
            format!("No new reading for {minutes} mins!")
        } else if elapsed.num_seconds() < 60 {
            format!("Last update: {approx}Less than a minute ago")
        } else if minutes == 1 {
            format!("Last update: {approx}1 min ago")
        } else {
            format!("Last update: {approx}{minutes} mins ago")
        };
    }
}

fn post_done(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_FETCH_DONE, Default::default(), Default::default());
    }
}

fn format_signed(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.starts_with('-') { s } else { format!("+{s}") }
}

/// .NET "0.0#"
fn fmt_iob(v: f64) -> String {
    let s = format!("{v:.2}");
    if s.ends_with('0') { s[..s.len() - 1].to_string() } else { s }
}

/// .NET "0.#"
fn fmt_cob(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

fn format_age(t: DateTime<Local>) -> String {
    let elapsed = (now() - t).max(CDuration::zero());
    if elapsed.num_seconds() < 60 {
        return "<1 min ago".into();
    }
    let minutes = elapsed.num_minutes();
    if minutes < 60 {
        return if minutes == 1 { "1 min ago".into() } else { format!("{minutes} mins ago") };
    }
    let hours = minutes / 60;
    if hours >= 24 { format!("{}d ago", hours / 24) } else { format!("{hours}h ago") }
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
        let p = GetProcAddress(h, PCSTR(b"SetWindowCompositionAttribute ".as_ptr()))?;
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
