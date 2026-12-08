//! Tray icon (StatusNotifierItem via ksni). GNOME needs the AppIndicator extension, which Ubuntu ships
//! enabled; if no tray host exists the widget still works through its right-click menu.

use super::{Cmd, run_command};
use gtk::cairo;
use gtk::glib;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon, MenuItem};

const ICON_PNG: &[u8] = include_bytes!("../../assets/icons/dexns-viewer-64.png");

#[derive(Clone, PartialEq, Debug)]
pub struct TrayState {
    pub rgb: bool,
    pub magnifier: bool,
    pub snooze: String,
    /// Current reading, shown as the tray item's title and tooltip.
    pub tip: String,
}

pub struct DexTray {
    pub state: TrayState,
}

pub struct TrayHandle(Handle<DexTray>);

impl TrayHandle {
    pub fn update(&self, f: impl FnOnce(&mut DexTray) + Send + 'static) {
        let _ = self.0.update(f);
    }
}

/// Menu callbacks run on the tray thread; hop to the GTK main thread before touching the app.
fn send(cmd: Cmd) {
    glib::MainContext::default().invoke(move || run_command(cmd));
}

fn icon() -> Vec<Icon> {
    let Ok(surf) = cairo::ImageSurface::create_from_png(&mut std::io::Cursor::new(ICON_PNG)) else { return Vec::new() };
    let (w, h, stride) = (surf.width(), surf.height(), surf.stride() as usize);
    let Ok(data) = surf.take_data() else { return Vec::new() };
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        for x in 0..w as usize {
            // cairo ARGB32 is premultiplied, native-endian; SNI wants straight alpha as A,R,G,B bytes.
            let px = u32::from_ne_bytes(data[y * stride + x * 4..y * stride + x * 4 + 4].try_into().unwrap());
            let (a, r, g, b) = ((px >> 24) as u8, (px >> 16) as u8, (px >> 8) as u8, px as u8);
            let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
            out.extend_from_slice(&[a, un(r), un(g), un(b)]);
        }
    }
    vec![Icon { width: w, height: h, data: out }]
}

impl ksni::Tray for DexTray {
    fn id(&self) -> String {
        "dexns-viewer".into()
    }
    fn title(&self) -> String {
        self.state.tip.lines().next().unwrap_or("Dexcom / Nightscout Viewer").to_string()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let mut lines = self.state.tip.lines();
        ksni::ToolTip {
            title: lines.next().unwrap_or("Dexcom / Nightscout Viewer").to_string(),
            description: lines.collect::<Vec<_>>().join("\n"),
            ..Default::default()
        }
    }
    fn icon_name(&self) -> String {
        "dexns-viewer".into()
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        icon()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        send(Cmd::ToggleVisible);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, cmd: Cmd| -> MenuItem<Self> {
            StandardItem { label: label.into(), activate: Box::new(move |_| send(cmd)), ..Default::default() }.into()
        };
        let check = |label: &str, checked: bool, cmd: Cmd| -> MenuItem<Self> {
            CheckmarkItem { label: label.into(), checked, activate: Box::new(move |_| send(cmd)), ..Default::default() }.into()
        };
        vec![
            item("Show / Hide Widget", Cmd::ToggleVisible),
            MenuItem::Separator,
            check("Classy RGB Glow", self.state.rgb, Cmd::Rgb),
            check("Magnifier Lens", self.state.magnifier, Cmd::Magnifier),
            MenuItem::Separator,
            item(&self.state.snooze, Cmd::Snooze),
            MenuItem::Separator,
            item("Refresh Data", Cmd::Refresh),
            MenuItem::Separator,
            item("Settings", Cmd::Settings),
            item("Reset Window Position", Cmd::ResetPos),
            MenuItem::Separator,
            item("Exit", Cmd::Exit),
        ]
    }
}

/// `None` when there is no session bus or no tray host.
pub fn spawn() -> Option<TrayHandle> {
    let tray = DexTray { state: TrayState { rgb: false, magnifier: false, snooze: "Snooze Alarm".into(), tip: String::new() } };
    match tray.spawn() {
        Ok(h) => Some(TrayHandle(h)),
        Err(e) => {
            crate::log_line(&format!("[tray] unavailable: {e}"));
            None
        }
    }
}
