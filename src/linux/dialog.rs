//! Settings dialog (GTK): a notebook with the same four pages as the Windows version
//! (Sources, Display, Alarms, System).

use super::autostart;
use crate::audio::AlarmPlayer;
use crate::nightscout;
use crate::settings::{self, AppSettings, MG_DL_PER_MMOL};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn warn(parent: &gtk::Dialog, title: &str, text: &str) {
    let m = gtk::MessageDialog::new(Some(parent), gtk::DialogFlags::MODAL, gtk::MessageType::Warning, gtk::ButtonsType::Ok, text);
    m.set_title(title);
    m.run();
    m.close();
}

/// A page: vertical stack of titled cards, each a grid of "label + sub-label | control" rows.
struct Page {
    root: gtk::Box,
}

impl Page {
    fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_border_width(16);
        Self { root }
    }
    fn heading(&self, text: &str) {
        let l = gtk::Label::new(None);
        l.set_markup(&format!("<b>{}</b>", glib_escape(text)));
        l.set_xalign(0.0);
        self.root.pack_start(&l, false, false, 4);
    }
    fn grid(&self) -> gtk::Grid {
        let g = gtk::Grid::new();
        g.set_row_spacing(10);
        g.set_column_spacing(16);
        self.root.pack_start(&g, false, false, 0);
        g
    }
}

fn glib_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn row(grid: &gtk::Grid, r: i32, title: &str, sub: &str, w: &impl IsA<gtk::Widget>) {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let t = gtk::Label::new(Some(title));
    t.set_xalign(0.0);
    b.pack_start(&t, false, false, 0);
    if !sub.is_empty() {
        let s = gtk::Label::new(None);
        s.set_markup(&format!("<small>{}</small>", glib_escape(sub)));
        s.set_xalign(0.0);
        s.style_context().add_class("dim-label");
        b.pack_start(&s, false, false, 0);
    }
    b.set_hexpand(true);
    grid.attach(&b, 0, r, 1, 1);
    w.set_valign(gtk::Align::Center);
    w.set_halign(gtk::Align::End);
    grid.attach(w, 1, r, 1, 1);
}

fn entry(text: &str, password: bool, width: i32) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_text(text);
    e.set_width_chars(width);
    if password {
        e.set_visibility(false);
        e.set_input_purpose(gtk::InputPurpose::Password);
    }
    e
}

fn spin(min: f64, max: f64, step: f64, digits: u32, v: f64) -> gtk::SpinButton {
    let s = gtk::SpinButton::with_range(min, max, step);
    s.set_digits(digits);
    s.set_value(v);
    s.set_numeric(true);
    s
}

fn switch(on: bool) -> gtk::Switch {
    let s = gtk::Switch::new();
    s.set_active(on);
    s
}

fn combo(items: &[&str], active: u32) -> gtk::ComboBoxText {
    let c = gtk::ComboBoxText::new();
    for i in items {
        c.append_text(i);
    }
    c.set_active(Some(active));
    c
}

/// Shows the dialog modally. Returns the edited settings if the user pressed Save.
pub fn show(parent: Option<&gtk::Window>, settings: AppSettings, test_banner: impl Fn(bool) + 'static) -> Option<AppSettings> {
    let s = settings.clone();
    let dlg = gtk::Dialog::new();
    dlg.set_title("Settings");
    dlg.set_modal(true);
    dlg.set_transient_for(parent);
    dlg.set_default_size(560, 520);
    dlg.add_button("Cancel", gtk::ResponseType::Cancel);
    dlg.add_button("Save", gtk::ResponseType::Accept);
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.set_keep_above(parent.is_none());

    let nb = gtk::Notebook::new();
    nb.set_tab_pos(gtk::PositionType::Left);
    dlg.content_area().pack_start(&nb, true, true, 0);

    // --- Sources ---
    let p = Page::new();
    p.heading("Dexcom Share");
    let g = p.grid();
    let e_user = entry(&s.dexcom_username, false, 28);
    let e_pass = entry(&s.dexcom_password, true, 28);
    let c_region = combo(&["EU", "US"], if s.dexcom_server.eq_ignore_ascii_case("US") { 1 } else { 0 });
    row(&g, 0, "Username", "Your Dexcom account name", &e_user);
    row(&g, 1, "Password", "", &e_pass);
    row(&g, 2, "Region", "Which Dexcom Share server to use", &c_region);
    p.heading("Nightscout");
    let g = p.grid();
    let e_nsurl = entry(&s.nightscout_url, false, 28);
    let e_nstoken = entry(&s.nightscout_token, true, 28);
    row(&g, 0, "Site address", "https://your-site.example.com", &e_nsurl);
    row(&g, 1, "API secret or token", "Only needed for private sites", &e_nstoken);
    nb.append_page(&p.root, Some(&gtk::Label::new(Some("Sources"))));

    // --- Display ---
    let p = Page::new();
    let g = p.grid();
    let display_mmol = Rc::new(Cell::new(s.is_mmol()));
    let c_unit = combo(&["mmol/L", "mg/dL"], if s.is_mmol() { 0 } else { 1 });
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.8, 3.0, 0.05);
    scale.set_value(s.ui_scale as f64);
    scale.set_size_request(220, -1);
    scale.set_digits(2);
    let sp_refresh = spin(settings::MIN_REFRESH_SECONDS as f64, settings::MAX_REFRESH_SECONDS as f64, 1.0, 0, s.refresh_interval_seconds as f64);
    let sp_snooze = spin(1.0, 720.0, 1.0, 0, s.snooze_minutes.max(1) as f64);
    row(&g, 0, "Glucose unit", "Used everywhere in the widget", &c_unit);
    row(&g, 1, "Interface scale", "Size of the floating widget", &scale);
    row(&g, 2, "Refresh interval", "Seconds between checks", &sp_refresh);
    row(&g, 3, "Snooze length", "Minutes alarms stay quiet", &sp_snooze);
    p.heading("Window");
    let g = p.grid();
    let sw_top = switch(s.top_most);
    let sw_rgb = switch(s.rgb_mode_enabled);
    let sw_mag = switch(s.magnifier_enabled);
    row(&g, 0, "Always on top", "Keep the widget above other windows", &sw_top);
    row(&g, 1, "Classy RGB glow", "Animated colour wash behind the readings", &sw_rgb);
    row(&g, 2, "Magnifier lens", "Zoom the text under your cursor", &sw_mag);
    nb.append_page(&p.root, Some(&gtk::Label::new(Some("Display"))));

    // --- Alarms ---
    let raw = Rc::new(RefCell::new([s.thresh_extreme_low, s.thresh_low, s.thresh_high, s.thresh_extreme_high]));
    let suppress = Rc::new(Cell::new(true));
    let names = ["Urgent low", "Low", "High", "Urgent high"];
    let subs = ["Loud alarm below", "Alarm below", "Alarm above", "Loud alarm above"];
    let enabled = [s.alarm_extreme_low_enabled, s.alarm_low_enabled, s.alarm_high_enabled, s.alarm_extreme_high_enabled];
    let sounds = [&s.alarm_extreme_low_sound, &s.alarm_low_sound, &s.alarm_high_sound, &s.alarm_extreme_high_sound];
    let p = Page::new();
    let mut sw_alarm = Vec::new();
    let mut sp_thresh: Vec<gtk::SpinButton> = Vec::new();
    let mut e_sound = Vec::new();
    let tester = Rc::new(RefCell::new(AlarmPlayer::new()));
    let test_buttons: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));
    for i in 0..4usize {
        p.heading(names[i]);
        let g = p.grid();
        let sw = switch(enabled[i]);
        row(&g, 0, "Enabled", "", &sw);
        let sp = spin(1.0, 600.0, 1.0, 0, 1.0);
        row(&g, 1, &format!("Threshold ({})", subs[i].to_lowercase()), "", &sp);
        let es = entry(sounds[i], false, 24);
        let browse = gtk::Button::with_label("Browse…");
        let test = gtk::Button::with_label("Test");
        let hb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        hb.pack_start(&es, true, true, 0);
        hb.pack_start(&browse, false, false, 0);
        hb.pack_start(&test, false, false, 0);
        row(&g, 2, "Sound", "WAV, MP3 or OGG file (empty = built-in sound)", &hb);

        {
            let es = es.clone();
            let dlg = dlg.clone();
            browse.connect_clicked(move |_| {
                let ch = gtk::FileChooserDialog::new(Some("Select Alarm Sound"), Some(&dlg), gtk::FileChooserAction::Open);
                ch.add_button("Cancel", gtk::ResponseType::Cancel);
                ch.add_button("Open", gtk::ResponseType::Accept);
                let f = gtk::FileFilter::new();
                f.set_name(Some("Audio files"));
                for pat in ["*.wav", "*.mp3", "*.ogg", "*.oga", "*.flac"] {
                    f.add_pattern(pat);
                }
                ch.add_filter(f);
                if ch.run() == gtk::ResponseType::Accept {
                    if let Some(p) = ch.filename() {
                        es.set_text(&p.display().to_string());
                    }
                }
                ch.close();
            });
        }
        {
            let (es, tester, tbs, dlg) = (es.clone(), tester.clone(), test_buttons.clone(), dlg.clone());
            test.connect_clicked(move |b| {
                let was_playing = b.label().is_some_and(|l| l == "Stop");
                tester.borrow_mut().stop();
                for t in tbs.borrow().iter() {
                    t.set_label("Test");
                }
                if was_playing {
                    return;
                }
                let path = es.text().trim().to_string();
                if path.is_empty() || !std::path::Path::new(&path).is_file() {
                    warn(&dlg, "File Not Found", "Please select a valid audio file first.");
                    return;
                }
                if tester.borrow_mut().play(&path) {
                    b.set_label("Stop");
                } else {
                    warn(&dlg, "Playback Error", "Failed to play the audio file. Check that it is a valid audio file and that a player (paplay, pw-play, ffplay, mpv or gst-play-1.0) is installed.");
                }
            });
        }
        {
            let (raw, suppress, display_mmol) = (raw.clone(), suppress.clone(), display_mmol.clone());
            sp.connect_value_changed(move |sp| {
                if suppress.get() {
                    return;
                }
                let shown = sp.value();
                // Dexcom reports whole mg/dL, so whole mg/dL thresholds are exact (4.0 mmol/L -> 72, not 72.07).
                raw.borrow_mut()[i] = if display_mmol.get() { (shown * MG_DL_PER_MMOL).round() } else { shown };
            });
        }
        test_buttons.borrow_mut().push(test);
        sw_alarm.push(sw);
        sp_thresh.push(sp);
        e_sound.push(es);
    }
    let sc = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sc.add(&p.root);
    sc.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    nb.append_page(&sc, Some(&gtk::Label::new(Some("Alarms"))));

    // Show the thresholds in the current unit without touching the raw mg/dL values.
    let show_thresholds = {
        let (raw, suppress, display_mmol, sp_thresh) = (raw.clone(), suppress.clone(), display_mmol.clone(), sp_thresh.clone());
        Rc::new(move || {
            suppress.set(true);
            let mmol = display_mmol.get();
            for (i, sp) in sp_thresh.iter().enumerate() {
                sp.set_digits(if mmol { 1 } else { 0 });
                sp.set_increments(if mmol { 0.1 } else { 1.0 }, 1.0);
                sp.set_range(1.0, 600.0);
                let r = raw.borrow()[i];
                sp.set_value(if mmol { (r / MG_DL_PER_MMOL * 10.0).round() / 10.0 } else { r.round() });
            }
            suppress.set(false);
        })
    };
    show_thresholds();
    {
        let (display_mmol, show_thresholds) = (display_mmol.clone(), show_thresholds.clone());
        c_unit.connect_changed(move |c| {
            let now_mmol = c.active() == Some(0);
            if now_mmol != display_mmol.get() {
                display_mmol.set(now_mmol); // switching unit converts the thresholds instead of reinterpreting the numbers
                show_thresholds();
            }
        });
    }

    // --- System ---
    let p = Page::new();
    p.heading("Startup");
    let g = p.grid();
    let sw_start = switch(autostart::is_enabled());
    row(&g, 0, "Start at login", "Launch automatically when you sign in", &sw_start);
    p.heading("Low reservoir warning");
    let g = p.grid();
    let sw_res = switch(s.reservoir_warning_enabled);
    let sp_res = spin(settings::MIN_RESERVOIR_WARNING_UNITS, settings::MAX_RESERVOIR_WARNING_UNITS, 1.0, 0, s.reservoir_warning_units);
    let b_test = gtk::ToggleButton::with_label("Test banner");
    let banner_testing = Rc::new(Cell::new(false));
    let test_banner = Rc::new(test_banner);
    {
        let (bt, tb) = (banner_testing.clone(), test_banner.clone());
        b_test.connect_toggled(move |b| {
            bt.set(b.is_active());
            tb(b.is_active());
        });
    }
    row(&g, 0, "Show warning banner", "Red banner when the pump reservoir runs low", &sw_res);
    row(&g, 1, "Warn at or below", "Units of insulin remaining", &sp_res);
    row(&g, 2, "Preview", "Show the banner on the widget", &b_test);
    p.heading("Early warnings");
    let g = p.grid();
    let sw_fall = switch(s.alarm_falling_fast_enabled);
    let sw_pred = switch(s.alarm_predicted_low_enabled);
    row(&g, 0, "Falling fast", "Banner and a warning sound when glucose drops about 3 mg/dL per minute", &sw_fall);
    row(&g, 1, "Predicted low", "Banner and a warning sound when Nightscout predicts a low", &sw_pred);
    nb.append_page(&p.root, Some(&gtk::Label::new(Some("System"))));

    dlg.show_all();
    suppress.set(false);

    let mut result = None;
    loop {
        if dlg.run() != gtk::ResponseType::Accept {
            break;
        }
        let [a, b, c, d] = *raw.borrow();
        if !settings::thresholds_are_valid(a, b, c, d) {
            nb.set_current_page(Some(2));
            warn(&dlg, "Invalid thresholds", "The glucose thresholds must be in ascending order (urgent low < low < high < urgent high) and between 20 and 600 mg/dL.");
            continue;
        }
        let mut ns_url = e_nsurl.text().trim().to_string();
        let ns_token = e_nstoken.text().trim().to_string();
        if !ns_url.is_empty() {
            match nightscout::validate_url(&ns_url, !ns_token.is_empty()) {
                Ok(n) => ns_url = n,
                Err(e) => {
                    nb.set_current_page(Some(0));
                    warn(&dlg, "Nightscout URL", &e);
                    e_nsurl.grab_focus();
                    continue;
                }
            }
        }

        let mut out = settings.clone();
        out.dexcom_username = e_user.text().trim().to_string();
        out.dexcom_password = e_pass.text().to_string();
        out.dexcom_server = if c_region.active() == Some(1) { "US" } else { "EU" }.into();
        out.nightscout_url = ns_url;
        out.nightscout_token = ns_token;
        out.glucose_unit = if display_mmol.get() { "mmol/L" } else { "mg/dL" }.into();
        out.ui_scale = scale.value() as f32;
        out.refresh_interval_seconds = sp_refresh.value() as i32;
        out.snooze_minutes = sp_snooze.value() as i32;
        out.thresh_extreme_low = a;
        out.thresh_low = b;
        out.thresh_high = c;
        out.thresh_extreme_high = d;
        out.alarm_extreme_low_enabled = sw_alarm[0].is_active();
        out.alarm_low_enabled = sw_alarm[1].is_active();
        out.alarm_high_enabled = sw_alarm[2].is_active();
        out.alarm_extreme_high_enabled = sw_alarm[3].is_active();
        out.reservoir_warning_enabled = sw_res.is_active();
        out.alarm_falling_fast_enabled = sw_fall.is_active();
        out.alarm_predicted_low_enabled = sw_pred.is_active();
        out.reservoir_warning_units = sp_res.value().clamp(settings::MIN_RESERVOIR_WARNING_UNITS, settings::MAX_RESERVOIR_WARNING_UNITS);
        out.top_most = sw_top.is_active();
        out.rgb_mode_enabled = sw_rgb.is_active();
        out.magnifier_enabled = sw_mag.is_active();
        out.alarm_extreme_low_sound = e_sound[0].text().trim().to_string();
        out.alarm_low_sound = e_sound[1].text().trim().to_string();
        out.alarm_high_sound = e_sound[2].text().trim().to_string();
        out.alarm_extreme_high_sound = e_sound[3].text().trim().to_string();

        let want_start = sw_start.is_active();
        if want_start != autostart::is_enabled() && !autostart::set(want_start) {
            warn(&dlg, "Start at login", "The autostart entry could not be changed.");
        }
        if !out.save() {
            let msg = format!("Your settings are active for this session but could NOT be saved to disk:\n\n{}", out.last_save_error);
            warn(&dlg, "Settings not saved", &msg);
        }
        result = Some(out);
        break;
    }

    tester.borrow_mut().stop();
    if banner_testing.get() {
        test_banner(false);
    }
    dlg.close();
    result
}
