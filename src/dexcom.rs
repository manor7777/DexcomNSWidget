//! Dexcom Share client (port of DexcomService.vb).

use crate::http::{self, HttpResult};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde_json::Value;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DexcomStatus {
    Ok,
    NotConfigured,
    /// Logged in, but no readings in the last 24 h.
    NoData,
    /// Credentials rejected - not retried automatically until they change / manual refresh.
    AuthFailed,
    /// Network problem, timeout, server error or login back-off in progress.
    NetworkError,
    /// Unparseable response.
    DataError,
}

#[derive(Clone, Debug)]
pub struct DexcomData {
    pub status: DexcomStatus,
    pub error_message: String,
    pub value: i32, // mg/dL
    pub trend_arrow: &'static str,
    pub delta: f64, // mg/dL per ~5 minutes
    pub has_delta: bool,
    pub timestamp: Option<DateTime<Local>>,
    /// Recent readings (time, mg/dL), oldest first, for the trend graph.
    pub history: Vec<(DateTime<Local>, f64)>,
}

impl DexcomData {
    pub fn fail(status: DexcomStatus, msg: &str) -> Self {
        Self {
            status,
            error_message: msg.into(),
            value: 0,
            trend_arrow: "?",
            delta: 0.0,
            has_delta: false,
            timestamp: None,
            history: Vec::new(),
        }
    }
}

#[derive(PartialEq)]
enum LoginOutcome {
    Success,
    Rejected,
    Transient,
}

#[derive(PartialEq, Clone, Copy)]
enum AuthKind {
    Success,
    Rejected,
    InvalidArgument,
    Transient,
}

enum FetchOutcome {
    Ok(String),
    SessionInvalid,
    Failed,
}

const UA: &str = "Dexcom Share/3.0.2.11 CFNetwork/711.2.23 Darwin/14.0.0";
const APP_IDS: [&str; 2] = ["d8665ade-9673-4e27-9ff6-92db4ce13d13", "d89443d2-327c-4a6f-89e5-496bbb0317db"];
const ZERO_GUID: &str = "00000000-0000-0000-0000-000000000000";

// Dexcom produces a reading every 5 minutes: don't hit the API again before the next one is due.
const READING_INTERVAL_SECONDS: f64 = 285.0;
const FALLBACK_SKIP_SECONDS: f64 = 150.0;
const MAX_SECONDS_BETWEEN_NETWORK_FETCHES: f64 = 90.0;
/// Readings requested per fetch: 3 hours at one every 5 minutes, for the trend graph.
const HISTORY_COUNT: usize = 37;

pub struct DexcomService {
    session_id: String,
    credential_key: String,
    auth_blocked: bool,
    auth_blocked_message: String,
    fail_count: u32,
    next_login_allowed: Option<DateTime<Utc>>,
    cached: Option<DexcomData>,
    cached_first_seen: Option<DateTime<Local>>,
    last_network_fetch: Option<DateTime<Local>>,
}

impl DexcomService {
    pub fn new() -> Self {
        Self {
            session_id: String::new(),
            credential_key: String::new(),
            auth_blocked: false,
            auth_blocked_message: String::new(),
            fail_count: 0,
            next_login_allowed: None,
            cached: None,
            cached_first_seen: None,
            last_network_fetch: None,
        }
    }

    /// Never panics. `force` = user-initiated refresh: bypasses the reading cache and clears a
    /// "credentials rejected" block so the user can retry. `deadline` bounds the whole call.
    pub fn get_latest_glucose(
        &mut self,
        username: &str,
        password: &str,
        server: &str,
        force: bool,
        deadline: Instant,
    ) -> DexcomData {
        if username.trim().is_empty() || password.trim().is_empty() {
            return DexcomData::fail(DexcomStatus::NotConfigured, "");
        }
        self.get_core(username, password, server, force, deadline)
    }

    fn get_core(&mut self, username: &str, password: &str, server: &str, force: bool, deadline: Instant) -> DexcomData {
        let base = if server.eq_ignore_ascii_case("US") {
            "https://share2.dexcom.com/ShareWebServices/Services"
        } else {
            "https://shareous1.dexcom.com/ShareWebServices/Services"
        };

        // Credentials / region changed -> drop the old session, block state and cached reading.
        let key = format!("{base}|{username}|{password}");
        if key != self.credential_key {
            self.credential_key = key;
            self.session_id.clear();
            self.auth_blocked = false;
            self.auth_blocked_message.clear();
            self.fail_count = 0;
            self.next_login_allowed = None;
            self.cached = None;
        }

        if force {
            self.auth_blocked = false;
            self.next_login_allowed = None;
        }
        if self.auth_blocked {
            return DexcomData::fail(DexcomStatus::AuthFailed, &self.auth_blocked_message);
        }
        if self.can_use_cache(force) {
            return self.cached.clone().unwrap();
        }

        let timed_out = || DexcomData::fail(DexcomStatus::NetworkError, "Dexcom request timed out");

        for _attempt in 1..=2 {
            if self.session_id.is_empty() {
                if let Some(next) = self.next_login_allowed {
                    if Utc::now() < next {
                        let secs = (next - Utc::now()).num_milliseconds().max(0).saturating_add(999) / 1000;
                        return DexcomData::fail(DexcomStatus::NetworkError, &format!("Dexcom login retry in {secs}s"));
                    }
                }
                if Instant::now() >= deadline {
                    return timed_out();
                }
                let (outcome, sid) = self.login(base, username, password, deadline);
                match outcome {
                    LoginOutcome::Success => {
                        self.session_id = sid;
                        self.fail_count = 0;
                    }
                    LoginOutcome::Rejected => {
                        self.auth_blocked = true;
                        self.auth_blocked_message = "Dexcom login rejected".into();
                        return DexcomData::fail(DexcomStatus::AuthFailed, &self.auth_blocked_message);
                    }
                    LoginOutcome::Transient => {
                        self.register_login_failure();
                        return DexcomData::fail(DexcomStatus::NetworkError, "Dexcom login failed");
                    }
                }
            }

            if Instant::now() >= deadline {
                return timed_out();
            }
            self.last_network_fetch = Some(Local::now());
            match self.fetch_glucose_json(base, deadline) {
                FetchOutcome::Ok(json) => {
                    let result = parse_readings(&json);
                    if result.status == DexcomStatus::Ok {
                        let changed = match &self.cached {
                            None => true,
                            Some(c) => c.timestamp != result.timestamp || c.value != result.value,
                        };
                        if changed {
                            self.cached_first_seen = Some(Local::now());
                        }
                        self.cached = Some(result.clone());
                    }
                    return result;
                }
                // Session expired: log in again (once per call).
                FetchOutcome::SessionInvalid => self.session_id.clear(),
                // Network / server problem: keep the session, do NOT log in again.
                FetchOutcome::Failed => return DexcomData::fail(DexcomStatus::NetworkError, "Dexcom network error"),
            }
        }

        self.register_login_failure();
        DexcomData::fail(DexcomStatus::NetworkError, "Dexcom session error")
    }

    fn can_use_cache(&self, force: bool) -> bool {
        let Some(cached) = &self.cached else { return false };
        if force || cached.status != DexcomStatus::Ok {
            return false;
        }
        let now = Local::now();
        match self.last_network_fetch {
            Some(t) if (now - t).num_milliseconds() as f64 / 1000.0 < MAX_SECONDS_BETWEEN_NETWORK_FETCHES => {}
            _ => return false,
        }
        let due = match cached.timestamp {
            Some(ts) if ts <= now + Duration::minutes(2) => ts + Duration::milliseconds((READING_INTERVAL_SECONDS * 1000.0) as i64),
            _ => self.cached_first_seen.unwrap_or(now) + Duration::milliseconds((FALLBACK_SKIP_SECONDS * 1000.0) as i64),
        };
        now < due
    }

    fn register_login_failure(&mut self) {
        self.fail_count += 1;
        let delay = match self.fail_count {
            1 => 30,
            2 => 60,
            3 => 120,
            4 => 300,
            _ => 600,
        };
        self.next_login_allowed = Some(Utc::now() + Duration::seconds(delay));
    }

    fn fetch_glucose_json(&self, base: &str, deadline: Instant) -> FetchOutcome {
        let sid = urlencode(&self.session_id);
        let url = format!("{base}/Publisher/ReadPublisherLatestGlucoseValues?sessionId={sid}&minutes=1440&maxCount={HISTORY_COUNT}");
        let r = http::post_json(&url, "{}", UA, deadline);
        if r.network_failed {
            FetchOutcome::Failed
        } else if r.success {
            if r.body.trim_start().starts_with('[') { FetchOutcome::Ok(r.body) } else { FetchOutcome::SessionInvalid }
        } else {
            let code = extract_error_code(&r.body);
            if r.status == 401 || r.status == 403 || code.to_lowercase().contains("session") {
                FetchOutcome::SessionInvalid
            } else {
                FetchOutcome::Failed
            }
        }
    }

    /// Rejected = Dexcom told us the credentials are wrong / locked (retrying would only risk locking the account).
    /// Transient = network or server trouble (retry with back-off).
    fn login(&self, base: &str, username: &str, password: &str, deadline: Instant) -> (LoginOutcome, String) {
        let auth_url = format!("{base}/General/AuthenticatePublisherAccount");
        let login_url = format!("{base}/General/LoginPublisherAccountById");

        for app_id in APP_IDS {
            if Instant::now() >= deadline {
                return (LoginOutcome::Transient, String::new());
            }
            let mut r1 = http::post_json(&auth_url, &payload("accountName", username, password, app_id), UA, deadline);
            let mut kind = classify_auth(&r1);
            if kind == AuthKind::InvalidArgument {
                r1 = http::post_json(&auth_url, &payload("accountId", username, password, app_id), UA, deadline);
                kind = classify_auth(&r1);
            }

            let account_id = match kind {
                AuthKind::Success => {
                    let id = r1.body.trim().trim_matches('"').to_string();
                    if id.is_empty() || id == ZERO_GUID {
                        return (LoginOutcome::Rejected, String::new());
                    }
                    id
                }
                AuthKind::Rejected => return (LoginOutcome::Rejected, String::new()),
                AuthKind::InvalidArgument => continue,
                AuthKind::Transient => return (LoginOutcome::Transient, String::new()),
            };

            let r2 = http::post_json(&login_url, &payload("accountId", &account_id, password, app_id), UA, deadline);
            match classify_auth(&r2) {
                AuthKind::Success => {
                    let sid = r2.body.trim().trim_matches('"').to_string();
                    return if !sid.is_empty() && sid != ZERO_GUID {
                        (LoginOutcome::Success, sid)
                    } else {
                        (LoginOutcome::Rejected, String::new())
                    };
                }
                AuthKind::Rejected => return (LoginOutcome::Rejected, String::new()),
                AuthKind::InvalidArgument => continue,
                AuthKind::Transient => return (LoginOutcome::Transient, String::new()),
            }
        }
        // Every application id was refused as an invalid request: retrying won't help.
        (LoginOutcome::Rejected, String::new())
    }
}

fn payload(id_field: &str, id_value: &str, password: &str, app_id: &str) -> String {
    let mut m = serde_json::Map::new();
    m.insert(id_field.into(), Value::String(id_value.into()));
    m.insert("password".into(), Value::String(password.into()));
    m.insert("applicationId".into(), Value::String(app_id.into()));
    Value::Object(m).to_string()
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn extract_error_code(body: &str) -> String {
    if body.trim().is_empty() {
        return String::new();
    }
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("Code").and_then(|c| c.as_str().map(str::to_string)))
        .unwrap_or_default()
}

fn classify_auth(r: &HttpResult) -> AuthKind {
    if r.network_failed {
        return AuthKind::Transient;
    }
    if r.success {
        return AuthKind::Success;
    }
    let code = extract_error_code(&r.body).to_lowercase();
    if ["password", "notfound", "maxattempts", "locked"].iter().any(|k| code.contains(k)) {
        return AuthKind::Rejected;
    }
    if code == "invalidargument" {
        return AuthKind::InvalidArgument;
    }
    AuthKind::Transient
}

// -------------------------------------------------------------------------------------------------
// Parsing
// -------------------------------------------------------------------------------------------------

fn get_prop<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v.as_object()?;
    v.get(name).or_else(|| v.get(name.to_lowercase()))
}

fn read_value(v: &Value) -> i32 {
    if let Some(d) = get_prop(v, "Value").and_then(Value::as_f64) {
        if d > 0.0 && d < 100000.0 {
            return d.round() as i32;
        }
    }
    0
}

/// Returns the reading time (local), or `None` if unknown - never "now", so a missing or
/// unparseable timestamp can't make an old reading look fresh.
fn parse_dexcom_date(v: &Value) -> Option<DateTime<Local>> {
    for name in ["WT", "ST", "DT"] {
        if let Some(s) = get_prop(v, name).and_then(Value::as_str) {
            let digits: String = s.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(ms) = digits.parse::<i64>() {
                if ms > 0 {
                    if let Some(t) = Utc.timestamp_millis_opt(ms).single() {
                        return Some(t.with_timezone(&Local));
                    }
                }
            }
        }
    }
    None
}

fn trend_to_arrow(trend: &str) -> &'static str {
    match trend.to_lowercase().as_str() {
        "doubleup" | "1" => "⇈",
        "singleup" | "2" => "↑",
        "fortyfiveup" | "3" => "↗",
        "flat" | "4" => "→",
        "fortyfivedown" | "5" => "↘",
        "singledown" | "6" => "↓",
        "doubledown" | "7" => "⇊",
        _ => "?", // none / not computable / rate out of range: never imply "steady"
    }
}

fn parse_readings(json: &str) -> DexcomData {
    let data_err = || DexcomData::fail(DexcomStatus::DataError, "Dexcom data error");
    let Ok(root) = serde_json::from_str::<Value>(json) else { return data_err() };
    let Some(arr) = root.as_array() else { return data_err() };
    if arr.is_empty() {
        return DexcomData::fail(DexcomStatus::NoData, "No Dexcom readings (24h)");
    }

    let latest = &arr[0];
    let value = read_value(latest);
    if value <= 0 {
        return data_err();
    }

    let mut data = DexcomData::fail(DexcomStatus::Ok, "");
    data.value = value;
    data.timestamp = parse_dexcom_date(latest);
    data.history = arr
        .iter()
        .filter_map(|r| {
            let v = read_value(r);
            (v > 0).then_some(())?;
            Some((parse_dexcom_date(r)?, v as f64))
        })
        .collect();
    data.history.sort_by_key(|(t, _)| *t);
    data.history.dedup_by_key(|(t, _)| *t);

    let trend = match get_prop(latest, "Trend") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    data.trend_arrow = trend_to_arrow(&trend);

    if arr.len() > 1 {
        let prev = &arr[1];
        let prev_value = read_value(prev);
        if prev_value > 0 {
            match (data.timestamp, parse_dexcom_date(prev)) {
                (Some(t), Some(pt)) => {
                    // Normalise to a 5-minute rate so a gap in the data doesn't inflate the delta.
                    let gap = (t - pt).num_milliseconds() as f64 / 60000.0;
                    if (1.0..=15.0).contains(&gap) {
                        data.delta = (value - prev_value) as f64 * 5.0 / gap;
                        data.has_delta = true;
                    }
                }
                _ => {
                    data.delta = (value - prev_value) as f64;
                    data.has_delta = true;
                }
            }
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_latest_and_delta() {
        let json = r#"[{"WT":"Date(1700000300000)","Value":120,"Trend":"Flat"},
                       {"WT":"Date(1700000000000)","Value":110,"Trend":"Flat"}]"#;
        let d = parse_readings(json);
        assert_eq!(d.status, DexcomStatus::Ok);
        assert_eq!(d.value, 120);
        assert_eq!(d.trend_arrow, "→");
        assert!(d.has_delta);
        assert!((d.delta - 10.0).abs() < 1e-9); // 5 minute gap
        assert_eq!(d.history.len(), 2);
        assert_eq!(d.history[0].1, 110.0); // oldest first
    }

    #[test]
    fn empty_and_garbage() {
        assert_eq!(parse_readings("[]").status, DexcomStatus::NoData);
        assert_eq!(parse_readings("nope").status, DexcomStatus::DataError);
        assert_eq!(parse_readings(r#"[{"Value":0}]"#).status, DexcomStatus::DataError);
        assert_eq!(trend_to_arrow("4"), "→");
        assert_eq!(trend_to_arrow("NotComputable"), "?");
    }
}
