//! Main window procedure, tray icon and context menu.

use crate::app::{App, WM_FETCH_DONE, WM_TRAY};
use crate::audio::{SystemSound, is_linux_or_wine, play_system_sound};
use crate::render::Renderer;
use crate::settings::AppSettings;
use crate::{log_line, settings_ui, wide};
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Runs `f` on the app state. `None` if the state is currently borrowed (a re-entrant message sent
/// from inside one of the app's own window calls) - such messages are safely ignored.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|c| {
        let mut g = c.try_borrow_mut().ok()?;
        let a = g.as_mut()?;
        let r = f(a);
        a.sync(); // apply the repaint / relayout the monitor asked for
        Some(r)
    })
}

const CLASS: PCWSTR = w!("DexNSViewerMainWindow");
const ID_RGB: usize = 1;
const ID_MAGNIFIER: usize = 2;
const ID_SNOOZE: usize = 3;
const ID_REFRESH: usize = 4;
const ID_SETTINGS: usize = 5;
const ID_RESETPOS: usize = 6;
const ID_EXIT: usize = 7;

fn hinstance() -> HINSTANCE {
    unsafe { HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0) }
}

pub fn create_main_window() -> windows::core::Result<HWND> {
    unsafe {
        let hi = hinstance();
        let icon = LoadIconW(Some(hi), PCWSTR(1 as *const u16)).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hi,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));

        let top_most = APP_TOPMOST.with(|t| t.get());
        CreateWindowExW(
            WS_EX_TOOLWINDOW | if top_most { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) },
            CLASS,
            w!("Glucose Monitor"),
            WS_POPUP,
            100,
            100,
            205,
            96,
            None,
            None,
            Some(hi),
            None,
        )
    }
}

thread_local! {
    static APP_TOPMOST: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub fn set_initial_topmost(v: bool) {
    APP_TOPMOST.with(|t| t.set(v));
}

pub fn install_app(app: App) {
    APP.with(|c| *c.borrow_mut() = Some(app));
}

pub fn remove_app() {
    APP.with(|c| *c.borrow_mut() = None);
}

/// Dark popup menus (Windows 10 1903+; undocumented uxtheme ordinals, harmless if unavailable).
pub fn enable_dark_menus() {
    unsafe {
        let Ok(h) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set_mode) = GetProcAddress(h, PCSTR(135 as *const u8)) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            f(2); // ForceDark
        }
        if let Some(flush) = GetProcAddress(h, PCSTR(136 as *const u8)) {
            let f: unsafe extern "system" fn() = std::mem::transmute(flush);
            f();
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Tray
// -------------------------------------------------------------------------------------------------

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON);
        if let Ok(h) = LoadImageW(Some(hinstance()), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            nid.hIcon = HICON(h.0);
        }
    }
    let tip = wide("Dexcom / Nightscout Monitor");
    for (i, c) in tip.iter().take(127).enumerate() {
        nid.szTip[i] = *c;
    }
    nid
}

pub fn tray_add(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd));
    }
}

/// Shows the current reading in the tray icon's tooltip (at most 127 characters).
pub fn tray_set_tip(hwnd: HWND, tip: &str) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_TIP;
    nid.szTip = [0; 128];
    for (i, c) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = c;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn tray_balloon(hwnd: HWND, title: &str, text: &str) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    for (i, c) in wide(text).iter().take(255).enumerate() {
        nid.szInfo[i] = *c;
    }
    for (i, c) in wide(title).iter().take(63).enumerate() {
        nid.szInfoTitle[i] = *c;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
    }
}

// -------------------------------------------------------------------------------------------------
// Context menu
// -------------------------------------------------------------------------------------------------

fn show_menu(hwnd: HWND) {
    let Some((rgb_on, mag_on, snooze_text)) =
        with_app(|a| (a.settings.rgb_mode_enabled, a.settings.magnifier_enabled, a.snooze_menu_text()))
    else {
        return;
    };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let t = wide(text);
            let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(t.as_ptr()));
        };
        let sep = || {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        };
        if is_linux_or_wine() {
            add(ID_RGB, "Classy RGB Glow (Disabled on Linux)", MF_GRAYED);
        } else {
            add(ID_RGB, "Classy RGB Glow", if rgb_on { MF_CHECKED } else { MF_UNCHECKED });
        }
        add(ID_MAGNIFIER, "Magnifier Lens", if mag_on { MF_CHECKED } else { MF_UNCHECKED });
        sep();
        add(ID_SNOOZE, &snooze_text, MENU_ITEM_FLAGS(0));
        sep();
        add(ID_REFRESH, "Refresh Data", MENU_ITEM_FLAGS(0));
        sep();
        add(ID_SETTINGS, "Settings", MENU_ITEM_FLAGS(0));
        add(ID_RESETPOS, "Reset Window Position", MENU_ITEM_FLAGS(0));
        sep();
        add(ID_EXIT, "Exit", MENU_ITEM_FLAGS(0));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        run_command(hwnd, cmd.0 as usize);
    }
}

fn run_command(hwnd: HWND, cmd: usize) {
    unsafe {
        match cmd {
            ID_RGB => {
                with_app(|a| a.toggle_rgb());
            }
            ID_MAGNIFIER => {
                with_app(|a| a.toggle_magnifier());
            }
            ID_SNOOZE => {
                with_app(|a| a.toggle_snooze());
            }
            ID_REFRESH => {
                with_app(|a| a.refresh());
            }
            ID_SETTINGS => open_settings(hwnd),
            ID_RESETPOS => {
                with_app(|a| a.reset_position());
            }
            ID_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

fn source_key(s: &AppSettings) -> String {
    format!("{}|{}|{}|{}|{}", s.dexcom_username, s.dexcom_password, s.dexcom_server, s.nightscout_url, s.nightscout_token)
}

fn open_settings(hwnd: HWND) {
    let Some(current) = with_app(|a| a.settings.clone()) else { return };
    let before = source_key(&current);

    let owner = unsafe { if IsWindowVisible(hwnd).as_bool() { Some(hwnd) } else { None } };
    let result = settings_ui::show(owner, current, |active| {
        with_app(|a| a.set_banner_test(active));
    });
    with_app(|a| a.set_banner_test(false));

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
// Window procedure
// -------------------------------------------------------------------------------------------------

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // A panic in one handler must not kill the monitor (and its alarms): log it and carry on.
    match catch_unwind(AssertUnwindSafe(|| wnd_proc_inner(hwnd, msg, wp, lp))) {
        Ok(r) => r,
        Err(_) => {
            log_line("[UI thread] panic in window procedure");
            play_system_sound(SystemSound::Hand);
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

fn wnd_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let x = (lp.0 & 0xffff) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;

        if msg == TASKBAR_CREATED.with(|t| t.get()) && msg != 0 {
            tray_add(hwnd);
            return LRESULT(0);
        }

        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let painted = with_app(|a| {
                    if a.renderer.is_none() {
                        a.renderer = Renderer::new().ok();
                    }
                    if let Some(mut r) = a.renderer.take() {
                        r.paint(a, hdc);
                        a.renderer = Some(r);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                if painted.is_none() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                with_app(|a| a.on_timer(wp.0));
                return LRESULT(0);
            }
            WM_FETCH_DONE => {
                with_app(|a| a.drain_fetch_results());
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let need_track = with_app(|a| {
                    let t = !a.mouse_tracking;
                    a.mouse_tracking = true;
                    a.on_mouse_move(x, y);
                    t
                })
                .unwrap_or(false);
                if need_track {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                with_app(|a| a.on_mouse_leave());
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                // The drag runs a modal loop, so it must start after the state borrow has been released.
                if with_app(|a| a.on_left_down(x, y)).unwrap_or(false) {
                    let _ = ReleaseCapture();
                    SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                show_menu(hwnd);
                return LRESULT(0);
            }
            WM_ACTIVATEAPP if wp.0 == 0 => {
                with_app(|a| a.reassert_topmost());
            }
            WM_MOVE => {
                with_app(|a| a.on_moved());
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                let r = *(lp.0 as *const RECT);
                with_app(|a| a.on_dpi_changed(dpi, r));
                return LRESULT(0);
            }
            // Debug builds only: lets automated UI tests run a menu command without driving the popup.
            #[cfg(debug_assertions)]
            m if m == WM_APP + 9 => {
                run_command(hwnd, wp.0);
                return LRESULT(0);
            }
            WM_TRAY => {
                match (lp.0 & 0xffff) as u32 {
                    WM_RBUTTONUP => show_menu(hwnd),
                    WM_LBUTTONDBLCLK => {
                        with_app(|a| a.toggle_visible());
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                with_app(|a| a.on_close());
                tray_remove(hwnd);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub fn window_dpi(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 96 } else { d }
}
