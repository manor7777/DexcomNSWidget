#![windows_subsystem = "windows"]

mod app;
mod audio;
mod autostart;
mod dexcom;
mod gfx;
mod http;
mod nightscout;
mod render;
mod settings;
mod settings_ui;
mod window;

use settings::AppSettings;
use std::io::Write;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{ICC_STANDARD_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn message_box(owner: Option<windows::Win32::Foundation::HWND>, text: &str, title: &str, style: MESSAGEBOX_STYLE) {
    let (t, c) = (wide(text), wide(title));
    unsafe {
        MessageBoxW(owner, PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style);
    }
}

/// Appends to `error.log` in the data folder (capped at 512 KB). Never panics.
pub fn log_line(text: &str) {
    let _ = (|| -> std::io::Result<()> {
        let dir = settings::data_folder();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("error.log");
        if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
            let _ = std::fs::remove_file(&path);
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(f, "[{}] {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), text)
    })();
}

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
