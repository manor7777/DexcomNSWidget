//! Direct2D / DirectWrite painting (port of OnPaint / DrawSceneText).
//!
//! The frame is rendered with premultiplied alpha into a 32bpp DIB through a DC render target and then
//! BitBlt'd to the window. The window has its frame extended into the client area plus an acrylic accent,
//! so pixels with alpha 0 show the blurred desktop behind them.

use crate::app::{App, COLLAPSED_HEIGHT, EXPANDED_HEIGHT, Rgb};
use crate::audio::is_linux_or_wine;
use crate::monitor::{GRAPH_HEIGHT, GRAPH_TOP};
use crate::gfx::Surface;
use std::mem::ManuallyDrop;
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::{Interface, Result, w};

struct Formats {
    scale: f32,
    glucose: IDWriteTextFormat,
    stats: IDWriteTextFormat,
    small: IDWriteTextFormat,
    small_center: IDWriteTextFormat,
    banner: IDWriteTextFormat,
}

fn color(c: Rgb, alpha: u8) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.0 as f32 / 255.0, g: c.1 as f32 / 255.0, b: c.2 as f32 / 255.0, a: alpha as f32 / 255.0 }
}

fn a8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

/// GDI+ `HslToColor` from the original.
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

pub struct Renderer {
    surf: Surface,
    dwrite: IDWriteFactory,
    formats: Option<Formats>,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        unsafe {
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { surf: Surface::new()?, dwrite, formats: None })
        }
    }

    fn make_format(&self, size_pt: f32, bold: bool, italic: bool) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                if italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
                DWRITE_FONT_STRETCH_NORMAL,
                size_pt * 96.0 / 72.0,
                w!("en-us"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(f)
        }
    }

    fn ensure_formats(&mut self, scale: f32) -> Result<()> {
        if self.formats.as_ref().is_some_and(|f| (f.scale - scale).abs() < 0.001) {
            return Ok(());
        }
        let glucose = self.make_format(32.0 * scale, true, false)?;
        let stats = self.make_format(8.5 * scale, true, false)?;
        let small = self.make_format(7.5 * scale, false, true)?;

        let small_center = self.make_format(7.5 * scale, false, true)?;
        unsafe {
            small_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            small_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        }

        let banner = self.make_format(8.5 * scale, true, false)?;
        unsafe {
            banner.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            banner.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&banner)?;
            let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            banner.SetTrimming(&trimming, &sign)?;
        }
        self.formats = Some(Formats { scale, glucose, stats, small, small_center, banner });
        Ok(())
    }

    /// Renders the whole window into `hdc` (from BeginPaint).
    pub fn paint(&mut self, app: &App, hdc: HDC) {
        let (w, h) = (app.width_px.max(1), app.height_px.max(1));
        let r = (|| -> Result<()> {
            self.surf.ensure(w, h)?;
            self.ensure_formats(app.ui_scale())?;
            self.draw_frame(app, w, h)?;
            self.surf.present(hdc, w, h);
            Ok(())
        })();
        if let Err(e) = r {
            crate::log_line(&format!("[render] {e}"));
            self.surf.reset_target(); // device lost / D2DERR_RECREATE_TARGET: rebuild on the next paint
        }
    }

    fn draw_frame(&mut self, app: &App, w: i32, h: i32) -> Result<()> {
        let rt = self.surf.rt.clone().unwrap();
        let brush = self.surf.brush.clone().unwrap();
        let k = app.scale_dip();
        let (wd, hd) = (w as f32 / k, h as f32 / k);
        unsafe {
            self.surf.bind(w, h)?;
            rt.BeginDraw();
            rt.SetTransform(&affine(k, 1.0, 0.0, 0.0, 0.0));

            if is_linux_or_wine() {
                rt.Clear(Some(&color(Rgb(28, 28, 30), 255)));
            } else {
                rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            }

            let fade = app.fade_alpha;

            if !is_linux_or_wine() && app.settings.rgb_mode_enabled {
                self.draw_rgb_glow(app, &rt, wd, hd, fade)?;
            }

            self.draw_scene(app, &rt, &brush, k, 1.0, 0.0, 0.0);

            if app.settings.magnifier_enabled
                && app.is_mouse_over
                && app.mouse_pos.0 >= 0.0
                && app.mouse_pos.0 < wd
                && app.mouse_pos.1 >= 0.0
                && app.mouse_pos.1 < hd
            {
                self.draw_lens(app, &rt, &brush, k, fade)?;
            }

            match rt.EndDraw(None, None) {
                Ok(()) => Ok(()),
                Err(e) => Err(e),
            }
        }
    }

    unsafe fn draw_rgb_glow(&self, app: &App, rt: &ID2D1DCRenderTarget, wd: f32, hd: f32, fade: f32) -> Result<()> {
        unsafe {
            let hue = app.rgb_hue;
            let alpha = a8(45.0 * fade);
            let c1 = hsl(hue, 0.7, 0.38);
            let c2 = hsl((hue + 120.0) % 360.0, 0.7, 0.42);
            let c3 = hsl((hue + 240.0) % 360.0, 0.7, 0.38);
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(c1, alpha) },
                D2D1_GRADIENT_STOP { position: 0.5, color: color(c2, alpha) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(c3, alpha) },
            ];
            let coll = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            // GDI+ 45-degree gradient across the rectangle: ends at the projection of the far corner.
            let e = (wd + hd) / 2.0;
            let lin = rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 0.0 },
                    endPoint: Vector2 { X: e, Y: e },
                },
                None,
                &coll,
            )?;
            rt.FillRectangle(&rect(0.0, 0.0, wd, hd), &lin);

            // Vignette: transparent centre fading to dark edges.
            let vs = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(Rgb(0, 0, 0), 0) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(Rgb(0, 0, 0), a8(80.0 * fade)) },
            ];
            let vcoll = rt.CreateGradientStopCollection(&vs, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let rad = rt.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: Vector2 { X: wd / 2.0, Y: hd / 2.0 },
                    gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                    radiusX: wd / 2.0,
                    radiusY: hd / 2.0,
                },
                None,
                &vcoll,
            )?;
            rt.FillRectangle(&rect(0.0, 0.0, wd, hd), &rad);
        }
        Ok(())
    }

    unsafe fn draw_lens(&self, app: &App, rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, k: f32, fade: f32) -> Result<()> {
        unsafe {
            let zoom = 1.5f32;
            let radius = 42.0 * app.ui_scale();
            let (mx, my) = app.mouse_pos;
            let ellipse = D2D1_ELLIPSE { point: Vector2 { X: mx, Y: my }, radiusX: radius, radiusY: radius };

            rt.SetTransform(&affine(k, 1.0, 0.0, 0.0, 0.0));
            let geom = self.surf.d2d.CreateEllipseGeometry(&ellipse)?;
            let layer = rt.CreateLayer(None)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: rect(-f32::MAX, -f32::MAX, f32::MAX, f32::MAX),
                geometricMask: ManuallyDrop::new(Some(geom.cast::<ID2D1Geometry>()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            rt.PushLayer(&params, &layer);

            brush.SetColor(&color(Rgb(18, 18, 24), a8(255.0 * fade)));
            rt.FillEllipse(&ellipse, brush);

            self.draw_scene(app, rt, brush, k, zoom, mx, my);
            rt.PopLayer();
            drop(ManuallyDrop::into_inner(params.geometricMask));

            rt.SetTransform(&affine(k, 1.0, 0.0, 0.0, 0.0));
            brush.SetColor(&color(Rgb(200, 230, 255), a8(220.0 * fade)));
            rt.DrawEllipse(&ellipse, brush, 1.5, None);
        }
        Ok(())
    }

    fn text(
        &self,
        rt: &ID2D1DCRenderTarget,
        brush: &ID2D1SolidColorBrush,
        s: &str,
        fmt: &IDWriteTextFormat,
        c: Rgb,
        alpha: u8,
        x: f32,
        y: f32,
    ) {
        if s.is_empty() || alpha == 0 {
            return;
        }
        let ws: Vec<u16> = s.encode_utf16().collect();
        let draw = |bx: f32, by: f32| unsafe {
            rt.DrawText(&ws, fmt, &rect(bx, by, bx + 4000.0, by + 1000.0), brush, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP, DWRITE_MEASURING_MODE_NATURAL);
        };
        unsafe {
            brush.SetColor(&color(Rgb(0, 0, 0), a8(alpha as f32 * 0.78)));
        }
        draw(x + 1.0, y + 1.0);
        unsafe {
            brush.SetColor(&color(c, alpha));
        }
        draw(x, y);
    }

    fn measure(&self, s: &str, fmt: &IDWriteTextFormat) -> f32 {
        let ws: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            if let Ok(layout) = self.dwrite.CreateTextLayout(&ws, fmt, 10000.0, 1000.0) {
                let mut m = DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut m).is_ok() {
                    return m.width;
                }
            }
        }
        0.0
    }

    /// `zoom`/`(mx, my)`: magnifier transform about the mouse (zoom 1.0 = none).
    fn draw_scene(&self, app: &App, rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, k: f32, zoom: f32, mx: f32, my: f32) {
        let f = self.formats.as_ref().unwrap();
        let s = app.ui_scale();
        let min_h = COLLAPSED_HEIGHT * s;
        let max_h = EXPANDED_HEIGHT * s;
        let range = max_h - min_h;
        let banner_off = app.banner_offset();
        let progress = if range > 0.0 { ((app.client_h_dip() - banner_off - min_h) / range).clamp(0.0, 1.0) } else { 0.0 };

        let fade = app.fade_alpha;
        let master = a8(255.0 * fade);
        let progress_alpha = a8(master as f32 * progress);

        unsafe {
            rt.SetTransform(&affine(k, zoom, mx, my, 0.0));
        }
        if banner_off > 0.0 {
            self.draw_banner(app, rt, brush, banner_off);
            unsafe {
                rt.SetTransform(&affine(k, zoom, mx, my, banner_off));
            }
        }

        // Expand / collapse chevron
        let chevron_up = app.is_expanded || app.is_hover_expanded;
        let over = app.over_expand_button();
        let btn_alpha = a8(if over { 255.0 } else { 140.0 } * fade);
        let btn_color = if over { Rgb(255, 255, 255) } else { Rgb(180, 180, 180) };
        let (bx, by, bw, bh) = app.expand_button_rect();
        unsafe {
            brush.SetColor(&color(btn_color, btn_alpha));
            let ws: Vec<u16> = (if chevron_up { "▲" } else { "▼" }).encode_utf16().collect();
            rt.DrawText(
                &ws,
                &f.small_center,
                &rect(bx, by - banner_off, bx + bw, by - banner_off + bh),
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        let ux = (10.0 * s).round();
        self.text(rt, brush, &app.glucose_text, &f.glucose, app.glucose_color, master, ux, (2.0 * s).round());
        self.text(rt, brush, &app.stats_text, &f.stats, Rgb(255, 255, 255), master, ux, (55.0 * s).round());

        if progress > 0.01 {
            self.text(rt, brush, &app.hardware_text, &f.small, Rgb(180, 220, 255), a8(220.0 * fade * progress), ux, (75.0 * s).round());

            if !app.pred_text.is_empty() || !app.tir_text.is_empty() {
                let y4 = (89.0 * s).round();
                let mut cx = ux;
                if !app.pred_text.is_empty() {
                    self.text(rt, brush, &app.pred_text, &f.small, Rgb(255, 150, 200), progress_alpha, cx, y4);
                    cx += self.measure(&app.pred_text, &f.small).ceil() + (12.0 * s).round();
                }
                self.text(rt, brush, &app.tir_text, &f.small, Rgb(255, 225, 80), progress_alpha, cx, y4);
            }

            self.text(rt, brush, &app.insulin_text, &f.small, Rgb(190, 160, 255), progress_alpha, ux, (103.0 * s).round());
        }

        let last_y = (75.0 + (122.0 - 75.0) * progress) * s;
        self.text(rt, brush, &app.last_update_text, &f.small, Rgb(200, 200, 200), a8(220.0 * fade), ux, last_y.round());

        // Per-source "last update" lines: fade in with the expanded details only.
        if progress > 0.01 {
            let a = a8(190.0 * fade * progress);
            self.text(rt, brush, &app.dex_source_text, &f.small, Rgb(200, 200, 200), a, ux, (135.0 * s).round());
            self.text(rt, brush, &app.ns_source_text, &f.small, Rgb(200, 200, 200), a, ux, (148.0 * s).round());
            self.draw_graph(app, rt, brush, ux, GRAPH_TOP * s, app.client_w_dip() - 2.0 * ux, GRAPH_HEIGHT * s, fade * progress);
        }
    }

    /// Last few hours of readings as dots over the target-range band.
    #[allow(clippy::too_many_arguments)]
    fn draw_graph(&self, app: &App, rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        let f = self.formats.as_ref().unwrap();
        unsafe {
            brush.SetColor(&color(Rgb(255, 255, 255), a8(13.0 * alpha)));
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(x, y, x + w, y + h), radiusX: 4.0, radiusY: 4.0 }, brush);
        }
        let Some(g) = app.graph() else {
            self.text(rt, brush, "No graph data yet", &f.small, Rgb(150, 150, 150), a8(160.0 * alpha), x + 6.0, y + h / 2.0 - 6.0);
            return;
        };
        let r = (h / 22.0).clamp(1.2, 3.0);
        let pad = r + 1.0;
        unsafe {
            brush.SetColor(&color(Rgb(0, 255, 0), a8(20.0 * alpha)));
            rt.FillRectangle(&rect(x, y + g.band.0 * h, x + w, y + g.band.1 * h), brush);
            for p in &g.points {
                let center = Vector2 { X: x + pad + p.fx * (w - 2.0 * pad), Y: y + pad + p.fy * (h - 2.0 * pad) };
                brush.SetColor(&color(p.color, a8(230.0 * alpha)));
                rt.FillEllipse(&D2D1_ELLIPSE { point: center, radiusX: r, radiusY: r }, brush);
            }
        }
    }

    /// Non-dismissable "Low Reservoir" banner across the top of the window. Semi-transparent so the
    /// acrylic blur shows through.
    fn draw_banner(&self, app: &App, rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, height: f32) {
        let f = self.formats.as_ref().unwrap();
        let a = (app.banner_frac * app.fade_alpha).clamp(0.0, 1.0);
        let w = app.client_w_dip();
        let pad = (4.0 * app.ui_scale()).round();
        unsafe {
            brush.SetColor(&color(Rgb(200, 30, 30), a8(150.0 * a)));
            rt.FillRectangle(&rect(0.0, 0.0, w, height), brush);
            brush.SetColor(&color(Rgb(255, 100, 100), a8(190.0 * a)));
            rt.DrawLine(
                Vector2 { X: 0.0, Y: height - 0.5 },
                Vector2 { X: w, Y: height - 0.5 },
                brush,
                1.0,
                None,
            );

            let ws: Vec<u16> = app.banner_text().encode_utf16().collect();
            let draw = |dx: f32, dy: f32| {
                rt.DrawText(
                    &ws,
                    &f.banner,
                    &rect(pad + dx, dy, w - pad + dx, height + dy),
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NO_SNAP | D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            };
            brush.SetColor(&color(Rgb(0, 0, 0), a8(200.0 * a)));
            draw(1.0, 1.0);
            brush.SetColor(&color(Rgb(255, 255, 255), a8(255.0 * a)));
            draw(0.0, 0.0);
        }
    }
}

/// Final transform = (translate by `off_y`) -> (zoom about (mx, my)) -> (DPI scale `k`).
fn affine(k: f32, zoom: f32, mx: f32, my: f32, off_y: f32) -> Matrix3x2 {
    Matrix3x2 { M11: k * zoom, M12: 0.0, M21: 0.0, M22: k * zoom, M31: k * (1.0 - zoom) * mx, M32: k * (zoom * off_y + (1.0 - zoom) * my) }
}
