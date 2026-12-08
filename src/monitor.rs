//! Platform-neutral monitoring logic: fetching, glucose state, alarms, stale-signal detection and the
//! text shown in the widget. Shared by the Windows (Win32) and Linux (GTK) front ends.
//!
//! The monitor never touches a window. It records what the UI must do (`dirty`, `relayout`,
//! `first_load_event`) and the front end applies it after each call (see `App::sync`).

use crate::audio::{AlarmPlayer, SystemSound, play_system_sound};
use crate::dexcom::{DexcomData, DexcomService, DexcomStatus};
use crate::nightscout::{self, NightscoutData, NightscoutService};
use crate::settings::{AppSettings, MG_DL_PER_MMOL};
use chrono::{DateTime, Duration as CDuration, Local, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Called from worker threads when a fetch finished, so the UI thread can drain the results.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

// --- behaviour constants ---
const FETCH_TIMEOUT_SECONDS: u64 = 25;
const STALE_MINUTES: f64 = 20.0; // no new reading for this long = signal-loss alert
const STALE_BEEP_MINUTES: f64 = 5.0;
const ERROR_AFTER_FAILURES: u32 = 2; // transient failures tolerated before showing ERROR
const FALLBACK_BEEP_SECONDS: f64 = 4.0; // repeat interval of the built-in alarm sound
const NS_DATA_MAX_AGE_MINUTES: f64 = 10.0; // how long old Nightscout values are kept on failure
/// A Dexcom reading older than this makes Nightscout fetch glucose too, as a fallback source.
const DEX_FALLBACK_AFTER_MINUTES: f64 = 11.0;
/// Falling at least this fast (mg/dL per 5 minutes, about 3 mg/dL per minute) counts as "falling fast".
const FALLING_FAST_MGDL_PER_5MIN: f64 = -15.0;
/// How much reading history the trend graph shows.
pub const GRAPH_HOURS: i64 = 3;
/// Top and height of the trend graph in the expanded widget (DIPs, before UI scaling).
pub const GRAPH_TOP: f32 = 164.0;
pub const GRAPH_HEIGHT: f32 = 40.0;

/// One plotted reading: position as fractions of the graph box (x 0 = oldest, y 0 = top) and its colour.
pub struct GraphPoint {
    pub fx: f32,
    pub fy: f32,
    pub color: Rgb,
}

/// The trend graph, laid out independently of any drawing API.
pub struct Graph {
    pub points: Vec<GraphPoint>,
    /// Target range band (low..high threshold) as fractions of the height, top first.
    pub band: (f32, f32),
}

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
    /// The data, and whether glucose was requested from Nightscout.
    Ns(NightscoutData, bool),
}

/// Everything the widget shows, to tell whether a tick changed anything worth a repaint.
type Shown = (String, Rgb, String, String, String, String, bool);

pub struct Monitor {
    pub settings: AppSettings,
    wake: Waker,
    /// The UI should repaint.
    pub dirty: bool,
    /// The UI should recompute the window size (`true` = animate).
    pub relayout: Option<bool>,
    /// Set once after the first data arrives (the UI re-applies an expanded layout).
    pub first_load_event: bool,

    dex: Arc<Mutex<DexcomService>>,
    ns: Arc<Mutex<NightscoutService>>,
    dex_busy: Arc<AtomicBool>,
    ns_busy: Arc<AtomicBool>,
    tx: Sender<FetchMsg>,
    rx: Receiver<FetchMsg>,
    alarm_player: AlarmPlayer,

    pub loaded: bool,

    // --- low reservoir banner ---
    pub reservoir_units: Option<f64>,
    reservoir_text: String,
    banner_test: bool,
    pub banner_wanted: bool,

    // --- glucose / alarm state ---
    monitor_start: DateTime<Local>,
    last_glucose_time: Option<DateTime<Local>>,
    last_raw_reading_time: Option<DateTime<Local>>,
    time_estimated: bool,
    last_reading_mgdl: f64,
    snoozed_until: Option<DateTime<Local>>,
    extreme_low_ack_until: Option<DateTime<Local>>,
    urgent_low_sounding: bool,
    pub is_error_state: bool,
    error_flash_toggle: bool,
    is_stale: bool,
    last_stale_beep: Option<DateTime<Local>>,
    consecutive_failures: u32,
    is_first_load: bool,

    // --- Nightscout as a fallback glucose source while Dexcom fails ---
    dex_failures: u32,
    /// The reading shown came from Nightscout although Dexcom is configured.
    pub ns_fallback: bool,

    // --- trend alerts (falling fast / predicted low) ---
    last_trend_arrow: &'static str,
    last_delta_mgdl: Option<f64>,
    eventual_mgdl: f64,
    /// Banner text of the active trend alert.
    trend_alert: Option<String>,

    /// Recent readings (time, mg/dL), oldest first, for the trend graph.
    pub history: Vec<(DateTime<Local>, f64)>,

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

impl Monitor {
    pub fn new(settings: AppSettings, wake: Waker) -> Self {
        let (tx, rx) = channel();
        let t0 = Instant::now();
        Self {
            settings,
            wake,
            dirty: false,
            relayout: None,
            first_load_event: false,
            dex: Arc::new(Mutex::new(DexcomService::new())),
            ns: Arc::new(Mutex::new(NightscoutService::new())),
            dex_busy: Arc::new(AtomicBool::new(false)),
            ns_busy: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            alarm_player: AlarmPlayer::new(),
            loaded: false,
            reservoir_units: None,
            reservoir_text: String::new(),
            banner_test: false,
            banner_wanted: false,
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
            dex_failures: 0,
            ns_fallback: false,
            last_trend_arrow: "?",
            last_delta_mgdl: None,
            eventual_mgdl: 0.0,
            trend_alert: None,
            history: Vec::new(),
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


    /// Restores a snooze that was active when the app was last closed.
    pub fn restore_snooze(&mut self) {
        if let Some(until) = self.settings.snoozed_until() {
            if until > Utc::now() {
                self.snoozed_until = Some(until.with_timezone(&Local));
            }
        }
    }

    /// Starts monitoring (first fetch). Call once the window exists.
    pub fn begin(&mut self) {
        self.monitor_start = now();
        self.loaded = true;
        self.fetch_all(true);
    }

    /// Once-per-second work: stale-signal detection, status texts, repeating fallback beep, error flash.
    pub fn monitor_tick(&mut self) {
        let before = self.shown();
        self.check_staleness();
        self.update_source_texts();

        // A custom sound whose player gave up (undecodable file, no sound server): use the built-in sound.
        if self.active_alarm_path.is_some() && !self.fallback_active && !self.alarm_player.is_playing() {
            crate::log_line("[alarm] custom sound stopped playing; using the built-in sound");
            self.fallback_active = true;
            self.beep_fallback();
        }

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
        if self.shown() != before {
            self.dirty = true;
        }
    }

    /// Lays out the last `GRAPH_HOURS` of readings; `None` when there is nothing to draw.
    pub fn graph(&self) -> Option<Graph> {
        let end = now();
        let start = end - CDuration::hours(GRAPH_HOURS);
        let pts: Vec<_> = self.history.iter().filter(|(t, v)| *t >= start && *t <= end + CDuration::minutes(2) && *v > 0.0).collect();
        if pts.is_empty() || self.is_error_state {
            return None;
        }
        let s = &self.settings;
        let lo = pts.iter().map(|p| p.1).fold(s.thresh_extreme_low, f64::min).max(20.0) - 5.0;
        let hi = pts.iter().map(|p| p.1).fold(s.thresh_high + 40.0, f64::max).min(600.0) + 5.0;
        let fy = |v: f64| (1.0 - (v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
        let span = (end - start).num_milliseconds() as f64;
        let stale = self.is_stale;
        let points = pts
            .iter()
            .map(|(t, v)| GraphPoint {
                fx: ((*t - start).num_milliseconds() as f64 / span).clamp(0.0, 1.0) as f32,
                fy: fy(*v),
                color: if stale {
                    Rgb::GRAY
                } else if *v < s.thresh_extreme_low || *v > s.thresh_extreme_high {
                    Rgb::RED
                } else if *v < s.thresh_low || *v > s.thresh_high {
                    Rgb::ORANGE
                } else {
                    Rgb::LIME
                },
            })
            .collect();
        Some(Graph { points, band: (fy(s.thresh_high), fy(s.thresh_low)) })
    }

    fn shown(&self) -> Shown {
        (
            self.glucose_text.clone(),
            self.glucose_color,
            self.last_update_text.clone(),
            self.dex_source_text.clone(),
            self.ns_source_text.clone(),
            self.stats_text.clone(),
            self.banner_wanted,
        )
    }

    /// One or two lines for the tray icon's tooltip / title.
    pub fn tray_tip(&self) -> String {
        if !(self.dex_configured() || self.ns_configured()) {
            return "Dexcom / Nightscout Monitor: not configured".into();
        }
        if self.is_error_state {
            return format!("Glucose: ERROR\n{}", self.last_update_text);
        }
        if self.glucose_text == "..." {
            return "Glucose: connecting...".into();
        }
        let unit = if self.is_mmol() { "mmol/L" } else { "mg/dL" };
        let mut tip = format!("{} {unit}   \u{394} {}", self.glucose_text, self.current_delta);
        if let Some(t) = &self.trend_alert {
            tip.push_str(&format!("   {t}"));
        }
        tip.push('\n');
        tip.push_str(&self.last_update_text);
        tip
    }

    /// First half of "settings changed": a different account/server must not keep showing the old reading.
    pub fn settings_source_changed(&mut self, source_changed: bool) {
        if source_changed {
            self.reset_reading_state();
        }
    }

    /// Second half of "settings changed": re-evaluate the banner and fetch with the new settings.
    pub fn settings_applied(&mut self) {
        self.update_banner_state();
        self.fetch_all(true);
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

    pub fn banner_text(&self) -> String {
        if self.banner_test {
            "\u{26A0} Low Reservoir (test)".into()
        } else if let Some(t) = &self.trend_alert {
            format!("\u{26A0} {t}")
        } else if self.reservoir_text.is_empty() {
            "\u{26A0} Low Reservoir".into()
        } else {
            format!("\u{26A0} Low Reservoir: {}", self.reservoir_text)
        }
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
        self.dirty = true;
    }

    pub fn refresh(&mut self) {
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
        self.dex_failures = 0;
        self.ns_fallback = false;
        self.last_delta_mgdl = None;
        self.last_trend_arrow = "?";
        self.trend_alert = None;
        self.history.clear();
        self.dirty = true;
    }

    /// Re-evaluates whether the banner should be showing and animates the window if that changed.
    fn update_banner_state(&mut self) {
        let low = self.settings.reservoir_warning_enabled
            && self.reservoir_units.is_some_and(|u| u <= self.settings.reservoir_warning_units);
        let want = self.banner_test || low || self.trend_alert.is_some();
        if want != self.banner_wanted {
            self.banner_wanted = want;
            self.relayout = Some(self.loaded);
        }
        self.dirty = true;
    }

    pub fn set_banner_test(&mut self, active: bool) {
        self.banner_test = active;
        self.update_banner_state();
    }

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

        let (svc, busy, tx, wake) = (self.dex.clone(), self.dex_busy.clone(), self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECONDS);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut s = svc.lock().unwrap_or_else(|e| e.into_inner());
                s.get_latest_glucose(&user, &pass, &server, force, deadline)
            }))
            .unwrap_or_else(|_| DexcomData::fail(DexcomStatus::DataError, "Dexcom data error"));
            let _ = tx.send(FetchMsg::Dex(r));
            busy.store(false, Ordering::SeqCst);
            wake();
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
        let need_glucose = self.ns_wants_glucose();
        let (url, token) = (self.settings.nightscout_url.clone(), self.settings.nightscout_token.clone());
        let (low, high) = (self.settings.thresh_low, self.settings.thresh_high);
        let (svc, busy, tx, wake) = (self.ns.clone(), self.ns_busy.clone(), self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECONDS);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut s = svc.lock().unwrap_or_else(|e| e.into_inner());
                s.get_data(&url, &token, low, high, need_glucose, force, deadline)
            }));
            let data = r.unwrap_or_else(|_| nightscout::failed("Nightscout error"));
            let _ = tx.send(FetchMsg::Ns(data, need_glucose));
            busy.store(false, Ordering::SeqCst);
            wake();
        });
    }

    /// Nightscout fetches glucose when it is the only source, or as a fallback while Dexcom fails or lags.
    fn ns_wants_glucose(&self) -> bool {
        if !self.dex_configured() {
            return true;
        }
        // Not before Dexcom has answered at all: at startup it would only race Dexcom's own first reading.
        self.dex_failures > 0
            || self.dex_last_update.is_some_and(|t| minutes_between(now(), t) >= DEX_FALLBACK_AFTER_MINUTES)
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
                self.dex_failures = 0;
                // While Nightscout stands in, an older Dexcom reading must not replace a newer one.
                let older = self.ns_fallback
                    && matches!((r.timestamp, self.last_raw_reading_time), (Some(d), Some(n)) if d < n);
                if older {
                    self.dex_last_update = r.timestamp;
                } else {
                    self.consecutive_failures = 0;
                    self.ns_fallback = false;
                    self.history = r.history;
                    self.show_reading(r.value as f64, r.trend_arrow, r.delta, r.has_delta, r.timestamp);
                    self.dex_last_update = self.last_glucose_time;
                }
            }
            DexcomStatus::NotConfigured => {
                self.consecutive_failures = 0;
                if !self.ns_configured() {
                    self.show_unconfigured();
                }
            }
            _ if self.ns_fallback && !self.is_reading_stale() => {
                // Nightscout is supplying fresh readings: Dexcom's trouble shows only in its source line.
                self.dex_failures += 1;
            }
            DexcomStatus::AuthFailed | DexcomStatus::NoData => {
                self.dex_failures += 1;
                self.handle_glucose_failure(&r.error_message, true);
            }
            _ => {
                self.dex_failures += 1;
                self.handle_glucose_failure(&r.error_message, false);
            }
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
        self.eventual_mgdl = 0.0;
        self.update_stats_text();
        self.evaluate_trend_alerts();
        self.update_banner_state();
        self.dirty = true;
    }

    fn apply_nightscout_result(&mut self, data: NightscoutData, requested_glucose: bool) {
        let is_glucose_source = requested_glucose && !self.dex_configured();
        let fallback = requested_glucose && self.dex_configured();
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

            self.eventual_mgdl = data.eventual_mgdl;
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
                    self.history = data.history;
                    self.show_reading(data.sgv, data.trend_arrow, data.delta, data.has_delta, data.timestamp);
                } else {
                    self.handle_glucose_failure("No Nightscout glucose data", false);
                }
            } else if fallback && data.has_glucose && (self.ns_reading_is_newer(data.timestamp) || self.is_error_state) {
                // Dexcom is failing or behind: show Nightscout's reading when it is newer than the one shown.
                self.consecutive_failures = 0;
                self.ns_fallback = true;
                self.history = data.history;
                self.show_reading(data.sgv, data.trend_arrow, data.delta, data.has_delta, data.timestamp);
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
                self.eventual_mgdl = 0.0;
                self.hardware_text = data.error_message.clone();
            }
            if is_glucose_source {
                self.handle_glucose_failure(&data.error_message, false);
            }
        }
        self.finish_update();
    }

    /// A Nightscout reading with a known time that is newer than the one shown.
    fn ns_reading_is_newer(&self, ts: Option<DateTime<Local>>) -> bool {
        match (ts, self.last_raw_reading_time) {
            (Some(t), Some(shown)) => t > shown,
            (Some(_), None) => true,
            _ => false,
        }
    }

    fn finish_update(&mut self) {
        self.evaluate_trend_alerts();
        self.update_stats_text();
        self.update_source_texts();
        if !self.is_error_state {
            self.update_last_updated_text();
        }
        self.update_banner_state();
        if self.is_first_load {
            self.is_first_load = false;
            self.first_load_event = true;
        }
        self.dirty = true;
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
        trend_arrow: &'static str,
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
        self.last_trend_arrow = trend_arrow;
        self.last_delta_mgdl = has_delta.then_some(delta_mgdl);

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

    /// "Falling fast" and "predicted low" early warnings: a banner plus one warning sound per episode. They only
    /// apply while the reading is still at or above the low threshold (below it the low alarm takes over).
    fn evaluate_trend_alerts(&mut self) {
        let v = self.last_reading_mgdl;
        let s = &self.settings;
        let usable = v > 0.0 && !self.is_stale && !self.is_error_state && v >= s.thresh_low;
        let falling = usable
            && s.alarm_falling_fast_enabled
            && (self.last_trend_arrow == "\u{21CA}" || self.last_delta_mgdl.is_some_and(|d| d <= FALLING_FAST_MGDL_PER_5MIN));
        let predicted = usable && s.alarm_predicted_low_enabled && self.eventual_mgdl > 0.0 && self.eventual_mgdl < s.thresh_low;

        let alert = if falling {
            Some("Falling fast".to_string())
        } else if predicted {
            let p = if self.is_mmol() {
                format!("{:.1}", self.eventual_mgdl / MG_DL_PER_MMOL)
            } else {
                format!("{:.0}", self.eventual_mgdl.round())
            };
            Some(format!("Predicted low: {p}"))
        } else {
            None
        };

        let started = alert.is_some() && self.trend_alert.is_none();
        let snoozed = self.snoozed_until.is_some_and(|u| now() < u);
        if started && !snoozed && self.active_alarm_path.is_none() {
            play_system_sound(SystemSound::Exclamation);
        }
        if alert != self.trend_alert {
            self.trend_alert = alert;
            self.update_banner_state();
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

    pub fn stop_alarm_sound(&mut self) {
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

        let via = if self.ns_fallback { " (via NS)" } else { "" };
        self.last_update_text = if self.is_stale {
            format!("No new reading for {minutes} mins!")
        } else if elapsed.num_seconds() < 60 {
            format!("Last update: {approx}Less than a minute ago{via}")
        } else if minutes == 1 {
            format!("Last update: {approx}1 min ago{via}")
        } else {
            format!("Last update: {approx}{minutes} mins ago{via}")
        };
    }
}

/// "+3", "-0.4"; a value that rounds to zero is shown as "+0" / "+0.0", never "-0".
fn format_signed(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match s.strip_prefix('-') {
        Some(rest) if rest.chars().all(|c| c == '0' || c == '.') => format!("+{rest}"),
        Some(_) => s,
        None => format!("+{s}"),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_never_negative_zero() {
        assert_eq!(format_signed(-0.3, 0), "+0");
        assert_eq!(format_signed(-0.04, 1), "+0.0");
        assert_eq!(format_signed(-0.6, 0), "-1");
        assert_eq!(format_signed(2.0, 0), "+2");
        assert_eq!(fmt_iob(1.5), "1.5");
        assert_eq!(fmt_cob(12.0), "12");
    }
}
