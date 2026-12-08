//! Nightscout client (port of NightscoutService.vb).

use crate::http::{self, HttpResult};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::{Duration as StdDuration, Instant};

#[derive(Clone, Debug)]
pub struct NightscoutData {
    /// True if at least one Nightscout endpoint answered with usable data.
    pub ok: bool,
    pub error_message: String,

    // Glucose (only requested when Dexcom isn't configured). Always mg/dL.
    pub has_glucose: bool,
    pub sgv: f64,
    pub trend_arrow: &'static str,
    pub delta: f64,
    pub has_delta: bool,
    pub timestamp: Option<DateTime<Local>>,
    /// Recent readings (time, mg/dL), oldest first, for the trend graph.
    pub history: Vec<(DateTime<Local>, f64)>,

    pub iob: Option<f64>,
    pub cob: Option<f64>,
    pub reservoir_units: Option<f64>,
    pub reservoir: String,
    pub pump_battery: String,
    pub sensor_age: String,
    pub eventual_mgdl: f64,
    pub tir_percent: i32,
    /// Insulin type from devicestatus configuration.insulin (AAPS numeric id), -1 = unknown.
    pub insulin_id: i32,
}

impl NightscoutData {
    fn new() -> Self {
        Self {
            ok: false,
            error_message: String::new(),
            has_glucose: false,
            sgv: 0.0,
            trend_arrow: "?",
            delta: 0.0,
            has_delta: false,
            timestamp: None,
            history: Vec::new(),
            iob: None,
            cob: None,
            reservoir_units: None,
            reservoir: String::new(),
            pump_battery: String::new(),
            sensor_age: String::new(),
            eventual_mgdl: 0.0,
            tir_percent: -1,
            insulin_id: -1,
        }
    }
}

pub fn failed(message: &str) -> NightscoutData {
    let mut d = NightscoutData::new();
    d.error_message = message.into();
    d
}

#[derive(Clone, Copy, PartialEq)]
enum AuthMode {
    None,
    ApiSecretHeader,
    TokenQuery,
}

type Paths = &'static [&'static [&'static str]];

const IOB_PATHS: Paths = &[
    &["openaps", "iob", "iob"],
    &["openaps", "suggested", "iob"],
    &["openaps", "enacted", "iob"],
    &["loop", "iob", "iob"],
    &["loop", "iob"],
    &["pump", "iob", "iob"],
    &["pump", "iob"],
    &["pump", "status", "iob"],
    &["iob", "iob"],
    &["iob"],
];
const COB_PATHS: Paths = &[
    &["openaps", "iob", "cob"],
    &["openaps", "suggested", "cob"],
    &["openaps", "enacted", "cob"],
    &["openaps", "cob"],
    &["loop", "cob", "cob"],
    &["loop", "cob"],
    &["loop", "predicted", "cob"],
    &["pump", "cob", "cob"],
    &["pump", "cob"],
    &["pump", "status", "cob"],
    &["cob", "cob"],
    &["cob"],
    &["iob", "cob"],
];
const BATTERY_PATHS: Paths = &[
    &["pump", "battery", "percent"],
    &["pump", "battery", "charge"],
    &["pump", "status", "battery", "percent"],
    &["pump", "battery"],
];
const RESERVOIR_PATHS: Paths = &[
    &["pump", "reservoir"],
    &["openaps", "suggested", "reservoir"],
    &["openaps", "enacted", "reservoir"],
    &["loop", "reservoir"],
    &["reservoir"],
];
const SENSOR_PATHS: Paths =
    &[&["pump", "sensor", "age"], &["pump", "status", "sensor", "age"], &["sensor", "age"], &["loop", "sensor", "age"]];
const INSULIN_PATHS: Paths = &[&["configuration", "insulin"]];
const EVENTUAL_PATHS: Paths = &[
    &["openaps", "suggested", "eventualBG"],
    &["openaps", "enacted", "eventualBG"],
    &["loop", "eventualBG"],
    &["openaps", "eventualBG"],
    &["eventualBG"],
];

const IOB_COB_MAX_AGE_MIN: i64 = 30;
const HARDWARE_MAX_AGE_MIN: i64 = 120;
// AAPS uploads devicestatus every ~5 min (sooner after a bolus), so a pump reservoir older than
// this is treated as unknown rather than shown/alarmed on.
const RESERVOIR_MAX_AGE_MIN: i64 = 15;
const TIR_REFRESH_MINUTES: f64 = 5.0;
/// How far back the trend graph goes.
const HISTORY_HOURS: i64 = 3;
/// After the pebble endpoint had nothing to add, don't ask it again for this long.
const PEBBLE_BACKOFF_MINUTES: i64 = 30;
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) DexcomMonitor/1.0";

struct StatusEntry<'a> {
    element: &'a Value,
    time: Option<DateTime<Local>>,
    index: usize,
}

pub struct NightscoutService {
    secret: String,
    hashed_secret: String,
    mode: AuthMode,
    saw_auth_failure: bool,
    saw_redirect: bool,
    saw_network_failure: bool,

    deadline: Instant,

    tir_fetched: Option<DateTime<Local>>,
    /// The last 24 h of glucose readings (epoch ms -> mg/dL), fetched incrementally; keyed by site + secret.
    readings: BTreeMap<i64, f64>,
    readings_key: String,
    pebble_skip_until: Option<DateTime<Local>>,

    // AAPS only uploads "configuration" about hourly, so the last known insulin type is cached
    // and kept until a newer one is found (or the URL/secret changes).
    insulin_id: i32,
    insulin_fetched: Option<DateTime<Local>>,
    insulin_key: String,
}

// -------------------------------------------------------------------------------------------------
// URL validation (shared with the settings dialog)
// -------------------------------------------------------------------------------------------------

/// `Ok(normalized)` (no trailing slash; empty for empty input) or a user-readable error.
/// Plain HTTP is only accepted for local-network hosts when a secret is used.
pub fn validate_url(input: &str, has_secret: bool) -> Result<String, String> {
    if input.trim().is_empty() {
        return Ok(String::new());
    }
    let Ok(mut parsed) = url::Url::parse(input.trim()) else {
        return Err("The Nightscout URL is not valid. Example: https://my-site.example.com".into());
    };
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err("The Nightscout URL must start with https:// (or http:// on a local network).".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Don't put a user name or password in the Nightscout URL; use the secret/token field.".into());
    }
    let host = parsed.host_str().unwrap_or("").to_string();
    if host.is_empty() {
        return Err("The Nightscout URL is not valid. Example: https://my-site.example.com".into());
    }
    if parsed.scheme() == "http" && has_secret && !is_local_network_host(&host) {
        return Err("Your Nightscout secret would be sent unencrypted. Use an https:// URL \
                    (plain http:// is only allowed for hosts on your local network)."
            .into());
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

pub fn is_local_network_host(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if ip.is_loopback() {
            return true;
        }
        return match ip {
            IpAddr::V4(v4) => {
                let b = v4.octets();
                b[0] == 10
                    || (b[0] == 172 && (16..=31).contains(&b[1]))
                    || (b[0] == 192 && b[1] == 168)
                    || (b[0] == 169 && b[1] == 254)
            }
            IpAddr::V6(v6) => {
                let s = v6.segments();
                (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 || (s[0] & 0xfe00) == 0xfc00
            }
        };
    }
    if !host.contains('.') {
        return true; // single-label LAN name (e.g. "nas")
    }
    let h = host.to_lowercase();
    [".local", ".lan", ".home", ".internal", ".home.arpa"].iter().any(|s| h.ends_with(s))
}

/// Maps the AAPS insulin id (configuration.insulin) to a label. Id 3 = Ultra-Rapid (Fiasp) was confirmed
/// against real data; 2 and 5 follow the original mapping. Anything else is shown as Custom Profile.
pub fn insulin_name(id: i32) -> &'static str {
    match id {
        -1 => "",
        2 => "Rapid-Acting (NovoRapid/Humalog)",
        3 => "Ultra-Rapid (Fiasp)",
        5 => "Ultra-Rapid (Lyumjev)",
        _ => "Custom Profile",
    }
}

// -------------------------------------------------------------------------------------------------
// Main entry point - never panics
// -------------------------------------------------------------------------------------------------

impl NightscoutService {
    pub fn new() -> Self {
        Self {
            secret: String::new(),
            hashed_secret: String::new(),
            mode: AuthMode::ApiSecretHeader,
            saw_auth_failure: false,
            saw_redirect: false,
            saw_network_failure: false,
            deadline: Instant::now(),
            tir_fetched: None,
            readings: BTreeMap::new(),
            readings_key: String::new(),
            pebble_skip_until: None,
            insulin_id: -1,
            insulin_fetched: None,
            insulin_key: String::new(),
        }
    }

    pub fn get_data(
        &mut self,
        base_url: &str,
        token_or_secret: &str,
        tir_low: f64,
        tir_high: f64,
        need_glucose: bool,
        force: bool,
        deadline: Instant,
    ) -> NightscoutData {
        let mut data = NightscoutData::new();
        let secret = token_or_secret.trim().to_string();
        let clean = match validate_url(base_url, !secret.is_empty()) {
            Err(_) => {
                data.error_message = "Nightscout URL not allowed".into();
                return data;
            }
            Ok(c) if c.is_empty() => {
                data.error_message = "Nightscout not configured".into();
                return data;
            }
            Ok(c) => c,
        };

        if secret != self.secret {
            self.hashed_secret = if secret.is_empty() {
                String::new()
            } else if secret.len() == 40 && secret.chars().all(|c| c.is_ascii_hexdigit()) {
                secret.to_lowercase()
            } else {
                sha1_hex(&secret)
            };
            self.secret = secret.clone();
            self.mode = AuthMode::ApiSecretHeader;
        }
        let site_key = format!("{clean}|{secret}");
        if site_key != self.readings_key {
            self.readings_key = site_key;
            self.readings.clear();
            self.tir_fetched = None;
            self.pebble_skip_until = None;
        }
        self.saw_auth_failure = false;
        self.saw_redirect = false;
        self.saw_network_failure = false;
        self.deadline = deadline;

        // 1. Device status (IOB / COB / hardware / predicted BG)
        if let Some(doc) = self.get_json(&format!("{clean}/api/v1/devicestatus.json?count=5")) {
            if doc.is_array() {
                data.ok = true;
                extract_from_device_status(&doc, &mut data);
            }
        }

        // 2. Pebble endpoint - only as a fallback when devicestatus has no IOB / COB, and not again for a while
        //    once it had nothing to add (sites without a loop system).
        let pebble_due = force || self.pebble_skip_until.is_none_or(|t| Local::now() >= t);
        if !self.should_stop() && pebble_due && (data.iob.is_none() || data.cob.is_none()) {
            if let Some(doc) = self.get_json(&format!("{clean}/api/v1/pebble")) {
                let before = (data.iob, data.cob);
                extract_from_pebble(&doc, &mut data);
                self.pebble_skip_until =
                    ((data.iob, data.cob) == before).then(|| Local::now() + Duration::minutes(PEBBLE_BACKOFF_MINUTES));
            }
        }

        // 3. Latest glucose (only when Nightscout is the glucose source)
        if need_glucose && !self.should_stop() {
            if let Some(doc) = self.get_json(&format!("{clean}/api/v1/entries.json?count=4")) {
                if doc.is_array() {
                    data.ok = true;
                    extract_latest_glucose(&doc, &mut data);
                    merge_entries(&doc, &mut self.readings);
                }
            }
        }

        // 4. Time in range over the last 24 h. The first fetch loads the whole day; later ones only ask for
        //    readings newer than the newest one already held (refreshed every few minutes, not on every poll).
        let tir_stale = self.tir_fetched.is_none_or(|t| (Local::now() - t).num_seconds() as f64 / 60.0 >= TIR_REFRESH_MINUTES);
        if !self.should_stop() && (force || tir_stale) {
            let day_ago = (Utc::now() - Duration::hours(24)).timestamp_millis();
            let url = match self.readings.last_key_value() {
                Some((&newest, _)) if self.tir_fetched.is_some() && newest > day_ago => {
                    format!("{clean}/api/v1/entries.json?count=500&find%5Bdate%5D%5B%24gt%5D={newest}")
                }
                _ => format!("{clean}/api/v1/entries.json?count=2000&find%5Bdate%5D%5B%24gte%5D={day_ago}"),
            };
            if let Some(doc) = self.get_json(&url) {
                if doc.is_array() {
                    data.ok = true;
                    merge_entries(&doc, &mut self.readings);
                    self.tir_fetched = Some(Local::now());
                }
            }
        }
        let day_ago = (Utc::now() - Duration::hours(24)).timestamp_millis();
        self.readings = self.readings.split_off(&day_ago);
        data.tir_percent = match self.tir_fetched {
            Some(t) if (Local::now() - t).num_hours() < 1 => tir_from(&self.readings, tir_low, tir_high),
            _ => -1,
        };
        let graph_from = (Utc::now() - Duration::hours(HISTORY_HOURS)).timestamp_millis();
        data.history = self
            .readings
            .range(graph_from..)
            .filter_map(|(&ms, &v)| Some((Utc.timestamp_millis_opt(ms).single()?.with_timezone(&Local), v)))
            .collect();

        // 5. Insulin type: newest devicestatus whose configuration actually contains "insulin"
        let ins_key = format!("{clean}|{secret}");
        if ins_key != self.insulin_key {
            self.insulin_key = ins_key;
            self.insulin_id = -1;
            self.insulin_fetched = None;
        }
        if data.insulin_id >= 0 {
            self.insulin_id = data.insulin_id;
            self.insulin_fetched = Some(Local::now());
        } else {
            let wait_min = if self.insulin_id >= 0 { 10.0 } else { 2.0 };
            let due = self.insulin_fetched.map_or(true, |t| (Local::now() - t).num_seconds() as f64 / 60.0 >= wait_min);
            if !self.should_stop() && (force || due) {
                let url = format!("{clean}/api/v1/devicestatus.json?find%5Bconfiguration.insulin%5D%5B%24exists%5D=true&count=1");
                if let Some(doc) = self.get_json(&url) {
                    if let Some(arr) = doc.as_array() {
                        data.ok = true;
                        if let Some(el) = arr.first() {
                            if let Some(node) = navigate(el, &["configuration", "insulin"]) {
                                if let Some(v) = try_extract_double(node, Some(&["insulin", "id", "value"]), 0) {
                                    if v >= 0.0 && v == v.floor() && v <= 1000.0 {
                                        self.insulin_id = v as i32;
                                    }
                                }
                            }
                        }
                        self.insulin_fetched = Some(Local::now());
                    }
                }
            }
        }
        data.insulin_id = self.insulin_id;

        if !data.ok {
            data.error_message = if self.saw_auth_failure {
                "Nightscout login failed"
            } else if self.saw_redirect {
                "Nightscout URL redirects - use the final https URL"
            } else if self.saw_network_failure {
                "Nightscout unreachable"
            } else if Instant::now() >= deadline {
                "Nightscout request timed out"
            } else {
                "Nightscout returned no usable data"
            }
            .into();
        }
        data
    }

    // ---------------------------------------------------------------------------------------------
    // HTTP
    // ---------------------------------------------------------------------------------------------

    /// Out of time, or the site is unreachable: further requests would only wait for their own timeouts.
    fn should_stop(&self) -> bool {
        self.saw_network_failure || Instant::now() + StdDuration::from_millis(200) >= self.deadline
    }

    /// GET + parse. `None` on any failure (the flags tell why). Tries the API-secret header first and
    /// falls back to the ?token= query parameter (Nightscout access tokens) on 401/403; the working
    /// scheme is remembered. The raw secret is never sent in a header.
    fn get_json(&mut self, url: &str) -> Option<Value> {
        let modes: Vec<AuthMode> = if self.secret.is_empty() {
            vec![AuthMode::None]
        } else if self.mode == AuthMode::TokenQuery {
            vec![AuthMode::TokenQuery, AuthMode::ApiSecretHeader]
        } else {
            vec![AuthMode::ApiSecretHeader, AuthMode::TokenQuery]
        };

        for m in modes {
            let r = self.send_get(url, m);
            if r.network_failed {
                self.saw_network_failure = true;
                return None;
            }
            if r.success {
                return match serde_json::from_str::<Value>(&r.body) {
                    Ok(v) => {
                        if m != AuthMode::None {
                            self.mode = m;
                        }
                        Some(v)
                    }
                    Err(e) => {
                        crate::log_line(&format!("[Nightscout] Response was not JSON: {e}"));
                        None
                    }
                };
            }
            if (300..400).contains(&r.status) {
                self.saw_redirect = true;
                return None;
            }
            if r.status == 401 || r.status == 403 {
                self.saw_auth_failure = true;
                continue; // try the other auth scheme
            }
            return None; // other HTTP error
        }
        None
    }

    fn send_get(&self, url: &str, mode: AuthMode) -> HttpResult {
        match mode {
            AuthMode::TokenQuery => {
                let sep = if url.contains('?') { '&' } else { '?' };
                let tok: String = self
                    .secret
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }
                    })
                    .collect();
                http::get(&format!("{url}{sep}token={tok}"), UA, &[], self.deadline)
            }
            AuthMode::ApiSecretHeader => http::get(url, UA, &[("api-secret", &self.hashed_secret)], self.deadline),
            AuthMode::None => http::get(url, UA, &[], self.deadline),
        }
    }
}

fn sha1_hex(s: &str) -> String {
    Sha1::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// -------------------------------------------------------------------------------------------------
// Extraction
// -------------------------------------------------------------------------------------------------

fn extract_from_device_status(root: &Value, data: &mut NightscoutData) {
    let Some(arr) = root.as_array() else { return };
    let mut entries: Vec<StatusEntry> = arr
        .iter()
        .enumerate()
        .filter(|(_, el)| el.is_object())
        .map(|(i, el)| StatusEntry { element: el, time: get_entry_time(el), index: i })
        .collect();
    // Newest first (stable, so entries without a timestamp keep the server's order).
    entries.sort_by(|a, b| b.time.cmp(&a.time));

    let iob_cob_age = Duration::minutes(IOB_COB_MAX_AGE_MIN);
    let hw_age = Duration::minutes(HARDWARE_MAX_AGE_MIN);

    if let Some(d) = find_first_double(&entries, IOB_PATHS, iob_cob_age, Some(&["iob", "amount", "value"])) {
        data.iob = Some(d);
    }
    if let Some(d) = find_first_double(&entries, COB_PATHS, iob_cob_age, Some(&["cob", "amount", "value"])) {
        data.cob = Some(d);
    }
    if let Some(d) = find_first_double(&entries, BATTERY_PATHS, hw_age, None) {
        if d >= 0.0 {
            data.pump_battery = format!("{}%", d.round() as i64);
        }
    }
    // 0 U is a real value (empty reservoir) and must still trigger the low-reservoir warning.
    if let Some(d) = find_first_double(&entries, RESERVOIR_PATHS, Duration::minutes(RESERVOIR_MAX_AGE_MIN), None) {
        if d >= 0.0 {
            data.reservoir_units = Some(d);
            data.reservoir = if d < 10.0 { format!("{d:.1} U") } else { format!("{} U", d.round() as i64) };
        }
    }
    if let Some(d) = find_first_double(&entries, SENSOR_PATHS, hw_age, None) {
        if d > 0.0 {
            // Nightscout reports sensor age in hours
            data.sensor_age = if d > 24.0 { format!("{:.1}d", d / 24.0) } else { format!("{d:.1}h") };
        }
    }
    if let Some(d) = find_first_double(&entries, EVENTUAL_PATHS, iob_cob_age, None) {
        if d > 0.0 {
            data.eventual_mgdl = d;
        }
    }
    if let Some(d) = find_first_double(&entries, INSULIN_PATHS, hw_age, Some(&["insulin", "id", "value"])) {
        if d >= 0.0 && d == d.floor() && d <= 1000.0 {
            data.insulin_id = d as i32;
        }
    }
}

/// Takes the value from the newest entry that has one. A real 0 counts as a value (it must not be
/// replaced by an older non-zero entry), and entries older than `max_age` are ignored.
fn find_first_double(entries: &[StatusEntry], paths: Paths, max_age: Duration, keys: Option<&[&str]>) -> Option<f64> {
    for e in entries {
        let fresh = match e.time {
            None => e.index == 0, // unknown age: only trust the newest
            Some(t) => Local::now() - t <= max_age,
        };
        if !fresh {
            continue;
        }
        for p in paths {
            if let Some(v) = navigate(e.element, p) {
                if let Some(d) = try_extract_double(v, keys, 0) {
                    return Some(d);
                }
            }
        }
    }
    None
}

fn extract_from_pebble(root: &Value, data: &mut NightscoutData) {
    let Some(bgs) = get_ci(root, "bgs").and_then(Value::as_array) else { return };
    let Some(bg) = bgs.first() else { return };
    if data.iob.is_none() {
        if let Some(d) = get_ci(bg, "iob").and_then(|p| try_extract_double(p, Some(&["iob", "amount", "value"]), 0)) {
            data.iob = Some(d);
        }
    }
    if data.cob.is_none() {
        if let Some(d) = get_ci(bg, "cob").and_then(|p| try_extract_double(p, Some(&["cob", "amount", "value"]), 0)) {
            data.cob = Some(d);
        }
    }
    if data.iob.is_some() || data.cob.is_some() {
        data.ok = true;
    }
}

fn extract_latest_glucose(root: &Value, data: &mut NightscoutData) {
    let Some(arr) = root.as_array() else { return };
    let mut readings: Vec<(f64, Option<DateTime<Local>>, String)> = Vec::new();
    for entry in arr {
        if let Some(sgv) = get_ci(entry, "sgv").and_then(|v| try_extract_double(v, None, 0)) {
            if sgv > 0.0 {
                let time = get_entry_time(entry);
                // Several uploaders (e.g. xDrip and AAPS) can post the same reading: skip the copies, or the
                // delta would be computed between a reading and itself.
                if time.is_some() && readings.iter().any(|r| r.1 == time) {
                    continue;
                }
                let dir = get_ci(entry, "direction").and_then(Value::as_str).unwrap_or("").to_string();
                readings.push((sgv, time, dir));
            }
        }
        if readings.len() >= 2 {
            break;
        }
    }
    if readings.is_empty() {
        return;
    }
    data.has_glucose = true;
    data.sgv = readings[0].0;
    data.timestamp = readings[0].1;
    data.trend_arrow = direction_to_arrow(&readings[0].2);

    if readings.len() > 1 {
        match (readings[0].1, readings[1].1) {
            (Some(t0), Some(t1)) => {
                let gap = (t0 - t1).num_milliseconds() as f64 / 60000.0;
                if (1.0..=15.0).contains(&gap) {
                    data.delta = (readings[0].0 - readings[1].0) * 5.0 / gap;
                    data.has_delta = true;
                }
            }
            _ => {
                data.delta = readings[0].0 - readings[1].0;
                data.has_delta = true;
            }
        }
    }
}

/// Adds every timestamped glucose entry to `map` (keyed by time, so duplicate uploads count once).
fn merge_entries(root: &Value, map: &mut BTreeMap<i64, f64>) {
    for entry in root.as_array().into_iter().flatten() {
        let Some(sgv) = get_ci(entry, "sgv").and_then(|v| try_extract_double(v, None, 0)) else { continue };
        if sgv <= 0.0 {
            continue;
        }
        if let Some(t) = get_entry_time(entry) {
            map.insert(t.timestamp_millis(), sgv);
        }
    }
}

fn tir_from(map: &BTreeMap<i64, f64>, low: f64, high: f64) -> i32 {
    let total = map.len();
    let in_range = map.values().filter(|&&v| v >= low && v <= high).count();
    if total == 0 { -1 } else { ((in_range as f64 / total as f64) * 100.0).round() as i32 }
}

fn get_entry_time(el: &Value) -> Option<DateTime<Local>> {
    for name in ["mills", "date"] {
        if let Some(ms) = get_ci(el, name).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))) {
            if ms > 0 {
                if let Some(t) = Utc.timestamp_millis_opt(ms).single() {
                    return Some(t.with_timezone(&Local));
                }
            }
        }
    }
    for name in ["created_at", "dateString", "timestamp"] {
        if let Some(s) = get_ci(el, name).and_then(Value::as_str) {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                return Some(dt.with_timezone(&Local));
            }
            // No offset given: AssumeUniversal
            if let Ok(n) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
                return Some(n.and_utc().with_timezone(&Local));
            }
        }
    }
    None
}

fn direction_to_arrow(d: &str) -> &'static str {
    match d.to_lowercase().as_str() {
        "doubleup" => "⇈",
        "singleup" => "↑",
        "fortyfiveup" => "↗",
        "flat" => "→",
        "fortyfivedown" => "↘",
        "singledown" => "↓",
        "doubledown" => "⇊",
        _ => "?", // NONE / NOT COMPUTABLE / RATE OUT OF RANGE: never imply "steady"
    }
}

/// `keys`: child property names to try when the element is an object (None = generic list).
fn try_extract_double(el: &Value, keys: Option<&[&str]>, depth: u32) -> Option<f64> {
    if depth > 5 {
        return None;
    }
    match el {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().replace(',', ".").parse::<f64>().ok().filter(|f| f.is_finite()),
        Value::Object(_) => {
            let default = ["percent", "charge", "reservoir", "age", "value", "amount", "eventualBG"];
            let to_try: &[&str] = keys.unwrap_or(&default);
            for k in to_try {
                if let Some(child) = get_ci(el, k) {
                    return try_extract_double(child, keys, depth + 1);
                }
            }
            None
        }
        _ => None,
    }
}

fn navigate<'a>(el: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = el;
    for k in path {
        cur = get_ci(cur, k)?;
    }
    Some(cur)
}

fn get_ci<'a>(el: &'a Value, name: &str) -> Option<&'a Value> {
    let obj = el.as_object()?;
    obj.get(name).or_else(|| obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation() {
        assert_eq!(validate_url("https://ns.example.com/", true).unwrap(), "https://ns.example.com");
        assert_eq!(validate_url("", false).unwrap(), "");
        assert!(validate_url("http://ns.example.com", true).is_err()); // secret over plain http
        assert!(validate_url("http://192.168.1.5:1337", true).is_ok()); // LAN is fine
        assert!(validate_url("https://user:pw@ns.example.com", false).is_err());
        assert!(validate_url("ftp://x.example.com", false).is_err());
    }

    #[test]
    fn local_hosts() {
        for h in ["localhost", "10.1.2.3", "172.16.0.1", "nas", "pi.local", "[fe80::1]", "fd00::1"] {
            assert!(is_local_network_host(h), "{h}");
        }
        for h in ["8.8.8.8", "172.32.0.1", "example.com"] {
            assert!(!is_local_network_host(h), "{h}");
        }
    }

    #[test]
    fn tir_and_insulin() {
        // The duplicate upload of the 100 reading must count once.
        let v: Value = serde_json::json!([{"sgv":100,"date":1},{"sgv":100,"date":1},{"sgv":50,"date":2},{"sgv":200,"date":3},{"sgv":120,"date":4}]);
        let mut m = BTreeMap::new();
        merge_entries(&v, &mut m);
        assert_eq!(m.len(), 4);
        assert_eq!(tir_from(&m, 72.0, 180.0), 50);
        assert_eq!(insulin_name(3), "Ultra-Rapid (Fiasp)");
        assert_eq!(insulin_name(-1), "");
    }

    #[test]
    fn duplicate_uploads_keep_the_delta() {
        let v: Value = serde_json::json!([
            {"sgv":120,"date":1_700_000_300_000i64,"direction":"Flat"},
            {"sgv":120,"date":1_700_000_300_000i64,"direction":"Flat"},
            {"sgv":110,"date":1_700_000_000_000i64}
        ]);
        let mut d = NightscoutData::new();
        extract_latest_glucose(&v, &mut d);
        assert!(d.has_glucose && d.has_delta);
        assert!((d.delta - 10.0).abs() < 1e-9);
    }
}
