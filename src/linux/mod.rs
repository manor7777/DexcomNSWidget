//! Linux front end (GTK 3 + Cairo/Pango). The monitoring and alarm logic is shared with Windows in `monitor.rs`.
//!
//! The widget runs through XWayland when available (`GDK_BACKEND=x11,wayland`), because plain Wayland
//! clients cannot stay on top of other windows or remember their position.

mod autostart;
mod dialog;
mod draw;
mod tray;

use crate::monitor::{Monitor, Waker};
use crate::settings::{self, AppSettings};
use draw::View;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

pub const BANNER_HEIGHT: f32 = 20.0;
pub const BASE_WIDTH: f32 = 205.0;
pub const COLLAPSED_HEIGHT: f32 = 96.0;
/// Room for the details, the source lines and the trend graph below them.
pub const EXPANDED_HEIGHT: f32 = crate::monitor::GRAPH_TOP + crate::monitor::GRAPH_HEIGHT + 8.0;
const ANIM_DURATION_MS: f64 = 320.0;
const FADE_DURATION_MS: f64 = 1000.0;
const APP_ID: &str = "io.github.manor7777.DexNSViewer";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Rgb,
    Magnifier,
    Snooze,
    Refresh,
    Settings,
    ResetPos,
    ToggleVisible,
    Exit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Api = 0,
    Clock,
    Rgb,
    Anim,
    Fade,
    Pos,
}

pub struct UiApp {
    pub mon: Monitor,
    pub window: gtk::Window,
    pub area: gtk::DrawingArea,
    pub application: gtk::Application,
    pub view: View,
    tray: Option<tray::TrayHandle>,
    tray_state: Option<tray::TrayState>,
    timer_gen: [u64; 6],
    next_gen: u64,
    wayland: bool,

    anim_start: Instant,
    anim_start_height: f32,
    anim_target_height: f32,
    anim_running: bool,
    rgb_start: Instant,
    fade_start: Instant,
    banner_start_frac: f32,
    banner_target_frac: f32,
}

impl Deref for UiApp {
    type Target = Monitor;
    fn deref(&self) -> &Monitor {
        &self.mon
    }
}
impl DerefMut for UiApp {
    fn deref_mut(&mut self) -> &mut Monitor {
        &mut self.mon
    }
}

thread_local! {
    static APP: RefCell<Option<UiApp>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state. `None` if the state is currently borrowed (re-entrant call) or `f` panicked:
/// a panic in one handler must not kill the monitor (and its alarms).
pub fn with_app<R>(f: impl FnOnce(&mut UiApp) -> R) -> Option<R> {
    let r = catch_unwind(AssertUnwindSafe(|| {
        APP.with(|c| {
            let mut g = c.try_borrow_mut().ok()?;
            let a = g.as_mut()?;
            let r = f(a);
            a.sync();
            Some(r)
        })
    }));
    match r {
        Ok(v) => v,
        Err(_) => {
            crate::log_line("[UI thread] panic in handler");
            crate::audio::play_system_sound(crate::audio::SystemSound::Hand);
            None
        }
    }
}

fn source_key(s: &AppSettings) -> String {
    format!("{}|{}|{}|{}|{}", s.dexcom_username, s.dexcom_password, s.dexcom_server, s.nightscout_url, s.nightscout_token)
}

pub fn run() {
    // Prefer X11 (XWayland on Wayland sessions): always-on-top and window positions only work there.
    if std::env::var_os("GDK_BACKEND").is_none() {
        // SAFETY: single-threaded at this point, before GTK starts.
        unsafe { std::env::set_var("GDK_BACKEND", "x11,wayland") };
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        let path = args.get(i + 1).cloned().unwrap_or_else(|| "widget.png".into());
        let expanded = args.iter().any(|a| a == "--expanded");
        screenshot(&path, expanded);
        return;
    }

    let application = gtk::Application::new(Some(APP_ID), Default::default());
    application.connect_activate(|app| {
        if APP.with(|c| c.borrow().is_some()) {
            // Second launch: bring the existing widget back.
            with_app(|a| a.show());
            return;
        }
        let r = catch_unwind(AssertUnwindSafe(|| build(app)));
        if r.is_err() {
            let msg = format!(
                "The glucose monitor failed to start. GLUCOSE ALARMS ARE NOT ACTIVE. Details: {}",
                settings::data_folder().join("error.log").display()
            );
            eprintln!("{msg}");
            let _ = std::process::Command::new("notify-send").args(["-u", "critical", "Glucose monitor stopped", &msg]).status();
            app.quit();
        }
    });
    // Keep running even while the widget is hidden to the tray.
    std::mem::forget(application.hold());
    application.run_with_args::<&str>(&[]);
}

fn build(app: &gtk::Application) {
    let settings = AppSettings::load();
    autostart::refresh_path();

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_application(Some(app));
    window.set_title("Dexcom / Nightscout Viewer");
    window.set_decorated(false);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_app_paintable(true);
    window.set_resizable(false);
    window.set_icon_name(Some("dexns-viewer"));
    window.set_keep_above(settings.top_most);
    window.set_accept_focus(false);
    let mut composited = false;
    if let Some(screen) = WidgetExt::screen(&window) {
        if let Some(visual) = screen.rgba_visual() {
            window.set_visual(Some(&visual));
            composited = screen.is_composited();
        }
    }

    let area = gtk::DrawingArea::new();
    area.add_events(
        gdk::EventMask::POINTER_MOTION_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK,
    );
    window.add(&area);

    let wayland = window.display().type_().name().contains("Wayland");

    // Fetch results arrive on worker threads; wake the UI thread to apply them.
    let wake: Waker = std::sync::Arc::new(|| {
        glib::MainContext::default().invoke(|| {
            with_app(|a| a.mon.drain_fetch_results());
        });
    });

    let t0 = Instant::now();
    let ui = UiApp {
        mon: Monitor::new(settings, wake),
        window: window.clone(),
        area: area.clone(),
        application: app.clone(),
        view: View {
            w: 1.0,
            h: 1.0,
            ui_scale: 1.0,
            fade_alpha: 0.0,
            rgb_hue: 0.0,
            banner_frac: 0.0,
            mouse_pos: (-1000.0, -1000.0),
            is_mouse_over: false,
            is_expanded: false,
            is_hover_expanded: false,
            composited,
        },
        tray: None,
        tray_state: None,
        timer_gen: [0; 6],
        next_gen: 1,
        wayland,
        anim_start: t0,
        anim_start_height: COLLAPSED_HEIGHT,
        anim_target_height: COLLAPSED_HEIGHT,
        anim_running: false,
        rgb_start: t0,
        fade_start: t0,
        banner_start_frac: 0.0,
        banner_target_frac: 0.0,
    };
    APP.with(|c| *c.borrow_mut() = Some(ui));

    // --- signals ---
    area.connect_draw(|_, cr| {
        with_app(|a| {
            if let Err(e) = draw::paint(cr, &a.mon, &a.view) {
                crate::log_line(&format!("[render] {e}"));
            }
        });
        glib::Propagation::Proceed
    });
    area.connect_motion_notify_event(|_, ev| {
        let (x, y) = ev.position();
        with_app(|a| a.on_mouse_move(x as f32, y as f32));
        glib::Propagation::Proceed
    });
    area.connect_leave_notify_event(|_, _| {
        with_app(|a| a.on_mouse_leave());
        glib::Propagation::Proceed
    });
    {
        let window = window.clone();
        area.connect_button_press_event(move |_, ev| {
            let (x, y) = ev.position();
            match ev.button() {
                1 => {
                    let drag = with_app(|a| a.on_left_down(x as f32, y as f32)).unwrap_or(false);
                    if drag {
                        let (rx, ry) = ev.root();
                        window.begin_move_drag(1, rx as i32, ry as i32, ev.time());
                    }
                }
                3 => show_context_menu(ev),
                _ => {}
            }
            glib::Propagation::Stop
        });
    }
    window.connect_configure_event(|_, _| {
        with_app(|a| a.on_moved());
        false
    });
    window.connect_delete_event(|_, _| {
        run_command(Cmd::Exit);
        glib::Propagation::Stop
    });

    // --- start ---
    with_app(|a| a.on_load());
    let tray = tray::spawn();
    with_app(|a| {
        a.tray = tray;
        a.window.show_all();
        a.update_tray();
    });
}

fn show_context_menu(ev: &gdk::EventButton) {
    let Some((rgb, mag, snooze)) = with_app(|a| (a.settings.rgb_mode_enabled, a.settings.magnifier_enabled, a.snooze_menu_text())) else {
        return;
    };
    let menu = gtk::Menu::new();
    let add = |label: &str, cmd: Cmd, checked: Option<bool>| {
        let item: gtk::MenuItem = match checked {
            Some(c) => {
                let it = gtk::CheckMenuItem::with_label(label);
                it.set_active(c);
                it.upcast()
            }
            None => gtk::MenuItem::with_label(label),
        };
        item.connect_activate(move |_| run_command(cmd));
        menu.append(&item);
    };
    add("Classy RGB Glow", Cmd::Rgb, Some(rgb));
    add("Magnifier Lens", Cmd::Magnifier, Some(mag));
    menu.append(&gtk::SeparatorMenuItem::new());
    add(&snooze, Cmd::Snooze, None);
    menu.append(&gtk::SeparatorMenuItem::new());
    add("Refresh Data", Cmd::Refresh, None);
    menu.append(&gtk::SeparatorMenuItem::new());
    add("Settings", Cmd::Settings, None);
    add("Reset Window Position", Cmd::ResetPos, None);
    menu.append(&gtk::SeparatorMenuItem::new());
    add("Exit", Cmd::Exit, None);
    menu.show_all();
    menu.popup_at_pointer(Some(ev));
}

/// Runs a menu command. Always called from the GTK main thread, never while the app state is borrowed.
pub fn run_command(cmd: Cmd) {
    match cmd {
        Cmd::Rgb => {
            with_app(|a| a.toggle_rgb());
        }
        Cmd::Magnifier => {
            with_app(|a| a.toggle_magnifier());
        }
        Cmd::Snooze => {
            with_app(|a| a.mon.toggle_snooze());
        }
        Cmd::Refresh => {
            with_app(|a| a.mon.refresh());
        }
        Cmd::Settings => open_settings(),
        Cmd::ResetPos => {
            with_app(|a| a.reset_position());
        }
        Cmd::ToggleVisible => {
            with_app(|a| a.toggle_visible());
        }
        Cmd::Exit => {
            let app = with_app(|a| {
                a.on_close();
                a.application.clone()
            });
            if let Some(app) = app {
                app.quit();
            }
        }
    }
}

fn open_settings() {
    let Some((current, parent)) = with_app(|a| (a.settings.clone(), a.window.is_visible().then(|| a.window.clone()))) else { return };
    let before = source_key(&current);

    let result = dialog::show(parent.as_ref(), current, |active| {
        with_app(|a| a.mon.set_banner_test(active));
    });
    with_app(|a| a.mon.set_banner_test(false));

    if let Some(mut new) = result {
        with_app(|a| {
            // Fields the main window owns while the dialog is open stay as they are now.
            new.window_x = a.settings.window_x;
            new.window_y = a.settings.window_y;
            new.is_expanded = a.settings.is_expanded;
            new.snoozed_until_utc = a.settings.snoozed_until_utc.clone();
            let changed = source_key(&new) != before;
            a.settings = new;
            a.settings.save();
            a.settings_changed(changed);
        });
    }
}

// -------------------------------------------------------------------------------------------------

impl UiApp {
    /// Applies what the monitor asked for (repaint / relayout).
    fn sync(&mut self) {
        if let Some(animate) = self.mon.relayout.take() {
            self.apply_scaling(animate);
        }
        if std::mem::take(&mut self.mon.first_load_event) && self.view.is_expanded {
            self.apply_scaling(true);
        }
        if std::mem::take(&mut self.mon.dirty) {
            self.area.queue_draw();
        }
    }

    fn invalidate(&self) {
        self.area.queue_draw();
    }

    fn set_timer(&mut self, t: Timer, ms: u64) {
        let gen_id = self.next_gen;
        self.next_gen += 1;
        self.timer_gen[t as usize] = gen_id;
        glib::timeout_add_local(Duration::from_millis(ms), move || {
            let alive = APP.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|a| a.timer_gen[t as usize] == gen_id)));
            if alive == Some(false) {
                return glib::ControlFlow::Break;
            }
            with_app(|a| a.on_timer(t));
            glib::ControlFlow::Continue
        });
    }

    fn kill_timer(&mut self, t: Timer) {
        self.timer_gen[t as usize] = 0;
    }

    fn refresh_interval_ms(&self) -> u64 {
        self.settings.refresh_interval_seconds.max(settings::MIN_REFRESH_SECONDS) as u64 * 1000
    }

    fn on_load(&mut self) {
        self.view.ui_scale = self.settings.ui_scale;
        self.view.is_expanded = false;
        self.apply_scaling(false);
        self.view.is_expanded = self.settings.is_expanded;

        self.set_timer(Timer::Api, self.refresh_interval_ms());
        if self.settings.rgb_mode_enabled {
            self.rgb_start = Instant::now();
            self.set_timer(Timer::Rgb, 30);
        }
        self.mon.restore_snooze();

        let placed = match (self.settings.window_x, self.settings.window_y) {
            (Some(x), Some(y)) if !self.wayland && self.on_some_monitor(x + 10, y + 10) => {
                self.window.move_(x, y);
                true
            }
            _ => false,
        };
        if !placed {
            self.center_on_screen();
        }

        self.fade_start = Instant::now();
        self.set_timer(Timer::Fade, 15);
        self.set_timer(Timer::Clock, 1000);
        self.mon.begin();
    }

    fn work_areas(&self) -> Vec<gdk::Rectangle> {
        let display = self.window.display();
        (0..display.n_monitors()).filter_map(|i| display.monitor(i)).map(|m| m.workarea()).collect()
    }

    fn on_some_monitor(&self, x: i32, y: i32) -> bool {
        self.work_areas().iter().any(|r| x >= r.x() && x < r.x() + r.width() && y >= r.y() && y < r.y() + r.height())
    }

    fn center_on_screen(&mut self) {
        let display = self.window.display();
        let area = display.primary_monitor().or_else(|| display.monitor(0)).map(|m| m.workarea());
        let (w, h) = (self.view.w as i32, self.view.h as i32);
        match area {
            Some(r) => self.window.move_(r.x() + (r.width() - w) / 2, r.y() + (r.height() - h) / 2),
            None => self.window.set_position(gtk::WindowPosition::Center),
        }
    }

    fn reset_position(&mut self) {
        self.center_on_screen();
        self.save_window_position();
    }

    fn on_moved(&mut self) {
        if self.mon.loaded && !self.wayland {
            // One-shot, restarted on every move: the position is written once the window stops moving.
            self.set_timer(Timer::Pos, 800);
        }
    }

    fn save_window_position(&mut self) {
        if self.wayland || !self.window.is_visible() {
            return;
        }
        let (x, y) = self.window.position();
        self.settings.window_x = Some(x);
        self.settings.window_y = Some(y);
        self.settings.save();
    }

    fn on_close(&mut self) {
        if self.mon.loaded {
            self.save_window_position();
        }
        self.mon.stop_alarm_sound();
        for t in [Timer::Api, Timer::Clock, Timer::Rgb, Timer::Anim, Timer::Fade, Timer::Pos] {
            self.kill_timer(t);
        }
        self.tray = None;
    }

    fn show(&mut self) {
        self.window.show();
        self.window.present();
    }

    fn toggle_visible(&mut self) {
        // Without a tray icon there would be no way to get a hidden widget back.
        if self.window.is_visible() && self.tray.is_some() {
            self.window.hide();
        } else {
            self.show();
        }
    }

    // --- sizing / animation ---

    fn set_size(&mut self, w: i32, h: i32) {
        self.view.w = w as f32;
        self.view.h = h as f32;
        self.area.set_size_request(w, h);
        self.window.resize(w, h);
        self.invalidate();
    }

    fn apply_scaling(&mut self, animate: bool) {
        let factor = self.settings.ui_scale.clamp(0.8, 3.0);
        self.view.ui_scale = self.settings.ui_scale;
        let show_details = self.view.is_expanded || self.view.is_hover_expanded;
        let target_h = ((if show_details { EXPANDED_HEIGHT } else { COLLAPSED_HEIGHT })
            + if self.mon.banner_wanted { BANNER_HEIGHT } else { 0.0 })
            * factor;
        let w = (BASE_WIDTH * factor).round() as i32;

        if animate {
            // Width changes immediately, height animates.
            let h_now = (self.view.h as i32).max(1);
            self.set_size(w, h_now);
            self.start_height_animation(target_h);
        } else {
            let t = if self.mon.banner_wanted { 1.0 } else { 0.0 };
            self.view.banner_frac = t;
            self.banner_start_frac = t;
            self.banner_target_frac = t;
            self.anim_running = false;
            self.kill_timer(Timer::Anim);
            self.set_size(w, target_h.round() as i32);
        }
    }

    fn start_height_animation(&mut self, target_h: f32) {
        self.anim_start_height = self.view.h;
        self.anim_target_height = target_h;
        self.banner_start_frac = self.view.banner_frac;
        self.banner_target_frac = if self.mon.banner_wanted { 1.0 } else { 0.0 };
        if (self.anim_start_height - self.anim_target_height).abs() > 1.0 {
            self.anim_start = Instant::now();
            self.anim_running = true;
            self.set_timer(Timer::Anim, 12);
        } else {
            self.view.banner_frac = self.banner_target_frac;
            let w = self.view.w as i32;
            self.set_size(w, self.anim_target_height.round() as i32);
        }
    }

    fn anim_tick(&mut self) {
        let t = (self.anim_start.elapsed().as_secs_f64() * 1000.0 / ANIM_DURATION_MS).min(1.0) as f32;
        let ease = if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
        let new_h = self.anim_start_height + (self.anim_target_height - self.anim_start_height) * ease;
        self.view.banner_frac = self.banner_start_frac + (self.banner_target_frac - self.banner_start_frac) * ease;
        let w = self.view.w as i32;
        self.set_size(w, new_h.round() as i32);
        if t >= 1.0 {
            self.anim_running = false;
            self.kill_timer(Timer::Anim);
            self.view.banner_frac = self.banner_target_frac;
            self.set_size(w, self.anim_target_height.round() as i32);
        }
    }

    fn fade_tick(&mut self) {
        let t = (self.fade_start.elapsed().as_secs_f64() * 1000.0 / FADE_DURATION_MS).min(1.0) as f32;
        self.view.fade_alpha = t;
        self.invalidate();
        if t >= 1.0 {
            self.kill_timer(Timer::Fade);
        }
    }

    fn on_timer(&mut self, t: Timer) {
        match t {
            Timer::Api => self.mon.fetch_all(false),
            Timer::Clock => {
                self.mon.monitor_tick();
                self.update_tray();
            }
            Timer::Rgb => {
                if !self.window.is_visible() {
                    return;
                }
                self.view.rgb_hue = (self.rgb_start.elapsed().as_secs_f32() * 40.0) % 360.0;
                self.invalidate();
            }
            Timer::Anim => self.anim_tick(),
            Timer::Fade => self.fade_tick(),
            Timer::Pos => {
                self.kill_timer(Timer::Pos);
                self.save_window_position();
            }
        }
    }

    // --- mouse ---

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        self.view.is_mouse_over = true;
        self.view.mouse_pos = (x, y);
        let over = self.view.over_expand_button();
        if over != self.view.is_hover_expanded {
            self.view.is_hover_expanded = over;
            self.apply_scaling(true);
        } else if self.settings.magnifier_enabled {
            self.invalidate();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.view.is_mouse_over = false;
        self.view.mouse_pos = (-1000.0, -1000.0);
        if self.view.is_hover_expanded {
            self.view.is_hover_expanded = false;
            self.apply_scaling(true);
        }
        self.invalidate();
    }

    /// Returns true if the click should start dragging the window.
    fn on_left_down(&mut self, x: f32, y: f32) -> bool {
        self.view.mouse_pos = (x, y);
        if self.view.over_expand_button() {
            self.view.is_expanded = !self.view.is_expanded;
            self.settings.is_expanded = self.view.is_expanded;
            self.settings.save();
            self.apply_scaling(true);
            return false;
        }
        true
    }

    // --- menu actions ---

    fn toggle_rgb(&mut self) {
        self.settings.rgb_mode_enabled = !self.settings.rgb_mode_enabled;
        self.settings.save();
        if self.settings.rgb_mode_enabled {
            self.rgb_start = Instant::now();
            self.set_timer(Timer::Rgb, 30);
        } else {
            self.kill_timer(Timer::Rgb);
            self.invalidate();
        }
    }

    fn toggle_magnifier(&mut self) {
        self.settings.magnifier_enabled = !self.settings.magnifier_enabled;
        self.settings.save();
        self.invalidate();
    }

    fn settings_changed(&mut self, source_changed: bool) {
        self.mon.settings_source_changed(source_changed);
        self.window.set_keep_above(self.settings.top_most);
        self.apply_scaling(false);
        self.kill_timer(Timer::Rgb);
        if self.settings.rgb_mode_enabled {
            self.rgb_start = Instant::now();
            self.set_timer(Timer::Rgb, 30);
        }
        self.set_timer(Timer::Api, self.refresh_interval_ms());
        self.mon.settings_applied();
    }

    /// Pushes menu state (checkmarks, snooze text) to the tray icon when it changed.
    fn update_tray(&mut self) {
        let state = tray::TrayState {
            rgb: self.settings.rgb_mode_enabled,
            magnifier: self.settings.magnifier_enabled,
            snooze: self.mon.snooze_menu_text(),
            tip: self.mon.tray_tip(),
        };
        if self.tray_state.as_ref() == Some(&state) {
            return;
        }
        if let Some(t) = &self.tray {
            let s = state.clone();
            t.update(move |tr| tr.state = s);
        }
        self.tray_state = Some(state);
    }
}

// -------------------------------------------------------------------------------------------------
// Offscreen rendering for screenshots: `dexns-viewer --screenshot out.png [--expanded]`
// -------------------------------------------------------------------------------------------------

fn screenshot(path: &str, expanded: bool) {
    use crate::monitor::Rgb;
    let noop: Waker = std::sync::Arc::new(|| {});
    let mut m = Monitor::new(AppSettings::default(), noop);
    m.glucose_text = "12.0 \u{2192}".into();
    m.glucose_color = Rgb::ORANGE;
    m.stats_text = "\u{394} -0.3   IOB: 10.55U   COB: 0g".into();
    m.hardware_text = "Reservoir: 95 U   Pump: 100%".into();
    m.pred_text = "Predicted: 7.5".into();
    m.tir_text = "TIR: 73%".into();
    m.insulin_text = "Insulin: Ultra-Rapid (Lyumjev)".into();
    m.last_update_text = "Last update: 2 mins ago".into();
    m.dex_source_text = "Dexcom: 2 mins ago".into();
    m.ns_source_text = "Nightscout: <1 min ago".into();
    // A gentle rise into the high range over the last three hours, for the trend graph.
    let now = chrono::Local::now();
    m.history = (0..36)
        .map(|i| {
            let t = now - chrono::Duration::minutes(5 * (35 - i));
            (t, 120.0 + 100.0 * ((i as f64) / 35.0).powf(1.6) + 8.0 * ((i as f64) * 0.7).sin())
        })
        .collect();
    let h = if expanded { EXPANDED_HEIGHT } else { COLLAPSED_HEIGHT };
    let v = View {
        w: BASE_WIDTH,
        h,
        ui_scale: 1.0,
        fade_alpha: 1.0,
        rgb_hue: 0.0,
        banner_frac: 0.0,
        mouse_pos: (-1000.0, -1000.0),
        is_mouse_over: false,
        is_expanded: expanded,
        is_hover_expanded: false,
        composited: true,
    };
    let scale = 2;
    let surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, BASE_WIDTH as i32 * scale, h as i32 * scale).expect("surface");
    {
        let cr = gtk::cairo::Context::new(&surf).expect("cairo");
        cr.scale(scale as f64, scale as f64);
        // Dark backdrop so the translucent widget is visible in the PNG.
        cr.set_source_rgb(0.12, 0.12, 0.14);
        cr.paint().ok();
        draw::paint(&cr, &m, &v).expect("paint");
    }
    let mut f = std::fs::File::create(path).expect("create png");
    surf.write_to_png(&mut f).expect("write png");
}
