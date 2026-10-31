//! Looping alarm playback (MCI) and platform detection (port of PlatformHelper.vb).

use crate::wide;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONEXCLAMATION, MB_OK, MESSAGEBOX_STYLE};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::core::{PCSTR, PCWSTR, w};

/// True under Wine / Proton / Bottles (no DWM acrylic there).
pub fn is_linux_or_wine() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| unsafe {
        match GetModuleHandleW(w!("ntdll.dll")) {
            Ok(h) => GetProcAddress(h, PCSTR(b"wine_get_version\0".as_ptr())).is_some(),
            Err(_) => false,
        }
    })
}

#[allow(dead_code)]
pub enum SystemSound {
    Exclamation,
    Hand,
    Beep,
}

pub fn play_system_sound(s: SystemSound) {
    let style: MESSAGEBOX_STYLE = match s {
        SystemSound::Exclamation => MB_ICONEXCLAMATION,
        SystemSound::Hand => MB_ICONERROR,
        SystemSound::Beep => MB_OK,
    };
    unsafe {
        let _ = MessageBeep(style);
    }
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Plays a looping alarm sound (WAV or MP3 through the MCI "mpegvideo" device, which supports `repeat`
/// for both). Every instance uses its own MCI alias so instances never interfere with each other.
pub struct AlarmPlayer {
    alias: String,
    open: bool,
}

fn mci(cmd: &str) -> bool {
    let c = wide(cmd);
    unsafe { mciSendStringW(PCWSTR(c.as_ptr()), None, None) == 0 }
}

impl AlarmPlayer {
    pub fn new() -> Self {
        Self { alias: format!("DexAlarm{}", COUNTER.fetch_add(1, Ordering::Relaxed) + 1), open: false }
    }

    pub fn is_playing(&self) -> bool {
        self.open
    }

    /// Starts looping playback. Returns false (and plays nothing) if the file is missing, invalid or
    /// playback could not be started, so the caller can fall back to a system sound.
    pub fn play(&mut self, path: &str) -> bool {
        self.stop();
        if path.trim().is_empty() || !std::path::Path::new(path).is_file() || path.contains('"') {
            return false;
        }
        if !mci(&format!("open \"{path}\" type mpegvideo alias {}", self.alias)) {
            return false;
        }
        self.open = true;
        if !mci(&format!("play {} repeat", self.alias)) {
            self.stop();
            return false;
        }
        true
    }

    pub fn stop(&mut self) {
        if self.open {
            mci(&format!("stop {}", self.alias));
            mci(&format!("close {}", self.alias));
            self.open = false;
        }
    }
}

impl Drop for AlarmPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}
