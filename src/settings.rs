//! Persistent settings. The file format and location match the original VB.NET app
//! (`%APPDATA%\DexcomNightscoutMonitor\settings.json`, DPAPI-protected credentials), so an existing
//! configuration is picked up as-is.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

pub const MG_DL_PER_MMOL: f64 = 18.0182;
pub const MIN_REFRESH_SECONDS: i32 = 15;
pub const MAX_REFRESH_SECONDS: i32 = 3600;
pub const MIN_THRESHOLD_MGDL: f64 = 20.0;
pub const MAX_THRESHOLD_MGDL: f64 = 600.0;
pub const DEFAULT_RESERVOIR_WARNING_UNITS: f64 = 30.0;
pub const MIN_RESERVOIR_WARNING_UNITS: f64 = 1.0;
pub const MAX_RESERVOIR_WARNING_UNITS: f64 = 500.0;

#[cfg(windows)]
const ENTROPY: &[u8] = b"DexcomNightscoutMonitor.Credentials.v1";
static SAVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "PascalCase")]
pub struct AppSettings {
    pub dexcom_username: String,
    pub dexcom_server: String,
    pub nightscout_url: String,
    pub encrypted_dexcom_password: String,
    pub encrypted_nightscout_token: String,

    pub glucose_unit: String,
    pub ui_scale: f32,
    pub top_most: bool,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub rgb_mode_enabled: bool,
    pub magnifier_enabled: bool,
    pub is_expanded: bool,

    pub refresh_interval_seconds: i32,
    pub snooze_minutes: i32,
    pub snoozed_until_utc: String,

    pub thresh_extreme_low: f64,
    pub thresh_low: f64,
    pub thresh_high: f64,
    pub thresh_extreme_high: f64,

    pub alarm_extreme_low_enabled: bool,
    pub alarm_extreme_low_sound: String,
    pub alarm_low_enabled: bool,
    pub alarm_low_sound: String,
    pub alarm_high_enabled: bool,
    pub alarm_high_sound: String,
    pub alarm_extreme_high_enabled: bool,
    pub alarm_extreme_high_sound: String,

    pub reservoir_warning_enabled: bool,
    pub reservoir_warning_units: f64,

    /// Early warning when the glucose falls fast (double-down arrow or about 3 mg/dL per minute).
    pub alarm_falling_fast_enabled: bool,
    /// Early warning when Nightscout's predicted (eventual) glucose is below the low threshold.
    pub alarm_predicted_low_enabled: bool,

    #[serde(skip)]
    pub dexcom_password: String,
    #[serde(skip)]
    pub nightscout_token: String,
    #[serde(skip)]
    pub dexcom_password_unreadable: bool,
    #[serde(skip)]
    pub nightscout_token_unreadable: bool,
    #[serde(skip)]
    pub last_save_error: String,
    /// Set by `load()` when the settings were imported from the VB.NET version on first run.
    #[serde(skip)]
    pub imported_from_vb: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dexcom_username: String::new(),
            dexcom_server: "EU".into(),
            nightscout_url: String::new(),
            encrypted_dexcom_password: String::new(),
            encrypted_nightscout_token: String::new(),
            glucose_unit: "mmol/L".into(),
            ui_scale: 1.0,
            top_most: true,
            window_x: None,
            window_y: None,
            rgb_mode_enabled: false,
            magnifier_enabled: false,
            is_expanded: false,
            refresh_interval_seconds: 30,
            snooze_minutes: 15,
            snoozed_until_utc: "0001-01-01T00:00:00".into(),
            thresh_extreme_low: 54.0,
            thresh_low: 72.0,
            thresh_high: 180.0,
            thresh_extreme_high: 252.0,
            alarm_extreme_low_enabled: true,
            alarm_extreme_low_sound: String::new(),
            alarm_low_enabled: true,
            alarm_low_sound: String::new(),
            alarm_high_enabled: true,
            alarm_high_sound: String::new(),
            alarm_extreme_high_enabled: true,
            alarm_extreme_high_sound: String::new(),
            reservoir_warning_enabled: true,
            reservoir_warning_units: DEFAULT_RESERVOIR_WARNING_UNITS,
            alarm_falling_fast_enabled: true,
            alarm_predicted_low_enabled: true,
            dexcom_password: String::new(),
            nightscout_token: String::new(),
            dexcom_password_unreadable: false,
            nightscout_token_unreadable: false,
            last_save_error: String::new(),
            imported_from_vb: false,
        }
    }
}

#[cfg(windows)]
fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
#[cfg(unix)]
fn appdata() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
}

pub fn data_folder() -> PathBuf {
    appdata().join("DexNSViewer")
}

/// Where the original VB.NET version kept its settings.
fn legacy_file() -> PathBuf {
    appdata().join("DexcomNightscoutMonitor").join("settings.json")
}

fn file_path() -> PathBuf {
    data_folder().join("settings.json")
}
fn backup_path() -> PathBuf {
    data_folder().join("settings.json.bak")
}

pub fn thresholds_are_valid(ext_low: f64, low: f64, high: f64, ext_high: f64) -> bool {
    for v in [ext_low, low, high, ext_high] {
        if !v.is_finite() || v < MIN_THRESHOLD_MGDL || v > MAX_THRESHOLD_MGDL {
            return false;
        }
    }
    ext_low < low && low < high && high < ext_high
}

impl AppSettings {
    pub fn snoozed_until(&self) -> Option<DateTime<Utc>> {
        let s = self.snoozed_until_utc.trim();
        if s.is_empty() {
            return None;
        }
        let dt = DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).ok().or_else(|| {
            // .NET writes "Z"-less / 7-digit fractions for some kinds; treat naive values as UTC.
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc())
        })?;
        if dt.timestamp() <= 0 { None } else { Some(dt) }
    }

    pub fn set_snoozed_until(&mut self, t: Option<DateTime<Utc>>) {
        self.snoozed_until_utc = match t {
            Some(t) => t.format("%Y-%m-%dT%H:%M:%S%.7fZ").to_string(),
            None => "0001-01-01T00:00:00".into(),
        };
    }

    pub fn is_mmol(&self) -> bool {
        self.glucose_unit.eq_ignore_ascii_case("mmol/L")
    }

    /// Clamps / repairs every value so a corrupt or hand-edited file can never crash the app.
    pub fn sanitize(&mut self) {
        self.dexcom_username = self.dexcom_username.trim().to_string();
        self.nightscout_url = self.nightscout_url.trim().to_string();
        self.dexcom_server = if self.dexcom_server.eq_ignore_ascii_case("US") { "US" } else { "EU" }.into();
        self.glucose_unit = if self.glucose_unit.eq_ignore_ascii_case("mg/dL") { "mg/dL" } else { "mmol/L" }.into();

        if !self.ui_scale.is_finite() {
            self.ui_scale = 1.0;
        }
        self.ui_scale = self.ui_scale.clamp(0.8, 3.0);
        self.refresh_interval_seconds = self.refresh_interval_seconds.clamp(MIN_REFRESH_SECONDS, MAX_REFRESH_SECONDS);
        self.snooze_minutes = self.snooze_minutes.clamp(1, 720);

        if !thresholds_are_valid(self.thresh_extreme_low, self.thresh_low, self.thresh_high, self.thresh_extreme_high) {
            self.thresh_extreme_low = 54.0;
            self.thresh_low = 72.0;
            self.thresh_high = 180.0;
            self.thresh_extreme_high = 252.0;
        }

        if self.window_x == Some(-1) && self.window_y == Some(-1) {
            self.window_x = None;
            self.window_y = None;
        }
        if self.window_x.is_none() || self.window_y.is_none() {
            self.window_x = None;
            self.window_y = None;
        }

        if !self.reservoir_warning_units.is_finite() {
            self.reservoir_warning_units = DEFAULT_RESERVOIR_WARNING_UNITS;
        }
        self.reservoir_warning_units =
            self.reservoir_warning_units.clamp(MIN_RESERVOIR_WARNING_UNITS, MAX_RESERVOIR_WARNING_UNITS);

        for s in [
            &mut self.alarm_extreme_low_sound,
            &mut self.alarm_low_sound,
            &mut self.alarm_high_sound,
            &mut self.alarm_extreme_high_sound,
        ] {
            *s = s.trim().to_string();
        }
    }

    pub fn load() -> AppSettings {
        let mut s = try_read(&file_path());
        if s.is_none() && file_path().exists() {
            // Keep the unreadable file for manual recovery instead of silently overwriting it later.
            let _ = std::fs::copy(file_path(), data_folder().join("settings.json.corrupt"));
        }
        if s.is_none() {
            s = try_read(&backup_path());
        }
        // First run of this version: pick up the VB.NET version's settings (same DPAPI scheme, same user).
        let mut imported = false;
        if s.is_none() && !file_path().exists() {
            if let Some(mut legacy) = try_read(&legacy_file()) {
                legacy.sanitize();
                imported = legacy.save();
                s = Some(legacy);
            }
        }
        let mut s = s.unwrap_or_default();
        s.sanitize();
        s.imported_from_vb = imported;
        s
    }

    fn decrypt_credentials(&mut self) {
        self.dexcom_password.clear();
        self.dexcom_password_unreadable = false;
        if !self.encrypted_dexcom_password.trim().is_empty() {
            match unprotect(&self.encrypted_dexcom_password) {
                Some(p) => self.dexcom_password = p,
                None => self.dexcom_password_unreadable = true,
            }
        }
        self.nightscout_token.clear();
        self.nightscout_token_unreadable = false;
        if !self.encrypted_nightscout_token.trim().is_empty() {
            match unprotect(&self.encrypted_nightscout_token) {
                Some(t) => self.nightscout_token = t,
                None => self.nightscout_token_unreadable = true,
            }
        }
    }

    /// Saves atomically (temp file + rename, previous version kept as .bak).
    /// Returns false and sets `last_save_error` on failure; nothing is written in that case.
    pub fn save(&mut self) -> bool {
        let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.last_save_error.clear();
        let r = (|| -> Result<(), String> {
            create_private_dir(&data_folder()).map_err(|e| e.to_string())?;

            if self.dexcom_password.is_empty() {
                if !self.dexcom_password_unreadable {
                    self.encrypted_dexcom_password.clear();
                }
            } else {
                self.encrypted_dexcom_password =
                    protect(&self.dexcom_password, "dexcom-password").ok_or("The Dexcom password could not be stored securely.")?;
                self.dexcom_password_unreadable = false;
            }
            if self.nightscout_token.is_empty() {
                if !self.nightscout_token_unreadable {
                    self.encrypted_nightscout_token.clear();
                }
            } else {
                self.encrypted_nightscout_token =
                    protect(&self.nightscout_token, "nightscout-token").ok_or("The Nightscout secret/token could not be stored securely.")?;
                self.nightscout_token_unreadable = false;
            }

            let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
            let tmp = data_folder().join("settings.json.tmp");
            write_private(&tmp, &json).map_err(|e| e.to_string())?;
            if file_path().exists() {
                let _ = std::fs::copy(file_path(), backup_path());
            }
            std::fs::rename(&tmp, file_path()).map_err(|e| e.to_string())?;
            Ok(())
        })();
        match r {
            Ok(()) => true,
            Err(e) => {
                self.last_save_error = e;
                false
            }
        }
    }
}

fn try_read(path: &PathBuf) -> Option<AppSettings> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    let mut s: AppSettings = serde_json::from_str(text).ok()?;
    s.decrypt_credentials();
    Some(s)
}

// -------------------------------------------------------------------------------------------------
// Windows DPAPI (current user) with app-specific entropy
// -------------------------------------------------------------------------------------------------

#[cfg(windows)]
use windows::Win32::Foundation::{HLOCAL, LocalFree};
#[cfg(windows)]
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

#[cfg(windows)]
fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

#[cfg(windows)]
fn take_blob(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        v
    }
}

#[cfg(windows)]
fn protect(plain: &str, _label: &str) -> Option<String> {
    if plain.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let input = blob(plain.as_bytes());
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        Some(B64.encode(take_blob(out)))
    }
}

/// `None` on failure, so "undecryptable" can be told apart from "empty".
#[cfg(windows)]
fn unprotect(text: &str) -> Option<String> {
    if text.is_empty() {
        return Some(String::new());
    }
    let raw = B64.decode(text.trim()).ok()?;
    let attempt = |entropy: Option<&CRYPT_INTEGER_BLOB>| unsafe {
        let input = blob(&raw);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&input, None, entropy.map(|e| e as *const _), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        String::from_utf8(take_blob(out)).ok()
    };
    let entropy = blob(ENTROPY);
    // Values written by older versions used no entropy; they are re-encrypted with entropy on next save.
    attempt(Some(&entropy)).or_else(|| attempt(None))
}

// -------------------------------------------------------------------------------------------------
// Linux: Secret Service (GNOME Keyring / KWallet) with a private-file fallback
// -------------------------------------------------------------------------------------------------

#[cfg(unix)]
const KEYRING_SERVICE: &str = "DexNSViewer";

/// Stores the secret in the desktop keyring and returns a marker for settings.json. If no keyring is
/// available the value is kept (base64, not encrypted) in settings.json, which is created mode 0600.
#[cfg(unix)]
fn protect(plain: &str, label: &str) -> Option<String> {
    if plain.is_empty() {
        return Some(String::new());
    }
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, label) {
        if entry.set_password(plain).is_ok() {
            return Some(format!("keyring:{label}"));
        }
    }
    crate::log_line("[settings] no Secret Service keyring available; storing the secret in the 0600 settings file");
    Some(format!("plain:{}", B64.encode(plain)))
}

/// `None` on failure, so "undecryptable" can be told apart from "empty".
#[cfg(unix)]
fn unprotect(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    if let Some(label) = text.strip_prefix("keyring:") {
        return keyring::Entry::new(KEYRING_SERVICE, label).ok()?.get_password().ok();
    }
    let raw = B64.decode(text.strip_prefix("plain:")?).ok()?;
    String::from_utf8(raw).ok()
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())
}

#[cfg(windows)]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

#[cfg(unix)]
fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}
