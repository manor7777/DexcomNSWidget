//! Settings window: a modern Windows 11 style page, custom drawn with Direct2D on a Mica backdrop
//! (sidebar navigation, card sections, toggle switches, segmented control, slider, steppers).
//! Only the text inputs are native EDIT controls, placed inside painted rounded fields.

use crate::audio::{AlarmPlayer, is_linux_or_wine};
use crate::gfx::Surface;
use crate::nightscout;
use crate::settings::{self, AppSettings, MG_DL_PER_MMOL};
use crate::{autostart, message_box, wide};
use std::sync::OnceLock;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

type Rgb = (u8, u8, u8);
type R4 = (f32, f32, f32, f32);

const ACCENT: Rgb = (96, 205, 255);
const WHITE: Rgb = (255, 255, 255);
const FIELD_BG: Rgb = (50, 50, 54);
const CLIENT_W: f32 = 720.0;
const CLIENT_H: f32 = 580.0;
const FOOTER_Y: f32 = 520.0;

// layout of the content column
const CX: f32 = 214.0;
const CW: f32 = 478.0;
const RX: f32 = CX + CW - 16.0; // right edge for row controls

// toggles
const T_ALARM: usize = 0; // 0..=3
const T_RES: usize = 4;
const T_START: usize = 5;
const T_TOP: usize = 6;
const T_RGB: usize = 7;
const T_MAG: usize = 8;
const T_FALL: usize = 9;
const T_PRED: usize = 10;
// text edits (the sound-path edits are tracked in `sound_edit`)
const E_USER: usize = 0;
const E_PASS: usize = 1;
const E_NSURL: usize = 2;
const E_NSTOKEN: usize = 3;
// numeric boxes
const N_REFRESH: usize = 0;
const N_SNOOZE: usize = 1;
const N_THRESH: usize = 2; // 2..=5
const N_RES: usize = 6;

const ID_EDIT: i32 = 500;

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Save,
    Cancel,
    Browse(usize),
    Play(usize),
    TestBanner,
}

enum Kind {
    SidebarTitle,
    Nav(usize, &'static str, &'static str),
    Title(&'static str),
    Heading(&'static str),
    Card,
    Divider,
    Label(&'static str, &'static str),
    Dot(Rgb),
    Toggle(usize),
    Seg(usize, &'static [&'static str]),
    Button(&'static str, bool, Act),
    Stepper(usize),
    Field,
    Slider,
}

struct Item {
    page: Option<usize>,
    r: R4,
    kind: Kind,
}

struct EditRef {
    hwnd: HWND,
    item: usize,
}

struct NumBox {
    edit: usize,
    min: f64,
    max: f64,
    inc: f64,
    decimals: usize,
    value: f64,
}

struct Fmts {
    body: IDWriteTextFormat,
    body_v: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    title: IDWriteTextFormat,
    heading: IDWriteTextFormat,
    sidebar_title: IDWriteTextFormat,
    center: IDWriteTextFormat,
    center_bold: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
}

struct Dlg {
    hwnd: HWND,
    dpi: u32,
    font: HFONT,
    edit_brush: HBRUSH,
    mica: bool,

    surf: Surface,
    dwrite: IDWriteFactory,
    fmts: Option<Fmts>,

    settings: AppSettings,
    test_banner: Box<dyn Fn(bool)>,

    items: Vec<Item>,
    page: usize,
    hover: Option<(usize, u8)>,
    pressed: Option<(usize, u8)>,
    dragging: bool,
    tracking: bool,
    focus_edit: Option<HWND>,

    edits: Vec<EditRef>,
    sound_edit: [usize; 4],
    nums: Vec<NumBox>,
    toggles: [bool; 11],
    segs: [usize; 2],
    scale: f64,

    // Thresholds are kept in mg/dL (0 = extreme low, 1 = low, 2 = high, 3 = extreme high). They are only
    // changed when the user edits a box, so merely opening the dialog, saving, or switching units never
    // alters a threshold through rounding.
    raw_mgdl: [f64; 4],
    display_mmol: bool,
    suppress: bool,

    banner_testing: bool,
    tester: AlarmPlayer,
    playing: Option<usize>,

    done: bool,
    accepted: bool,
}

/// Shows the dialog modally. Returns the edited settings if the user pressed Save.
pub fn show(owner: Option<HWND>, settings: AppSettings, test_banner: impl Fn(bool) + 'static) -> Option<AppSettings> {
    unsafe {
        let hi = windows::Win32::Foundation::HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        static CLASS: OnceLock<()> = OnceLock::new();
        CLASS.get_or_init(|| {
            let icon = LoadIconW(Some(hi), PCWSTR(1 as *const u16)).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(dlg_proc),
                hInstance: hi,
                hIcon: icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("DexNSViewerSettings"),
                ..Default::default()
            };
            RegisterClassW(&wc);
        });

        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let ex = if owner.is_none() { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let Ok(hwnd) = CreateWindowExW(ex, w!("DexNSViewerSettings"), w!("Settings"), style, 0, 0, 100, 100, owner, None, Some(hi), None)
        else {
            return None;
        };
        let dpi = GetDpiForWindow(hwnd).max(96);

        let (Ok(surf), Ok(dwrite)) = (Surface::new(), DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)) else {
            let _ = DestroyWindow(hwnd);
            return None;
        };

        let mut dlg = Box::new(Dlg {
            hwnd,
            dpi,
            font: make_font(14, dpi),
            edit_brush: CreateSolidBrush(colorref(FIELD_BG)),
            mica: false,
            surf,
            dwrite,
            fmts: None,
            settings,
            test_banner: Box::new(test_banner),
            items: Vec::new(),
            page: 0,
            hover: None,
            pressed: None,
            dragging: false,
            tracking: false,
            focus_edit: None,
            edits: Vec::new(),
            sound_edit: [0; 4],
            nums: Vec::new(),
            toggles: [false; 11],
            segs: [0; 2],
            scale: 1.0,
            raw_mgdl: [0.0; 4],
            display_mmol: true,
            suppress: true,
            banner_testing: false,
            tester: AlarmPlayer::new(),
            playing: None,
            done: false,
            accepted: false,
        });
        let ptr: *mut Dlg = &mut *dlg;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        // Dark title bar + Mica backdrop (falls back to a solid background where unsupported).
        let one = 1i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &one as *const _ as _, 4);
        let mica_type = 2i32; // DWMSBT_MAINWINDOW
        let ok = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(38), &mica_type as *const _ as _, 4).is_ok();
        (*ptr).mica = ok && !is_linux_or_wine();
        if (*ptr).mica {
            let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        }

        (*ptr).build();

        let (cw, ch) = ((*ptr).px(CLIENT_W), (*ptr).px(CLIENT_H));
        let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, dpi);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        // Centre on the work area of the monitor the widget is on (never partly off-screen).
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = MonitorFromWindow(owner.unwrap_or(hwnd), MONITOR_DEFAULTTONEAREST);
        let area = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }
        };
        let x = (area.left + ((area.right - area.left) - ww) / 2).clamp(area.left, (area.right - ww).max(area.left));
        let y = (area.top + ((area.bottom - area.top) - wh) / 2).clamp(area.top, (area.bottom - wh).max(area.top));
        let _ = SetWindowPos(hwnd, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
        (*ptr).place_edits();
        (*ptr).show_page_edits();

        if let Some(o) = owner {
            let _ = EnableWindow(o, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        while !(*ptr).done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && GetAncestor(msg.hwnd, GA_ROOT) == hwnd {
                if msg.wParam.0 as u16 == VK_ESCAPE.0 {
                    (*ptr).done = true;
                    continue;
                }
                if msg.wParam.0 as u16 == VK_RETURN.0 {
                    (*ptr).save();
                    continue;
                }
            }
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if let Some(o) = owner {
            let _ = EnableWindow(o, true);
            let _ = SetForegroundWindow(o);
        }
        let _ = DestroyWindow(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);

        let d = &mut *ptr;
        if d.banner_testing {
            (d.test_banner)(false);
        }
        d.tester.stop();
        let _ = DeleteObject(d.font.into());
        let _ = DeleteObject(d.edit_brush.into());
        if d.accepted { Some(d.settings.clone()) } else { None }
    }
}

fn colorref(c: Rgb) -> windows::Win32::Foundation::COLORREF {
    windows::Win32::Foundation::COLORREF(c.0 as u32 | (c.1 as u32) << 8 | (c.2 as u32) << 16)
}

fn make_font(px: i32, dpi: u32) -> HFONT {
    unsafe {
        CreateFontW(
            -(px * dpi as i32 / 96),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

fn text_of(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn set_text(h: HWND, s: &str) {
    let t = wide(s);
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(t.as_ptr()));
    }
}

fn fmt_num(v: f64, decimals: usize) -> String {
    format!("{v:.decimals$}")
}

fn col(c: Rgb, a: u8) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.0 as f32 / 255.0, g: c.1 as f32 / 255.0, b: c.2 as f32 / 255.0, a: a as f32 / 255.0 }
}

fn d2r(r: R4) -> D2D_RECT_F {
    D2D_RECT_F { left: r.0, top: r.1, right: r.0 + r.2, bottom: r.1 + r.3 }
}

fn inside(r: R4, x: f32, y: f32) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

fn make_format(
    dw: &IDWriteFactory,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    center: bool,
    v_center: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        if center {
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        }
        if center || v_center {
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        }
        Ok(f)
    }
}

impl Dlg {
    fn px(&self, dip: f32) -> i32 {
        (dip * self.dpi as f32 / 96.0).round() as i32
    }

    fn unit(&self) -> &'static str {
        if self.display_mmol { "mmol/L" } else { "mg/dL" }
    }

    // ---------------------------------------------------------------------------------------------
    // Construction
    // ---------------------------------------------------------------------------------------------

    fn push(&mut self, page: Option<usize>, r: R4, kind: Kind) -> usize {
        self.items.push(Item { page, r, kind });
        self.items.len() - 1
    }

    fn row_label(&mut self, page: usize, x: f32, y: f32, title: &'static str, sub: &'static str) {
        let ty = if sub.is_empty() { y + 16.0 } else { y + 7.0 };
        self.push(Some(page), (x, ty, 300.0, 40.0), Kind::Label(title, sub));
    }

    fn add_edit(&mut self, item: usize, password: bool, center: bool, text: &str) -> usize {
        let style = WS_CHILD.0
            | WS_VISIBLE.0
            | WS_TABSTOP.0
            | ES_AUTOHSCROLL as u32
            | if password { ES_PASSWORD as u32 } else { 0 }
            | if center { ES_CENTER as u32 } else { 0 };
        let t = wide(text);
        let idx = self.edits.len();
        unsafe {
            let hi = windows::Win32::Foundation::HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR(t.as_ptr()),
                WINDOW_STYLE(style),
                0,
                0,
                10,
                10,
                Some(self.hwnd),
                Some(HMENU((ID_EDIT + idx as i32) as usize as *mut _)),
                Some(hi),
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
            // GDI paints with alpha 0, which on the Mica (glass) surface would *add* to the backdrop instead
            // of covering it. A layered child with constant alpha 255 composites as fully opaque.
            SetWindowLongPtrW(h, GWL_EXSTYLE, GetWindowLongPtrW(h, GWL_EXSTYLE) | WS_EX_LAYERED.0 as isize);
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            self.edits.push(EditRef { hwnd: h, item });
        }
        idx
    }

    fn field(&mut self, page: usize, x: f32, y: f32, w_: f32, password: bool, text: &str) -> usize {
        let item = self.push(Some(page), (x, y, w_, 32.0), Kind::Field);
        self.add_edit(item, password, false, text)
    }

    fn stepper(&mut self, page: usize, x: f32, y: f32, min: f64, max: f64, inc: f64, decimals: usize, value: f64) {
        let n = self.nums.len();
        let item = self.push(Some(page), (x, y, 132.0, 32.0), Kind::Stepper(n));
        let edit = self.add_edit(item, false, true, &fmt_num(value.clamp(min, max), decimals));
        self.nums.push(NumBox { edit, min, max, inc, decimals, value: value.clamp(min, max) });
    }

    fn build(&mut self) {
        let s = self.settings.clone();
        self.display_mmol = s.is_mmol();
        self.raw_mgdl = [s.thresh_extreme_low, s.thresh_low, s.thresh_high, s.thresh_extreme_high];
        self.segs = [if s.dexcom_server.eq_ignore_ascii_case("US") { 1 } else { 0 }, if self.display_mmol { 0 } else { 1 }];
        self.scale = s.ui_scale as f64;
        self.toggles = [
            s.alarm_extreme_low_enabled,
            s.alarm_low_enabled,
            s.alarm_high_enabled,
            s.alarm_extreme_high_enabled,
            s.reservoir_warning_enabled,
            autostart::is_enabled(),
            s.top_most,
            s.rgb_mode_enabled,
            s.magnifier_enabled,
            s.alarm_falling_fast_enabled,
            s.alarm_predicted_low_enabled,
        ];

        // --- chrome ---
        self.push(None, (24.0, 22.0, 150.0, 32.0), Kind::SidebarTitle);
        for (i, (icon, name)) in [("\u{E77B}", "Sources"), ("\u{E7F4}", "Display"), ("\u{EA8F}", "Alarms"), ("\u{E713}", "System")].iter().enumerate() {
            self.push(None, (12.0, 76.0 + i as f32 * 44.0, 166.0, 40.0), Kind::Nav(i, icon, name));
        }
        self.push(None, (CLIENT_W - 16.0 - 96.0, 534.0, 96.0, 32.0), Kind::Button("Save", true, Act::Save));
        self.push(None, (CLIENT_W - 16.0 - 96.0 * 2.0 - 8.0, 534.0, 96.0, 32.0), Kind::Button("Cancel", false, Act::Cancel));

        // --- page 0: sources ---
        self.push(Some(0), (CX, 24.0, CW, 36.0), Kind::Title("Sources"));
        self.push(Some(0), (CX, 70.0, CW, 20.0), Kind::Heading("Dexcom Share"));
        self.push(Some(0), (CX, 94.0, CW, 156.0), Kind::Card);
        self.row_label(0, CX + 16.0, 94.0, "Username", "Your Dexcom account name");
        self.field(0, RX - 260.0, 104.0, 260.0, false, &s.dexcom_username);
        self.push(Some(0), (CX + 16.0, 146.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(0, CX + 16.0, 146.0, "Password", "");
        self.field(0, RX - 260.0, 156.0, 260.0, true, &s.dexcom_password);
        self.push(Some(0), (CX + 16.0, 198.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(0, CX + 16.0, 198.0, "Region", "Which Dexcom Share server to use");
        self.push(Some(0), (RX - 140.0, 208.0, 140.0, 32.0), Kind::Seg(0, &["EU", "US"]));

        self.push(Some(0), (CX, 272.0, CW, 20.0), Kind::Heading("Nightscout"));
        self.push(Some(0), (CX, 296.0, CW, 104.0), Kind::Card);
        self.row_label(0, CX + 16.0, 296.0, "Site address", "https://your-site.example.com");
        self.field(0, RX - 260.0, 306.0, 260.0, false, &s.nightscout_url);
        self.push(Some(0), (CX + 16.0, 348.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(0, CX + 16.0, 348.0, "API secret or token", "Only needed for private sites");
        self.field(0, RX - 260.0, 358.0, 260.0, true, &s.nightscout_token);

        // --- page 1: display ---
        self.push(Some(1), (CX, 24.0, CW, 36.0), Kind::Title("Display"));
        self.push(Some(1), (CX, 72.0, CW, 208.0), Kind::Card);
        self.row_label(1, CX + 16.0, 72.0, "Glucose unit", "Used everywhere in the widget");
        self.push(Some(1), (RX - 190.0, 82.0, 190.0, 32.0), Kind::Seg(1, &["mmol/L", "mg/dL"]));
        self.push(Some(1), (CX + 16.0, 124.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(1, CX + 16.0, 124.0, "Interface scale", "Size of the floating widget");
        self.push(Some(1), (RX - 250.0, 134.0, 250.0, 32.0), Kind::Slider);
        self.push(Some(1), (CX + 16.0, 176.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(1, CX + 16.0, 176.0, "Refresh interval", "Seconds between checks");
        self.stepper(1, RX - 132.0, 186.0, settings::MIN_REFRESH_SECONDS as f64, settings::MAX_REFRESH_SECONDS as f64, 1.0, 0, s.refresh_interval_seconds as f64);
        self.push(Some(1), (CX + 16.0, 228.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(1, CX + 16.0, 228.0, "Snooze length", "Minutes alarms stay quiet");
        self.stepper(1, RX - 132.0, 238.0, 1.0, 720.0, 1.0, 0, s.snooze_minutes.max(1) as f64);

        self.push(Some(1), (CX, 298.0, CW, 20.0), Kind::Heading("Window"));
        self.push(Some(1), (CX, 322.0, CW, 156.0), Kind::Card);
        self.row_label(1, CX + 16.0, 322.0, "Always on top", "Keep the widget above other windows");
        self.push(Some(1), (RX - 40.0, 338.0, 40.0, 20.0), Kind::Toggle(T_TOP));
        self.push(Some(1), (CX + 16.0, 374.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(1, CX + 16.0, 374.0, "Classy RGB glow", "Animated colour wash behind the readings");
        self.push(Some(1), (RX - 40.0, 390.0, 40.0, 20.0), Kind::Toggle(T_RGB));
        self.push(Some(1), (CX + 16.0, 426.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(1, CX + 16.0, 426.0, "Magnifier lens", "Zoom the text under your cursor");
        self.push(Some(1), (RX - 40.0, 442.0, 40.0, 20.0), Kind::Toggle(T_MAG));

        // --- page 2: alarms ---
        self.push(Some(2), (CX, 24.0, CW, 36.0), Kind::Title("Alarms"));
        let names = ["Urgent low", "Low", "High", "Urgent high"];
        let subs = ["Loud alarm below {unit}", "Alarm below {unit}", "Alarm above {unit}", "Loud alarm above {unit}"];
        let dots = [(255, 69, 58), (255, 165, 0), (255, 165, 0), (255, 69, 58)];
        let sounds = [&s.alarm_extreme_low_sound, &s.alarm_low_sound, &s.alarm_high_sound, &s.alarm_extreme_high_sound];
        for i in 0..4usize {
            let y = 72.0 + i as f32 * 110.0;
            self.push(Some(2), (CX, y, CW, 100.0), Kind::Card);
            self.push(Some(2), (CX + 16.0, y + 20.0, 10.0, 10.0), Kind::Dot(dots[i]));
            self.push(Some(2), (CX + 38.0, y + 5.0, 220.0, 40.0), Kind::Label(names[i], subs[i]));
            self.stepper(2, RX - 40.0 - 16.0 - 132.0, y + 8.0, 1.0, 600.0, 1.0, 0, 1.0);
            self.push(Some(2), (RX - 40.0, y + 14.0, 40.0, 20.0), Kind::Toggle(T_ALARM + i));
            self.push(Some(2), (CX + 16.0, y + 49.0, CW - 32.0, 1.0), Kind::Divider);
            let e = self.field(2, CX + 16.0, y + 58.0, 298.0, false, sounds[i]);
            self.sound_edit[i] = e;
            self.push(Some(2), (CX + 16.0 + 298.0 + 8.0, y + 58.0, 72.0, 32.0), Kind::Button("Browse", false, Act::Browse(i)));
            self.push(Some(2), (CX + 16.0 + 298.0 + 8.0 + 72.0 + 8.0, y + 58.0, 60.0, 32.0), Kind::Button("Test", false, Act::Play(i)));
        }

        // --- page 3: system ---
        self.push(Some(3), (CX, 24.0, CW, 36.0), Kind::Title("System"));
        self.push(Some(3), (CX, 70.0, CW, 20.0), Kind::Heading("Startup"));
        self.push(Some(3), (CX, 94.0, CW, 56.0), Kind::Card);
        self.row_label(3, CX + 16.0, 94.0, "Start with Windows", "Launch automatically when you sign in");
        self.push(Some(3), (RX - 40.0, 112.0, 40.0, 20.0), Kind::Toggle(T_START));
        self.push(Some(3), (CX, 172.0, CW, 20.0), Kind::Heading("Low reservoir warning"));
        self.push(Some(3), (CX, 196.0, CW, 156.0), Kind::Card);
        self.row_label(3, CX + 16.0, 196.0, "Show warning banner", "Red banner when the pump reservoir runs low");
        self.push(Some(3), (RX - 40.0, 212.0, 40.0, 20.0), Kind::Toggle(T_RES));
        self.push(Some(3), (CX + 16.0, 248.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(3, CX + 16.0, 248.0, "Warn at or below", "Units of insulin remaining");
        self.stepper(3, RX - 132.0, 258.0, settings::MIN_RESERVOIR_WARNING_UNITS, settings::MAX_RESERVOIR_WARNING_UNITS, 1.0, 0, s.reservoir_warning_units);
        self.push(Some(3), (CX + 16.0, 300.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(3, CX + 16.0, 300.0, "Preview", "Show the banner on the widget");
        self.push(Some(3), (RX - 130.0, 310.0, 130.0, 32.0), Kind::Button("Test banner", false, Act::TestBanner));
        self.push(Some(3), (CX, 370.0, CW, 20.0), Kind::Heading("Early warnings"));
        self.push(Some(3), (CX, 394.0, CW, 104.0), Kind::Card);
        self.row_label(3, CX + 16.0, 394.0, "Falling fast", "Banner and warning sound at about -3 mg/dL per minute");
        self.push(Some(3), (RX - 40.0, 410.0, 40.0, 20.0), Kind::Toggle(T_FALL));
        self.push(Some(3), (CX + 16.0, 446.0, CW - 32.0, 1.0), Kind::Divider);
        self.row_label(3, CX + 16.0, 446.0, "Predicted low", "Banner and warning sound when Nightscout predicts a low");
        self.push(Some(3), (RX - 40.0, 462.0, 40.0, 20.0), Kind::Toggle(T_PRED));

        self.configure_threshold_boxes();
        self.show_thresholds();
        self.suppress = false;
    }

    fn place_edits(&self) {
        for e in &self.edits {
            let it = &self.items[e.item];
            let (x, y, w_, _) = it.r;
            let r = match it.kind {
                Kind::Stepper(_) => (x + 6.0, y + 7.0, 64.0, 18.0),
                _ => (x + 10.0, y + 7.0, w_ - 20.0, 18.0),
            };
            unsafe {
                let _ = SetWindowPos(e.hwnd, None, self.px(r.0), self.px(r.1), self.px(r.2), self.px(r.3), SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    fn show_page_edits(&self) {
        for e in &self.edits {
            let vis = self.items[e.item].page == Some(self.page);
            unsafe {
                let _ = ShowWindow(e.hwnd, if vis { SW_SHOWNA } else { SW_HIDE });
            }
        }
    }

    fn set_page(&mut self, p: usize) {
        if p == self.page {
            return;
        }
        self.page = p;
        self.show_page_edits();
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        self.invalidate();
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Numeric boxes
    // ---------------------------------------------------------------------------------------------

    fn set_value(&mut self, n: usize, v: f64) {
        let nb = &mut self.nums[n];
        let p = 10f64.powi(nb.decimals as i32);
        let v = ((v.clamp(nb.min, nb.max)) * p).round() / p;
        let changed = (v - nb.value).abs() > f64::EPSILON;
        nb.value = v;
        set_text(self.edits[nb.edit].hwnd, &fmt_num(v, nb.decimals));
        if changed && !self.suppress && (N_THRESH..N_THRESH + 4).contains(&n) {
            self.on_threshold_edited(n - N_THRESH);
        }
    }

    /// Commits typed text (called when focus leaves a box and on Save).
    fn commit(&mut self, n: usize) {
        let t = text_of(self.edits[self.nums[n].edit].hwnd).trim().replace(',', ".");
        let v = t.parse::<f64>().unwrap_or(self.nums[n].value);
        self.set_value(n, if v.is_finite() { v } else { self.nums[n].value });
    }

    fn step(&mut self, n: usize, dir: f64) {
        self.commit(n);
        let v = self.nums[n].value + dir * self.nums[n].inc;
        self.set_value(n, v);
    }

    fn configure_threshold_boxes(&mut self) {
        for i in 0..4 {
            let nb = &mut self.nums[N_THRESH + i];
            nb.min = 1.0;
            nb.max = 600.0;
            nb.decimals = if self.display_mmol { 1 } else { 0 };
            nb.inc = if self.display_mmol { 0.1 } else { 1.0 };
        }
    }

    fn show_thresholds(&mut self) {
        let was = self.suppress;
        self.suppress = true;
        for i in 0..4 {
            let shown = if self.display_mmol { (self.raw_mgdl[i] / MG_DL_PER_MMOL * 10.0).round() / 10.0 } else { self.raw_mgdl[i].round() };
            self.set_value(N_THRESH + i, shown);
        }
        self.suppress = was;
    }

    fn on_threshold_edited(&mut self, i: usize) {
        let shown = self.nums[N_THRESH + i].value;
        // Dexcom reports whole mg/dL, so whole mg/dL thresholds are exact (4.0 mmol/L -> 72, not 72.07).
        self.raw_mgdl[i] = if self.display_mmol { (shown * MG_DL_PER_MMOL).round() } else { shown };
    }

    /// Switching unit converts the thresholds instead of reinterpreting the numbers.
    fn on_unit_changed(&mut self) {
        let now_mmol = self.segs[1] == 0;
        if now_mmol == self.display_mmol {
            return;
        }
        self.suppress = true;
        self.display_mmol = now_mmol;
        self.configure_threshold_boxes();
        self.show_thresholds();
        self.suppress = false;
    }

    // ---------------------------------------------------------------------------------------------
    // Actions
    // ---------------------------------------------------------------------------------------------

    fn save(&mut self) {
        for n in 0..self.nums.len() {
            self.commit(n); // commit any number the user typed but hasn't tabbed out of yet
        }
        let [a, b, c, d] = self.raw_mgdl;
        if !settings::thresholds_are_valid(a, b, c, d) {
            self.set_page(2);
            message_box(
                Some(self.hwnd),
                "The glucose thresholds must be in ascending order (urgent low < low < high < urgent high) and between 20 and 600 mg/dL.",
                "Invalid thresholds",
                MB_OK | MB_ICONWARNING,
            );
            return;
        }

        let mut ns_url = text_of(self.edits[E_NSURL].hwnd).trim().to_string();
        let ns_token = text_of(self.edits[E_NSTOKEN].hwnd).trim().to_string();
        if !ns_url.is_empty() {
            match nightscout::validate_url(&ns_url, !ns_token.is_empty()) {
                Ok(n) => ns_url = n,
                Err(e) => {
                    self.set_page(0);
                    message_box(Some(self.hwnd), &e, "Nightscout URL", MB_OK | MB_ICONWARNING);
                    unsafe {
                        let _ = SetFocus(Some(self.edits[E_NSURL].hwnd));
                    }
                    return;
                }
            }
        }

        let t = self.toggles;
        let s = &mut self.settings;
        s.dexcom_username = text_of(self.edits[E_USER].hwnd).trim().to_string();
        s.dexcom_password = text_of(self.edits[E_PASS].hwnd);
        s.dexcom_server = if self.segs[0] == 1 { "US" } else { "EU" }.into();
        s.nightscout_url = ns_url;
        s.nightscout_token = ns_token;
        s.glucose_unit = if self.display_mmol { "mmol/L" } else { "mg/dL" }.into();
        s.ui_scale = self.scale as f32;
        s.refresh_interval_seconds = self.nums[N_REFRESH].value as i32;
        s.snooze_minutes = self.nums[N_SNOOZE].value as i32;
        s.thresh_extreme_low = a;
        s.thresh_low = b;
        s.thresh_high = c;
        s.thresh_extreme_high = d;
        s.alarm_extreme_low_enabled = t[T_ALARM];
        s.alarm_low_enabled = t[T_ALARM + 1];
        s.alarm_high_enabled = t[T_ALARM + 2];
        s.alarm_extreme_high_enabled = t[T_ALARM + 3];
        s.reservoir_warning_enabled = t[T_RES];
        s.reservoir_warning_units = self.nums[N_RES].value.clamp(settings::MIN_RESERVOIR_WARNING_UNITS, settings::MAX_RESERVOIR_WARNING_UNITS);
        s.top_most = t[T_TOP];
        s.rgb_mode_enabled = t[T_RGB];
        s.magnifier_enabled = t[T_MAG];
        s.alarm_falling_fast_enabled = t[T_FALL];
        s.alarm_predicted_low_enabled = t[T_PRED];
        s.alarm_extreme_low_sound = text_of(self.edits[self.sound_edit[0]].hwnd).trim().to_string();
        s.alarm_low_sound = text_of(self.edits[self.sound_edit[1]].hwnd).trim().to_string();
        s.alarm_high_sound = text_of(self.edits[self.sound_edit[2]].hwnd).trim().to_string();
        s.alarm_extreme_high_sound = text_of(self.edits[self.sound_edit[3]].hwnd).trim().to_string();

        if t[T_START] != autostart::is_enabled() && !autostart::set(t[T_START]) {
            message_box(Some(self.hwnd), "Windows would not let this app change its start-up setting.", "Start with Windows", MB_OK | MB_ICONWARNING);
        }

        if !s.save() {
            let msg = format!("Your settings are active for this session but could NOT be saved to disk:\n\n{}", s.last_save_error);
            message_box(Some(self.hwnd), &msg, "Settings not saved", MB_OK | MB_ICONWARNING);
        }
        self.accepted = true;
        self.done = true;
    }

    fn browse(&mut self, row: usize) {
        unsafe {
            let mut file = [0u16; 520];
            let filter = wide("Audio Files\0*.wav;*.mp3\0");
            let title = wide("Select Alarm Sound");
            let mut ofn = OPENFILENAMEW {
                lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: self.hwnd,
                lpstrFilter: PCWSTR(filter.as_ptr()),
                lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
                nMaxFile: file.len() as u32,
                lpstrTitle: PCWSTR(title.as_ptr()),
                Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
                ..Default::default()
            };
            if GetOpenFileNameW(&mut ofn).as_bool() {
                let len = file.iter().position(|&c| c == 0).unwrap_or(0);
                set_text(self.edits[self.sound_edit[row]].hwnd, &String::from_utf16_lossy(&file[..len]));
            }
        }
    }

    fn test_sound(&mut self, row: usize) {
        let was_playing = self.playing == Some(row);
        self.tester.stop();
        self.playing = None;
        self.invalidate();
        if was_playing {
            return;
        }
        let path = text_of(self.edits[self.sound_edit[row]].hwnd).trim().to_string();
        if path.is_empty() || !std::path::Path::new(&path).is_file() {
            message_box(Some(self.hwnd), "Please select a valid audio file first.", "File Not Found", MB_OK | MB_ICONWARNING);
            return;
        }
        if self.tester.play(&path) {
            self.playing = Some(row);
            self.invalidate();
        } else {
            message_box(Some(self.hwnd), "Failed to play the audio file. Check that it is a valid WAV or MP3 file.", "Playback Error", MB_OK | MB_ICONERROR);
        }
    }

    fn toggle_banner_test(&mut self) {
        self.banner_testing = !self.banner_testing;
        (self.test_banner)(self.banner_testing);
        self.invalidate();
    }

    fn run(&mut self, act: Act) {
        match act {
            Act::Save => self.save(),
            Act::Cancel => self.done = true,
            Act::Browse(r) => self.browse(r),
            Act::Play(r) => self.test_sound(r),
            Act::TestBanner => self.toggle_banner_test(),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Mouse
    // ---------------------------------------------------------------------------------------------

    fn visible(&self, it: &Item) -> bool {
        it.page.is_none_or(|p| p == self.page)
    }

    /// Returns (item index, sub part). Sub: stepper 1 = minus / 2 = plus; segmented = segment + 1.
    fn hit(&self, x: f32, y: f32) -> Option<(usize, u8)> {
        for (i, it) in self.items.iter().enumerate().rev() {
            if !self.visible(it) {
                continue;
            }
            let (ix, iy, iw, ih) = it.r;
            match &it.kind {
                Kind::Toggle(_) if inside((ix - 6.0, iy - 6.0, iw + 12.0, ih + 12.0), x, y) => return Some((i, 0)),
                Kind::Button(..) | Kind::Nav(..) | Kind::Slider if inside(it.r, x, y) => return Some((i, 0)),
                Kind::Seg(_, opts) if inside(it.r, x, y) => {
                    let n = ((x - ix) / (iw / opts.len() as f32)) as usize;
                    return Some((i, (n.min(opts.len() - 1) + 1) as u8));
                }
                Kind::Stepper(_) => {
                    if inside((ix + 78.0, iy, 26.0, ih), x, y) {
                        return Some((i, 1));
                    }
                    if inside((ix + 106.0, iy, 26.0, ih), x, y) {
                        return Some((i, 2));
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn slider_from_x(&mut self, i: usize, x: f32) {
        let (ix, _, _, _) = self.items[i].r;
        let t = ((x - (ix + 10.0)) / 180.0).clamp(0.0, 1.0) as f64;
        self.scale = ((0.8 + t * 2.2) * 10.0).round() / 10.0;
        self.invalidate();
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        if self.dragging {
            if let Some((i, _)) = self.pressed {
                self.slider_from_x(i, x);
            }
            return;
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.invalidate();
        }
        if !self.tracking {
            self.tracking = true;
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
    }

    fn mouse_down(&mut self, x: f32, y: f32) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        self.pressed = self.hit(x, y);
        if let Some((i, _)) = self.pressed {
            if matches!(self.items[i].kind, Kind::Slider) {
                self.dragging = true;
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.slider_from_x(i, x);
            }
        }
        self.invalidate();
    }

    fn mouse_up(&mut self, x: f32, y: f32) {
        let was_dragging = self.dragging;
        self.dragging = false;
        if was_dragging {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        let pressed = self.pressed.take();
        if let (Some(p), false) = (pressed, was_dragging) {
            if self.hit(x, y) == Some(p) {
                self.activate(p.0, p.1);
            }
        }
        self.hover = self.hit(x, y);
        self.invalidate();
    }

    fn activate(&mut self, i: usize, sub: u8) {
        match self.items[i].kind {
            Kind::Toggle(t) => self.toggles[t] = !self.toggles[t],
            Kind::Seg(s, _) => {
                self.segs[s] = (sub as usize).saturating_sub(1);
                if s == 1 {
                    self.on_unit_changed();
                }
            }
            Kind::Button(_, _, act) => self.run(act),
            Kind::Nav(p, _, _) => self.set_page(p),
            Kind::Stepper(n) => self.step(n, if sub == 1 { -1.0 } else { 1.0 }),
            _ => {}
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Painting
    // ---------------------------------------------------------------------------------------------

    fn ensure_fmts(&mut self) -> windows::core::Result<()> {
        if self.fmts.is_some() {
            return Ok(());
        }
        let dw = &self.dwrite;
        // Segoe Fluent Icons on Windows 11, Segoe MDL2 Assets before that.
        let icon_family = unsafe {
            let mut coll: Option<IDWriteFontCollection> = None;
            let mut idx = 0u32;
            let mut exists = windows::core::BOOL(0);
            let _ = dw.GetSystemFontCollection(&mut coll, false);
            if let Some(c) = coll {
                let _ = c.FindFamilyName(w!("Segoe Fluent Icons"), &mut idx, &mut exists);
            }
            if exists.as_bool() { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") }
        };
        let f = |size, weight, center, vc| make_format(dw, w!("Segoe UI"), size, weight, center, vc);
        self.fmts = Some(Fmts {
            body: f(14.0, DWRITE_FONT_WEIGHT_NORMAL, false, false)?,
            body_v: f(14.0, DWRITE_FONT_WEIGHT_NORMAL, false, true)?,
            caption: f(12.0, DWRITE_FONT_WEIGHT_NORMAL, false, false)?,
            title: f(26.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, false)?,
            heading: f(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, false)?,
            sidebar_title: f(20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false, false)?,
            center: f(13.0, DWRITE_FONT_WEIGHT_NORMAL, true, true)?,
            center_bold: f(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, true, true)?,
            icon: make_format(dw, icon_family, 16.0, DWRITE_FONT_WEIGHT_NORMAL, true, true)?,
            glyph: f(18.0, DWRITE_FONT_WEIGHT_NORMAL, true, true)?,
        });
        Ok(())
    }

    fn paint(&mut self, hdc: HDC) {
        let mut cr = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut cr);
        }
        let (w_, h_) = (cr.right.max(1), cr.bottom.max(1));
        if self.surf.ensure(w_, h_).is_err() || self.ensure_fmts().is_err() || self.surf.bind(w_, h_).is_err() {
            self.surf.reset_target();
            return;
        }
        let rt = self.surf.rt.clone().unwrap();
        let br = self.surf.brush.clone().unwrap();
        let k = self.dpi as f32 / 96.0;
        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: 0.0, M32: 0.0 });
            if self.mica {
                rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            } else {
                rt.Clear(Some(&col((32, 32, 34), 255)));
            }
        }
        self.draw(&rt, &br);
        unsafe {
            if rt.EndDraw(None, None).is_err() {
                self.surf.reset_target();
                return;
            }
        }
        self.surf.present(hdc, w_, h_);
    }

    fn fill_rr(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, r: R4, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            br.SetColor(&c);
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d2r(r), radiusX: radius, radiusY: radius }, br);
        }
    }

    fn stroke_rr(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, r: R4, radius: f32, c: D2D1_COLOR_F) {
        let r = (r.0 + 0.5, r.1 + 0.5, r.2 - 1.0, r.3 - 1.0);
        unsafe {
            br.SetColor(&c);
            rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d2r(r), radiusX: radius, radiusY: radius }, br, 1.0, None);
        }
    }

    fn txt(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, s: &str, f: &IDWriteTextFormat, r: R4, c: D2D1_COLOR_F) {
        let ws: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            br.SetColor(&c);
            rt.DrawText(&ws, f, &d2r(r), br, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn circle(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, cx: f32, cy: f32, r: f32, c: D2D1_COLOR_F) {
        unsafe {
            br.SetColor(&c);
            rt.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r }, br);
        }
    }

    fn draw(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush) {
        let f = self.fmts.as_ref().unwrap();
        let primary = col(WHITE, 235);
        let secondary = col(WHITE, 145);
        let unit = self.unit();

        // footer band
        self.fill_rr(rt, br, (0.0, FOOTER_Y, CLIENT_W, CLIENT_H - FOOTER_Y), 0.0, col((0, 0, 0), 38));

        for (i, it) in self.items.iter().enumerate() {
            if !self.visible(it) {
                continue;
            }
            let r = it.r;
            let hovered = self.hover.is_some_and(|h| h.0 == i);
            let pressed = self.pressed.is_some_and(|p| p.0 == i) && hovered;
            match &it.kind {
                Kind::SidebarTitle => self.txt(rt, br, "Settings", &f.sidebar_title, r, primary),
                Kind::Nav(p, icon, name) => {
                    let selected = *p == self.page;
                    if selected {
                        self.fill_rr(rt, br, r, 6.0, col(WHITE, 17));
                        self.fill_rr(rt, br, (r.0, r.1 + 12.0, 3.0, 16.0), 1.5, col(ACCENT, 255));
                    } else if hovered {
                        self.fill_rr(rt, br, r, 6.0, col(WHITE, 9));
                    }
                    self.txt(rt, br, icon, &f.icon, (r.0 + 10.0, r.1, 24.0, r.3), if selected { col(ACCENT, 255) } else { primary });
                    self.txt(rt, br, name, &f.body_v, (r.0 + 44.0, r.1, r.2 - 44.0, r.3), primary);
                }
                Kind::Title(t) => self.txt(rt, br, t, &f.title, r, primary),
                Kind::Heading(t) => self.txt(rt, br, t, &f.heading, r, secondary),
                Kind::Card => {
                    self.fill_rr(rt, br, r, 8.0, col(WHITE, 11));
                    self.stroke_rr(rt, br, r, 8.0, col(WHITE, 20));
                }
                Kind::Divider => self.fill_rr(rt, br, r, 0.0, col(WHITE, 16)),
                Kind::Label(title, sub) => {
                    self.txt(rt, br, title, &f.body, r, primary);
                    if !sub.is_empty() {
                        let sub = sub.replace("{unit}", unit);
                        self.txt(rt, br, &sub, &f.caption, (r.0, r.1 + 21.0, r.2, 18.0), secondary);
                    }
                }
                Kind::Dot(c) => self.circle(rt, br, r.0 + 5.0, r.1 + 5.0, 5.0, col(*c, 255)),
                Kind::Toggle(t) => {
                    let on = self.toggles[*t];
                    let (x, y, w_, h) = r;
                    if on {
                        self.fill_rr(rt, br, r, 10.0, col(ACCENT, if hovered { 230 } else { 255 }));
                        self.circle(rt, br, x + w_ - 10.0, y + h / 2.0, if hovered { 7.0 } else { 6.0 }, col((0, 0, 0), 215));
                    } else {
                        self.fill_rr(rt, br, r, 10.0, col(WHITE, if hovered { 14 } else { 4 }));
                        self.stroke_rr(rt, br, r, 10.0, col(WHITE, 140));
                        self.circle(rt, br, x + 10.0, y + h / 2.0, if hovered { 7.0 } else { 6.0 }, col(WHITE, 200));
                    }
                }
                Kind::Seg(s, opts) => {
                    self.fill_rr(rt, br, r, 5.0, col(WHITE, 12));
                    self.stroke_rr(rt, br, r, 5.0, col(WHITE, 22));
                    let sw = r.2 / opts.len() as f32;
                    for (n, o) in opts.iter().enumerate() {
                        let sr = (r.0 + n as f32 * sw + 3.0, r.1 + 3.0, sw - 6.0, r.3 - 6.0);
                        let sel = self.segs[*s] == n;
                        let hov = hovered && self.hover.is_some_and(|h| h.1 as usize == n + 1);
                        if sel {
                            self.fill_rr(rt, br, sr, 4.0, col(ACCENT, 255));
                        } else if hov {
                            self.fill_rr(rt, br, sr, 4.0, col(WHITE, 16));
                        }
                        self.txt(rt, br, o, &f.center, sr, if sel { col((0, 0, 0), 235) } else { primary });
                    }
                }
                Kind::Button(label, accent, act) => {
                    let text = match act {
                        Act::Play(row) if self.playing == Some(*row) => "Stop",
                        Act::TestBanner if self.banner_testing => "Stop test",
                        _ => label,
                    };
                    if *accent {
                        let a = if pressed { 200 } else if hovered { 235 } else { 255 };
                        self.fill_rr(rt, br, r, 5.0, col(ACCENT, a));
                        self.txt(rt, br, text, &f.center_bold, r, col((0, 0, 0), 235));
                    } else {
                        let a = if pressed { 8 } else if hovered { 26 } else { 15 };
                        self.fill_rr(rt, br, r, 5.0, col(WHITE, a));
                        self.stroke_rr(rt, br, r, 5.0, col(WHITE, 22));
                        self.txt(rt, br, text, &f.center, r, primary);
                    }
                }
                Kind::Field => self.draw_field(rt, br, r, self.edits.iter().any(|e| e.item == i && Some(e.hwnd) == self.focus_edit)),
                Kind::Stepper(_) => {
                    let focused = self.edits.iter().any(|e| e.item == i && Some(e.hwnd) == self.focus_edit);
                    self.draw_field(rt, br, (r.0, r.1, 76.0, r.3), focused);
                    for (sub, bx, glyph) in [(1u8, r.0 + 78.0, "\u{2212}"), (2u8, r.0 + 106.0, "+")] {
                        let bh = self.hover.is_some_and(|h| h.0 == i && h.1 == sub);
                        let bp = bh && self.pressed.is_some_and(|p| p.0 == i && p.1 == sub);
                        let a = if bp { 8 } else if bh { 28 } else { 15 };
                        let rect = (bx, r.1, 26.0, r.3);
                        self.fill_rr(rt, br, rect, 5.0, col(WHITE, a));
                        self.stroke_rr(rt, br, rect, 5.0, col(WHITE, 22));
                        self.txt(rt, br, glyph, &f.glyph, rect, primary);
                    }
                }
                Kind::Slider => {
                    let (x, y, _, h) = r;
                    let cy = y + h / 2.0;
                    let t = ((self.scale - 0.8) / 2.2).clamp(0.0, 1.0) as f32;
                    let (tx0, tw) = (x + 10.0, 180.0);
                    self.fill_rr(rt, br, (tx0, cy - 2.0, tw, 4.0), 2.0, col(WHITE, 60));
                    self.fill_rr(rt, br, (tx0, cy - 2.0, tw * t, 4.0), 2.0, col(ACCENT, 255));
                    let big = hovered || self.dragging;
                    self.circle(rt, br, tx0 + tw * t, cy, if big { 10.0 } else { 9.0 }, col(WHITE, 255));
                    self.circle(rt, br, tx0 + tw * t, cy, if big { 6.0 } else { 5.0 }, col(ACCENT, 255));
                    self.txt(rt, br, &format!("{:.1}\u{00D7}", self.scale), &f.body_v, (x + 206.0, y, 44.0, h), primary);
                }
            }
        }
    }

    fn draw_field(&self, rt: &ID2D1DCRenderTarget, br: &ID2D1SolidColorBrush, r: R4, focused: bool) {
        self.fill_rr(rt, br, r, 5.0, col(FIELD_BG, 255));
        self.stroke_rr(rt, br, r, 5.0, col(WHITE, 24));
        if focused {
            self.fill_rr(rt, br, (r.0 + 3.0, r.1 + r.3 - 2.0, r.2 - 6.0, 2.0), 1.0, col(ACCENT, 255));
        }
    }
}

extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Dlg;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let d = &mut *ptr;
        let k = d.dpi as f32 / 96.0;
        let (mx, my) = (((lp.0 & 0xffff) as i16) as f32 / k, (((lp.0 >> 16) & 0xffff) as i16) as f32 / k);
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                d.paint(hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                d.mouse_move(mx, my);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                d.tracking = false;
                if d.hover.take().is_some() {
                    d.invalidate();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                d.mouse_down(mx, my);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                d.mouse_up(mx, my);
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xffff) as i32;
                let code = ((wp.0 >> 16) & 0xffff) as u32;
                let idx = id - ID_EDIT;
                if idx >= 0 && (idx as usize) < d.edits.len() {
                    if code == EN_SETFOCUS {
                        d.focus_edit = Some(d.edits[idx as usize].hwnd);
                        d.invalidate();
                    } else if code == EN_KILLFOCUS {
                        d.focus_edit = None;
                        if let Some(n) = d.nums.iter().position(|n| n.edit == idx as usize) {
                            d.commit(n);
                        }
                        d.invalidate();
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut _);
                SetTextColor(hdc, colorref(WHITE));
                SetBkColor(hdc, colorref(FIELD_BG));
                LRESULT(d.edit_brush.0 as isize)
            }
            WM_CLOSE => {
                d.done = true;
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
