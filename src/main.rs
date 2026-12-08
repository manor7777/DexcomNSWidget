#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg_attr(windows, path = "audio.rs")]
#[cfg_attr(unix, path = "audio_linux.rs")]
mod audio;
#[cfg(windows)]
mod autostart;
mod dexcom;
#[cfg(windows)]
mod gfx;
mod http;
#[cfg(unix)]
mod linux;
mod monitor;
mod nightscout;
#[cfg(windows)]
mod render;
mod settings;
#[cfg(windows)]
mod settings_ui;
#[cfg(windows)]
mod window;

#[cfg(windows)]
use settings::AppSettings;
use std::io::Write;
#[cfg(windows)]
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::Win32::UI::Controls::{ICC_STANDARD_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::*;
#[cfg(windows)]
use windows::core::{PCWSTR, w};

#[cfg(windows)]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn message_box(owner: Option<windows::Win32::Foundation::HWND>, text: &str, title: &str, style: MESSAGEBOX_STYLE) {
    let (t, c) = (wide(text), wide(title));
    unsafe {
        MessageBoxW(owner, PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style);
    }
}

/// Appends to `error.log` in the data folder (rotated to `error.log.old` at 512 KB). Never panics.
pub fn log_line(text: &str) {
    let _ = (|| -> std::io::Result<()> {
        let dir = settings::data_folder();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("error.log");
        if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
            // Keep the previous log (e.g. what led up to a crash) instead of throwing it away.
            let _ = std::fs::rename(&path, dir.join("error.log.old"));
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(f, "[{}] {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), text)
    })();
}

#[cfg(unix)]
fn main() {
    std::panic::set_hook(Box::new(|info| {
        log_line(&format!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture()));
    }));
    linux::run();
}

#[cfg(windows)]
fn main() {
    std::panic::set_hook(Box::new(|info| {
        log_line(&format!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture()));
    }));

    unsafe {
        let name = w!("Local\\DexNSViewer.Rust.SingleInstance");
        let _mutex = CreateMutexW(None, true, name);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            message_box(None, "The glucose monitor is already running (check the system tray).", "Already running", MB_OK | MB_ICONINFORMATION);
            return;
        }

        // Fatal failure: say so loudly - a silently dead glucose monitor is dangerous.
        let r = std::panic::catch_unwind(|| run());
        if r.is_err() {
            message_box(
                None,
                &format!(
                    "The glucose monitor has crashed and will close.\n\nGLUCOSE ALARMS ARE NOT ACTIVE until you restart it.\nDetails were written to: {}",
                    settings::data_folder().join("error.log").display()
                ),
                "Glucose monitor stopped",
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

#[cfg(windows)]
fn run() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_UPDOWN_CLASS | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    }
    window::enable_dark_menus();

    let settings = AppSettings::load();
    window::set_initial_topmost(settings.top_most);
    let hwnd = window::create_main_window().expect("could not create the main window");
    let dpi = window::window_dpi(hwnd);
    window::install_app(app::App::new(hwnd, settings, dpi));
    window::with_app(|a| a.on_load());
    window::tray_add(hwnd);
    autostart::refresh_path();
    window::with_app(|a| {
        if a.settings.imported_from_vb {
            window::tray_balloon(hwnd, "Settings imported", "Your settings were imported from the VB.NET version.");
        }
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    window::remove_app();
}
