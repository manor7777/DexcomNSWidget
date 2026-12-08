//! Cairo / Pango painting of the widget (port of render.rs). Pure drawing: reads the shared `Monitor` and the
//! UI `View`, so it can also render offscreen for screenshots.

use super::{BANNER_HEIGHT, COLLAPSED_HEIGHT, EXPANDED_HEIGHT};
use crate::monitor::{GRAPH_HEIGHT, GRAPH_TOP, Monitor, Rgb};
use gtk::cairo::{self, Context, LinearGradient, RadialGradient};
use gtk::pango::{self, Alignment, EllipsizeMode, FontDescription, Weight};

/// Fonts tried in order. "Segoe UI" keeps the Windows look where it is installed; Ubuntu's own fonts
/// follow, and Pango falls back per glyph for the arrows and the warning sign.
const FAMILIES: &str = "Segoe UI, Ubuntu Sans, Ubuntu, Cantarell, Noto Sans, DejaVu Sans, sans";

/// UI-side state the painter needs.
#[derive(Clone, Debug)]
pub struct View {
    pub w: f32,
    pub h: f32,
    pub ui_scale: f32,
    pub fade_alpha: f32,
    pub rgb_hue: f32,
    pub banner_frac: f32,
    pub mouse_pos: (f32, f32),
    pub is_mouse_over: bool,
    pub is_expanded: bool,
    pub is_hover_expanded: bool,
    pub composited: bool,
}

impl View {
    pub fn banner_offset(&self) -> f32 {
        (BANNER_HEIGHT * self.ui_scale * self.banner_frac).round()
    }
    pub fn expand_button_rect(&self) -> (f32, f32, f32, f32) {
        let s = self.ui_scale;
        let size = (20.0 * s).round();
        let pad = (4.0 * s).round();
        (self.w - size - pad, pad + self.banner_offset(), size, size)
    }
    pub fn over_expand_button(&self) -> bool {
        let (x, y, w, h) = self.expand_button_rect();
        let (mx, my) = self.mouse_pos;
        mx >= x && mx < x + w && my >= y && my < y + h
    }
}

fn a8(v: f32) -> f64 {
    (v.round().clamp(0.0, 255.0) / 255.0) as f64
}

fn set_color(cr: &Context, c: Rgb, alpha: f64) {
    cr.set_source_rgba(c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0, alpha);
}

/// `HslToColor` from the original.
fn hsl(h: f32, s: f32, l: f32) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let f = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb(f(r), f(g), f(b))
}

#[derive(Clone, Copy)]
enum Style {
    Glucose,
    Stats,
    Small,
}

struct Fonts {
    glucose: FontDescription,
    stats: FontDescription,
    small: FontDescription,
    banner: FontDescription,
}

fn font(pt: f32, bold: bool, italic: bool) -> FontDescription {
    let mut f = FontDescription::new();
    f.set_family(FAMILIES);
    f.set_weight(if bold { Weight::Bold } else { Weight::Normal });
    f.set_style(if italic { pango::Style::Italic } else { pango::Style::Normal });
    // Absolute size in CSS px, like DirectWrite: points * 96 / 72.
    f.set_absolute_size((pt * 96.0 / 72.0) as f64 * pango::SCALE as f64);
    f
}

impl Fonts {
    fn new(scale: f32) -> Self {
        Self {
            glucose: font(32.0 * scale, true, false),
            stats: font(8.5 * scale, true, false),
            small: font(7.5 * scale, false, true),
            banner: font(8.5 * scale, true, false),
        }
    }
    fn get(&self, s: Style) -> &FontDescription {
        match s {
            Style::Glucose => &self.glucose,
            Style::Stats => &self.stats,
            Style::Small => &self.small,
        }
    }
}

fn layout(cr: &Context, text: &str, fd: &FontDescription) -> pango::Layout {
    let l = pangocairo::functions::create_layout(cr);
    l.set_font_description(Some(fd));
    l.set_text(text);
    l
}

fn show(cr: &Context, l: &pango::Layout, x: f64, y: f64) {
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, l);
}

/// Text with a soft drop shadow, top-left at (x, y).
fn text(cr: &Context, f: &Fonts, style: Style, s: &str, c: Rgb, alpha: u8, x: f32, y: f32) {
    if s.is_empty() || alpha == 0 {
        return;
    }
    let l = layout(cr, s, f.get(style));
    set_color(cr, Rgb(0, 0, 0), alpha as f64 / 255.0 * 0.78);
    show(cr, &l, x as f64 + 1.0, y as f64 + 1.0);
    set_color(cr, c, alpha as f64 / 255.0);
    show(cr, &l, x as f64, y as f64);
}

fn measure(cr: &Context, f: &Fonts, style: Style, s: &str) -> f32 {
    layout(cr, s, f.get(style)).pixel_size().0 as f32
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

const CORNER: f64 = 10.0;

pub fn paint(cr: &Context, m: &Monitor, v: &View) -> Result<(), cairo::Error> {
    let fonts = Fonts::new(v.ui_scale);
    let (w, h) = (v.w as f64, v.h as f64);
    let fade = v.fade_alpha;

    // Window background. Without a compositing manager there is no alpha channel, so stay opaque.
    cr.set_operator(cairo::Operator::Source);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
    cr.paint()?;
    cr.set_operator(cairo::Operator::Over);
    rounded_rect(cr, 0.0, 0.0, w, h, CORNER);
    if v.composited {
        cr.set_source_rgba(28.0 / 255.0, 28.0 / 255.0, 30.0 / 255.0, 0.94 * fade as f64);
    } else {
        cr.set_source_rgb(28.0 / 255.0, 28.0 / 255.0, 30.0 / 255.0);
    }
    cr.fill_preserve()?;

    if m.settings.rgb_mode_enabled {
        cr.save()?;
        cr.clip();
        draw_rgb_glow(cr, v, w, h, fade)?;
        cr.restore()?;
    } else {
        cr.new_path();
    }

    draw_scene(cr, m, v, &fonts, 1.0, 0.0, 0.0)?;

    if m.settings.magnifier_enabled
        && v.is_mouse_over
        && v.mouse_pos.0 >= 0.0
        && (v.mouse_pos.0 as f64) < w
        && v.mouse_pos.1 >= 0.0
        && (v.mouse_pos.1 as f64) < h
    {
        draw_lens(cr, m, v, &fonts)?;
    }

    // Hairline border.
    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, CORNER);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.10 * fade as f64);
    cr.set_line_width(1.0);
    cr.stroke()?;
    Ok(())
}

fn draw_rgb_glow(cr: &Context, v: &View, w: f64, h: f64, fade: f32) -> Result<(), cairo::Error> {
    let hue = v.rgb_hue;
    let alpha = a8(45.0 * fade);
    let c = |hh: f32, l: f32| hsl(hh % 360.0, 0.7, l);
    let (c1, c2, c3) = (c(hue, 0.38), c(hue + 120.0, 0.42), c(hue + 240.0, 0.38));
    // 45-degree gradient across the rectangle, ending at the projection of the far corner.
    let e = (w + h) / 2.0;
    let lin = LinearGradient::new(0.0, 0.0, e, e);
    for (pos, col) in [(0.0, c1), (0.5, c2), (1.0, c3)] {
        lin.add_color_stop_rgba(pos, col.0 as f64 / 255.0, col.1 as f64 / 255.0, col.2 as f64 / 255.0, alpha);
    }
    cr.set_source(&lin)?;
    cr.paint()?;

    // Vignette: transparent centre fading to dark edges (elliptical).
    cr.save()?;
    cr.translate(w / 2.0, h / 2.0);
    cr.scale(w / 2.0, h / 2.0);
    let rad = RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
    rad.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
    rad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, a8(80.0 * fade));
    cr.set_source(&rad)?;
    cr.paint()?;
    cr.restore()
}

fn draw_lens(cr: &Context, m: &Monitor, v: &View, fonts: &Fonts) -> Result<(), cairo::Error> {
    let zoom = 1.5f64;
    let radius = 42.0 * v.ui_scale as f64;
    let (mx, my) = (v.mouse_pos.0 as f64, v.mouse_pos.1 as f64);
    let fade = v.fade_alpha as f64;

    cr.save()?;
    cr.arc(mx, my, radius, 0.0, std::f64::consts::TAU);
    cr.clip();
    cr.set_source_rgba(18.0 / 255.0, 18.0 / 255.0, 24.0 / 255.0, fade);
    cr.paint()?;
    draw_scene(cr, m, v, fonts, zoom as f32, mx as f32, my as f32)?;
    cr.restore()?;

    cr.arc(mx, my, radius, 0.0, std::f64::consts::TAU);
    cr.set_source_rgba(200.0 / 255.0, 230.0 / 255.0, 1.0, 220.0 / 255.0 * fade);
    cr.set_line_width(1.5);
    cr.stroke()
}

/// `zoom`/`(mx, my)`: magnifier transform about the mouse (zoom 1.0 = none).
fn draw_scene(cr: &Context, m: &Monitor, v: &View, f: &Fonts, zoom: f32, mx: f32, my: f32) -> Result<(), cairo::Error> {
    let s = v.ui_scale;
    let min_h = COLLAPSED_HEIGHT * s;
    let max_h = EXPANDED_HEIGHT * s;
    let range = max_h - min_h;
    let banner_off = v.banner_offset();
    let progress = if range > 0.0 { ((v.h - banner_off - min_h) / range).clamp(0.0, 1.0) } else { 0.0 };

    let fade = v.fade_alpha;
    let a_u8 = |x: f32| x.round().clamp(0.0, 255.0) as u8;
    let master = a_u8(255.0 * fade);
    let progress_alpha = a_u8(master as f32 * progress);

    cr.save()?;
    // Final transform = (translate by `off_y`) -> (zoom about (mx, my)), relative to the entry transform.
    let base = cr.matrix();
    let apply = |cr: &Context, off_y: f32| {
        cr.set_matrix(base);
        cr.translate((1.0 - zoom as f64) * mx as f64, (1.0 - zoom as f64) * my as f64);
        cr.scale(zoom as f64, zoom as f64);
        cr.translate(0.0, off_y as f64);
    };
    apply(cr, 0.0);
    if banner_off > 0.0 {
        draw_banner(cr, m, v, f, banner_off)?;
        apply(cr, banner_off);
    }

    // Expand / collapse chevron
    let chevron_up = v.is_expanded || v.is_hover_expanded;
    let over = v.over_expand_button();
    let btn_alpha = a8(if over { 255.0 } else { 140.0 } * fade);
    let btn_color = if over { Rgb(255, 255, 255) } else { Rgb(180, 180, 180) };
    let (bx, by, bw, bh) = v.expand_button_rect();
    {
        let l = layout(cr, if chevron_up { "\u{25B2}" } else { "\u{25BC}" }, &f.small);
        let (tw, th) = l.pixel_size();
        set_color(cr, btn_color, btn_alpha);
        show(cr, &l, (bx + (bw - tw as f32) / 2.0) as f64, (by - banner_off + (bh - th as f32) / 2.0) as f64);
    }

    let ux = (10.0 * s).round();
    text(cr, f, Style::Glucose, &m.glucose_text, m.glucose_color, master, ux, (2.0 * s).round());
    text(cr, f, Style::Stats, &m.stats_text, Rgb(255, 255, 255), master, ux, (55.0 * s).round());

    if progress > 0.01 {
        text(cr, f, Style::Small, &m.hardware_text, Rgb(180, 220, 255), a_u8(220.0 * fade * progress), ux, (75.0 * s).round());

        if !m.pred_text.is_empty() || !m.tir_text.is_empty() {
            let y4 = (89.0 * s).round();
            let mut cx = ux;
            if !m.pred_text.is_empty() {
                text(cr, f, Style::Small, &m.pred_text, Rgb(255, 150, 200), progress_alpha, cx, y4);
                cx += measure(cr, f, Style::Small, &m.pred_text).ceil() + (12.0 * s).round();
            }
            text(cr, f, Style::Small, &m.tir_text, Rgb(255, 225, 80), progress_alpha, cx, y4);
        }

        text(cr, f, Style::Small, &m.insulin_text, Rgb(190, 160, 255), progress_alpha, ux, (103.0 * s).round());
    }

    let last_y = (75.0 + (122.0 - 75.0) * progress) * s;
    text(cr, f, Style::Small, &m.last_update_text, Rgb(200, 200, 200), a_u8(220.0 * fade), ux, last_y.round());

    // Per-source "last update" lines: fade in with the expanded details only.
    if progress > 0.01 {
        let a = a_u8(190.0 * fade * progress);
        text(cr, f, Style::Small, &m.dex_source_text, Rgb(200, 200, 200), a, ux, (135.0 * s).round());
        text(cr, f, Style::Small, &m.ns_source_text, Rgb(200, 200, 200), a, ux, (148.0 * s).round());
        draw_graph(cr, m, f, ux as f64, (GRAPH_TOP * s) as f64, (v.w - 2.0 * ux) as f64, (GRAPH_HEIGHT * s) as f64, fade * progress)?;
    }
    cr.restore()
}

/// Last few hours of readings as dots over the target-range band.
#[allow(clippy::too_many_arguments)]
fn draw_graph(cr: &Context, m: &Monitor, f: &Fonts, x: f64, y: f64, w: f64, h: f64, alpha: f32) -> Result<(), cairo::Error> {
    let a = alpha as f64;
    rounded_rect(cr, x, y, w, h, 4.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.05 * a);
    cr.fill()?;
    let Some(g) = m.graph() else {
        text(cr, f, Style::Small, "No graph data yet", Rgb(150, 150, 150), (160.0 * alpha).round() as u8, x as f32 + 6.0, (y + h / 2.0 - 6.0) as f32);
        return Ok(());
    };
    cr.rectangle(x, y + g.band.0 as f64 * h, w, (g.band.1 - g.band.0) as f64 * h);
    cr.set_source_rgba(0.0, 1.0, 0.0, 0.08 * a);
    cr.fill()?;
    let r = (h / 22.0).clamp(1.2, 3.0);
    let pad = r + 1.0;
    for p in &g.points {
        let px = x + pad + p.fx as f64 * (w - 2.0 * pad);
        let py = y + pad + p.fy as f64 * (h - 2.0 * pad);
        cr.arc(px, py, r, 0.0, std::f64::consts::TAU);
        set_color(cr, p.color, 0.9 * a);
        cr.fill()?;
    }
    Ok(())
}

/// Non-dismissable "Low Reservoir" banner across the top of the window.
fn draw_banner(cr: &Context, m: &Monitor, v: &View, f: &Fonts, height: f32) -> Result<(), cairo::Error> {
    let a = (v.banner_frac * v.fade_alpha).clamp(0.0, 1.0);
    let w = v.w as f64;
    let hgt = height as f64;
    let pad = (4.0 * v.ui_scale).round() as f64;

    cr.save()?;
    // Keep the banner inside the rounded window corners.
    rounded_rect(cr, 0.0, 0.0, w, v.h as f64, CORNER);
    cr.clip();
    set_color(cr, Rgb(200, 30, 30), a8(150.0 * a) );
    cr.rectangle(0.0, 0.0, w, hgt);
    cr.fill()?;
    set_color(cr, Rgb(255, 100, 100), a8(190.0 * a));
    cr.set_line_width(1.0);
    cr.move_to(0.0, hgt - 0.5);
    cr.line_to(w, hgt - 0.5);
    cr.stroke()?;
    cr.restore()?;

    let l = layout(cr, &m.banner_text(), &f.banner);
    l.set_width(((w - 2.0 * pad) * pango::SCALE as f64) as i32);
    l.set_alignment(Alignment::Center);
    l.set_ellipsize(EllipsizeMode::End);
    let (_, lh) = l.pixel_size();
    let y = (hgt - lh as f64) / 2.0;
    set_color(cr, Rgb(0, 0, 0), a8(200.0 * a));
    show(cr, &l, pad + 1.0, y + 1.0);
    set_color(cr, Rgb(255, 255, 255), a8(255.0 * a));
    show(cr, &l, pad, y);
    Ok(())
}
