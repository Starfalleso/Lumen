use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Corners, CursorStyle, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, Render, RenderImage, ScrollDelta, ScrollWheelEvent, SharedString, Window, WindowBounds,
    WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
use image::imageops::FilterType;
use image::{Rgba, RgbaImage};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::annotate::{Annotation, AnnotationHistory, apply_annotations};
use crate::capture::{
    self, ExportImageFormat, PhysicalRect, apply_rounded_corner_alpha_mask,
    copy_image_to_clipboard, copy_text_to_clipboard, prompt_save_image_path_sta,
    rgba_to_render_image, save_image_to_path,
};
use crate::config::{Config, CustomBeautifyPreset};
use crate::ocr;
use crate::pin::PinWindow;
use crate::stack::CornerStack;
use crate::theme::ThemePalette;
use crate::win_window;

static ACTIVE_STUDIOS: OnceLock<Mutex<Vec<AnyWindowHandle>>> = OnceLock::new();

fn active_studios() -> &'static Mutex<Vec<AnyWindowHandle>> {
    ACTIVE_STUDIOS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Active tool inside the Beautify & Annotate Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioTool {
    Select,
    Arrow,
    Line,
    Rect,
    Ellipse,
    Pen,
    Highlight,
    Text,
    Callout,
    Step,
    Spotlight,
    Magnify,
    Blur,
    Pixelate,
    SmartErase,
    Crop,
}

/// Stroke thickness preset applied to vector & freehand tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokePreset {
    Thin,
    Medium,
    Thick,
}

impl StrokePreset {
    pub fn label(self) -> &'static str {
        match self {
            StrokePreset::Thin => "Thin",
            StrokePreset::Medium => "Med",
            StrokePreset::Thick => "Thick",
        }
    }

    pub fn multiplier(self) -> f32 {
        match self {
            StrokePreset::Thin => 0.65,
            StrokePreset::Medium => 1.0,
            StrokePreset::Thick => 1.65,
        }
    }
}

/// Output canvas aspect-ratio preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectPreset {
    Auto,
    Ratio16x9,
    Ratio4x3,
    Ratio1x1,
    Ratio9x16,
}

impl AspectPreset {
    pub fn label(self) -> &'static str {
        match self {
            AspectPreset::Auto => "Auto",
            AspectPreset::Ratio16x9 => "16:9",
            AspectPreset::Ratio4x3 => "4:3",
            AspectPreset::Ratio1x1 => "1:1",
            AspectPreset::Ratio9x16 => "9:16",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            AspectPreset::Auto => "auto",
            AspectPreset::Ratio16x9 => "16:9",
            AspectPreset::Ratio4x3 => "4:3",
            AspectPreset::Ratio1x1 => "1:1",
            AspectPreset::Ratio9x16 => "9:16",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s {
            "16:9" => AspectPreset::Ratio16x9,
            "4:3" => AspectPreset::Ratio4x3,
            "1:1" => AspectPreset::Ratio1x1,
            "9:16" => AspectPreset::Ratio9x16,
            _ => AspectPreset::Auto,
        }
    }
}

/// Curated background gradient presets + screenshot Auto-Match + Solid/Transparent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientPreset {
    CarbonDark,
    TokyoNight,
    CatppuccinMocha,
    NocturneViolet,
    Obsidian,
    SolidSlate,
    SolidLight,
    Transparent,
    AutoMatch,
}

impl GradientPreset {
    pub fn label(self) -> &'static str {
        match self {
            GradientPreset::CarbonDark => "Carbon",
            GradientPreset::TokyoNight => "Tokyo",
            GradientPreset::CatppuccinMocha => "Mocha",
            GradientPreset::NocturneViolet => "Violet",
            GradientPreset::Obsidian => "Obsidian",
            GradientPreset::SolidSlate => "Slate",
            GradientPreset::SolidLight => "Light",
            GradientPreset::Transparent => "Clear",
            GradientPreset::AutoMatch => "Auto-Match",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            GradientPreset::CarbonDark => "carbon-dark",
            GradientPreset::TokyoNight => "tokyo-night",
            GradientPreset::CatppuccinMocha => "catppuccin-mocha",
            GradientPreset::NocturneViolet => "nocturne-violet",
            GradientPreset::Obsidian => "obsidian",
            GradientPreset::SolidSlate => "solid-slate",
            GradientPreset::SolidLight => "solid-light",
            GradientPreset::Transparent => "transparent",
            GradientPreset::AutoMatch => "auto-match",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s {
            "tokyo-night" => GradientPreset::TokyoNight,
            "catppuccin-mocha" => GradientPreset::CatppuccinMocha,
            "nocturne-violet" => GradientPreset::NocturneViolet,
            "obsidian" => GradientPreset::Obsidian,
            "solid-slate" => GradientPreset::SolidSlate,
            "solid-light" => GradientPreset::SolidLight,
            "transparent" => GradientPreset::Transparent,
            "auto-match" => GradientPreset::AutoMatch,
            _ => GradientPreset::CarbonDark,
        }
    }

    pub fn colors(self, source: &RgbaImage) -> ([u8; 3], [u8; 3], [u8; 3]) {
        match self {
            GradientPreset::CarbonDark => ([20, 23, 30], [38, 46, 66], [96, 165, 250]),
            GradientPreset::TokyoNight => ([22, 24, 38], [40, 48, 84], [122, 162, 247]),
            GradientPreset::CatppuccinMocha => ([26, 25, 40], [54, 48, 82], [180, 190, 254]),
            GradientPreset::NocturneViolet => ([9, 8, 15], [29, 22, 51], [183, 156, 237]),
            GradientPreset::Obsidian => ([12, 13, 16], [28, 30, 36], [100, 116, 139]),
            GradientPreset::SolidSlate => ([30, 36, 48], [30, 36, 48], [30, 36, 48]),
            GradientPreset::SolidLight => ([241, 245, 249], [241, 245, 249], [241, 245, 249]),
            GradientPreset::Transparent => ([0, 0, 0], [0, 0, 0], [0, 0, 0]),
            GradientPreset::AutoMatch => sample_dominant_gradient(source),
        }
    }
}

/// Non-destructive beautify configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct BeautifySettings {
    pub enabled: bool,
    pub gradient: GradientPreset,
    pub aspect: AspectPreset,
    pub padding: u32,
    pub corner_radius: u32,
    pub shadow_enabled: bool,
    pub shadow_intensity: f32,
    pub inner_border: bool,
    pub window_frame: bool,
}

impl Default for BeautifySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            gradient: GradientPreset::CarbonDark,
            aspect: AspectPreset::Auto,
            padding: 48,
            corner_radius: 14,
            shadow_enabled: true,
            shadow_intensity: 0.55,
            inner_border: true,
            window_frame: false,
        }
    }
}

/// Resolved output canvas dimensions and screenshot placement inside the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasLayout {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub card_x: u32,
    pub card_y: u32,
    pub card_w: u32,
    pub card_h: u32,
}

/// Samples dominant tones across `img` to build a harmonious dark mesh gradient.
pub fn sample_dominant_gradient(img: &RgbaImage) -> ([u8; 3], [u8; 3], [u8; 3]) {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let step_x = (w / 24).max(1);
    let step_y = (h / 24).max(1);

    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut count = 0u64;

    let mut best_sat = -1.0f32;
    let mut accent = [96u8, 165u8, 250u8];

    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let [r, g, b, a] = img.get_pixel(x, y).0;
            if a > 32 {
                sum_r += r as u64;
                sum_g += g as u64;
                sum_b += b as u64;
                count += 1;

                let max_c = r.max(g).max(b) as f32;
                let min_c = r.min(g).min(b) as f32;
                let sat = if max_c > 0.0 {
                    (max_c - min_c) / max_c
                } else {
                    0.0
                };
                let luma = (r as f32 * 0.299 + g as f32 * 0.587 + b as f32 * 0.114) / 255.0;
                let score = sat * (1.0 - (luma - 0.55).abs());
                if score > best_sat {
                    best_sat = score;
                    accent = [r, g, b];
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let avg = if count > 0 {
        [
            (sum_r / count) as u8,
            (sum_g / count) as u8,
            (sum_b / count) as u8,
        ]
    } else {
        [30, 36, 48]
    };

    let dark = [
        ((avg[0] as f32 * 0.18) + (accent[0] as f32 * 0.10)).round().clamp(10.0, 64.0) as u8,
        ((avg[1] as f32 * 0.18) + (accent[1] as f32 * 0.10)).round().clamp(10.0, 64.0) as u8,
        ((avg[2] as f32 * 0.20) + (accent[2] as f32 * 0.12)).round().clamp(14.0, 76.0) as u8,
    ];
    let mid = [
        ((avg[0] as f32 * 0.28) + (accent[0] as f32 * 0.34)).round().clamp(24.0, 140.0) as u8,
        ((avg[1] as f32 * 0.28) + (accent[1] as f32 * 0.34)).round().clamp(24.0, 140.0) as u8,
        ((avg[2] as f32 * 0.30) + (accent[2] as f32 * 0.36)).round().clamp(30.0, 155.0) as u8,
    ];
    (dark, mid, accent)
}

/// Computes output canvas dimensions and centered card placement for `src_w × src_h`.
pub fn compute_canvas_layout(
    src_w: u32,
    src_h: u32,
    settings: &BeautifySettings,
) -> CanvasLayout {
    let sw = src_w.max(1);
    let sh = src_h.max(1);

    if !settings.enabled {
        return CanvasLayout {
            canvas_w: sw,
            canvas_h: sh,
            card_x: 0,
            card_y: 0,
            card_w: sw,
            card_h: sh,
        };
    }

    let pad = settings.padding;
    let (canvas_w, canvas_h) = match settings.aspect {
        AspectPreset::Auto => (sw + pad * 2, sh + pad * 2),
        AspectPreset::Ratio16x9 => fit_aspect_canvas(sw + pad * 2, sh + pad * 2, 1920, 1080, 16.0 / 9.0),
        AspectPreset::Ratio4x3 => fit_aspect_canvas(sw + pad * 2, sh + pad * 2, 1600, 1200, 4.0 / 3.0),
        AspectPreset::Ratio1x1 => fit_aspect_canvas(sw + pad * 2, sh + pad * 2, 1200, 1200, 1.0),
        AspectPreset::Ratio9x16 => fit_aspect_canvas(sw + pad * 2, sh + pad * 2, 1080, 1920, 9.0 / 16.0),
    };

    let avail_w = canvas_w.saturating_sub(pad * 2).max(16) as f32;
    let avail_h = canvas_h.saturating_sub(pad * 2).max(16) as f32;

    let scale = if settings.aspect == AspectPreset::Auto {
        1.0
    } else {
        (avail_w / sw as f32).min(avail_h / sh as f32)
    };

    let card_w = ((sw as f32 * scale).round() as u32).clamp(1, canvas_w);
    let card_h = ((sh as f32 * scale).round() as u32).clamp(1, canvas_h);
    let card_x = (canvas_w - card_w) / 2;
    let card_y = (canvas_h - card_h) / 2;

    CanvasLayout {
        canvas_w,
        canvas_h,
        card_x,
        card_y,
        card_w,
        card_h,
    }
}

fn fit_aspect_canvas(
    min_w: u32,
    min_h: u32,
    base_w: u32,
    base_h: u32,
    ratio: f32,
) -> (u32, u32) {
    if min_w <= base_w && min_h <= base_h {
        return (base_w, base_h);
    }
    let w_from_h = (min_h as f32 * ratio).ceil() as u32;
    if w_from_h >= min_w {
        (w_from_h, min_h)
    } else {
        let h_from_w = (min_w as f32 / ratio).ceil() as u32;
        (min_w, h_from_w)
    }
}

pub fn window_chrome_height(src_h: u32, settings: &BeautifySettings) -> u32 {
    if settings.window_frame {
        (src_h / 16).clamp(22, 34)
    } else {
        0
    }
}

fn prepend_window_chrome(annotated: RgbaImage, chrome_h: u32) -> RgbaImage {
    if chrome_h == 0 {
        return annotated;
    }
    let w = annotated.width();
    let h = annotated.height() + chrome_h;
    let mut out = RgbaImage::from_pixel(w, h, Rgba([28, 32, 44, 255]));
    // Bottom 1px divider between chrome and screenshot content.
    let div_y = chrome_h.saturating_sub(1);
    for x in 0..w {
        out.put_pixel(x, div_y, Rgba([54, 62, 82, 255]));
    }
    // Three subtle window control dots on the left.
    let cy = chrome_h as f32 * 0.5;
    let r = (chrome_h as f32 * 0.19).clamp(3.0, 5.5);
    let dots = [
        (16.0f32, [248u8, 113u8, 113u8, 255]),
        (16.0 + r * 3.4, [251, 191, 36, 255]),
        (16.0 + r * 6.8, [52, 211, 153, 255]),
    ];
    for (cx, col) in dots {
        for py in 0..chrome_h {
            for px in 0..w.min((cx + r + 2.0) as u32) {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= r {
                    out.put_pixel(px, py, Rgba(col));
                }
            }
        }
    }
    for sy in 0..annotated.height() {
        for sx in 0..w {
            out.put_pixel(sx, sy + chrome_h, *annotated.get_pixel(sx, sy));
        }
    }
    out
}

/// Identity of a rendered static background (gradient + shadow) so Studio can reuse it
/// across drag-time preview rebuilds instead of recomputing ~1M pixels per mouse move.
#[derive(Debug, Clone, PartialEq)]
pub struct BgKey {
    layout: CanvasLayout,
    gradient: GradientPreset,
    shadow_enabled: bool,
    shadow_bits: u32,
    padding: u32,
    corner_radius: u32,
}

/// Cached static background keyed by `BgKey`. Must be cleared whenever the source image changes
/// (crop / reset) because `GradientPreset::AutoMatch` samples the source pixels.
pub type BgCache = Option<(BgKey, RgbaImage)>;

fn build_background(
    source: &RgbaImage,
    settings: &BeautifySettings,
    layout: &CanvasLayout,
) -> RgbaImage {
    let mut canvas = if settings.gradient == GradientPreset::Transparent {
        RgbaImage::from_pixel(layout.canvas_w, layout.canvas_h, Rgba([0, 0, 0, 0]))
    } else {
        let (c0, c1, c2) = settings.gradient.colors(source);
        render_mesh_gradient(layout.canvas_w, layout.canvas_h, c0, c1, c2)
    };

    if settings.shadow_enabled && settings.shadow_intensity > 0.01 && settings.padding > 0 {
        draw_soft_shadow(
            &mut canvas,
            layout.card_x,
            layout.card_y,
            layout.card_w,
            layout.card_h,
            settings.corner_radius as f32,
            settings.shadow_intensity,
        );
    }
    canvas
}

/// Renders the final annotated and beautified `RgbaImage`.
pub fn render_beautified(
    source: &RgbaImage,
    settings: &BeautifySettings,
    annotations: &[Annotation],
) -> RgbaImage {
    let mut cache: BgCache = None;
    render_beautified_cached(source, settings, annotations, &mut cache)
}

/// Same as `render_beautified`, but reuses/updates `cache` for the static gradient + shadow.
pub fn render_beautified_cached(
    source: &RgbaImage,
    settings: &BeautifySettings,
    annotations: &[Annotation],
    cache: &mut BgCache,
) -> RgbaImage {
    let annotated = apply_annotations(source, annotations);
    if !settings.enabled {
        return annotated;
    }

    let chrome_h = window_chrome_height(annotated.height(), settings);
    let framed = prepend_window_chrome(annotated, chrome_h);

    let layout = compute_canvas_layout(framed.width(), framed.height(), settings);
    let key = BgKey {
        layout,
        gradient: settings.gradient,
        shadow_enabled: settings.shadow_enabled,
        shadow_bits: settings.shadow_intensity.to_bits(),
        padding: settings.padding,
        corner_radius: settings.corner_radius,
    };
    if !cache.as_ref().is_some_and(|(k, _)| *k == key) {
        let bg = build_background(source, settings, &layout);
        *cache = Some((key, bg));
    }
    let mut canvas = cache
        .as_ref()
        .map(|(_, img)| img.clone())
        .expect("background cache populated");

    let mut card = if layout.card_w != framed.width() || layout.card_h != framed.height() {
        image::imageops::resize(&framed, layout.card_w, layout.card_h, FilterType::Triangle)
    } else {
        framed
    };

    if settings.corner_radius > 0 {
        apply_rounded_corner_alpha_mask(&mut card, settings.corner_radius as f32);
    }

    composite_over(&mut canvas, &card, layout.card_x, layout.card_y);

    if settings.inner_border {
        draw_rounded_inner_border(
            &mut canvas,
            layout.card_x,
            layout.card_y,
            layout.card_w,
            layout.card_h,
            settings.corner_radius as f32,
        );
    }

    canvas
}

fn render_mesh_gradient(
    w: u32,
    h: u32,
    c0: [u8; 3],
    c1: [u8; 3],
    c2: [u8; 3],
) -> RgbaImage {
    let mut out = RgbaImage::new(w, h);
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;

    for y in 0..h {
        let ny = y as f32 / hf;
        for x in 0..w {
            let nx = x as f32 / wf;
            let diag = (nx * 0.55 + ny * 0.45).clamp(0.0, 1.0);

            // Soft radial bloom centered around (0.78, 0.22)
            let dx = nx - 0.78;
            let dy = ny - 0.22;
            let bloom = (1.0 - ((dx * dx + dy * dy).sqrt() / 0.85)).clamp(0.0, 1.0).powi(2) * 0.42;

            let mut rgb = [0u8; 3];
            for ch in 0..3 {
                let base = c0[ch] as f32 * (1.0 - diag) + c1[ch] as f32 * diag;
                let mixed = base * (1.0 - bloom) + c2[ch] as f32 * bloom;
                rgb[ch] = mixed.round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(x, y, Rgba([rgb[0], rgb[1], rgb[2], 255]));
        }
    }
    out
}

fn draw_soft_shadow(
    canvas: &mut RgbaImage,
    cx: u32,
    cy: u32,
    cw: u32,
    ch: u32,
    radius: f32,
    intensity: f32,
) {
    let spread = 24i32;
    let offset_y = 10i32;
    let max_alpha = 0.52 * intensity.clamp(0.0, 1.0);

    let x0 = (cx as i32 - spread).max(0) as u32;
    let y0 = (cy as i32 - spread + offset_y).max(0) as u32;
    let x1 = ((cx + cw) as i32 + spread).min(canvas.width() as i32) as u32;
    let y1 = ((cy + ch) as i32 + spread + offset_y).min(canvas.height() as i32) as u32;

    let half_w = cw as f32 * 0.5;
    let half_h = ch as f32 * 0.5;
    let center_x = cx as f32 + half_w;
    let center_y = cy as f32 + offset_y as f32 + half_h;
    let r = radius.min(half_w).min(half_h);

    for py in y0..y1 {
        let dy = ((py as f32 + 0.5) - center_y).abs() - (half_h - r);
        for px in x0..x1 {
            let dx = ((px as f32 + 0.5) - center_x).abs() - (half_w - r);
            let qx = dx.max(0.0);
            let qy = dy.max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r;
            if sdf >= 0.0 && sdf < spread as f32 {
                let t = 1.0 - (sdf / spread as f32);
                let alpha = max_alpha * t * t;
                let dst = canvas.get_pixel_mut(px, py);
                if dst.0[3] == 0 {
                    dst.0 = [0, 0, 0, (alpha * 255.0).round().clamp(0.0, 255.0) as u8];
                } else {
                    let inv = 1.0 - alpha;
                    dst.0[0] = (dst.0[0] as f32 * inv).round() as u8;
                    dst.0[1] = (dst.0[1] as f32 * inv).round() as u8;
                    dst.0[2] = (dst.0[2] as f32 * inv).round() as u8;
                }
            }
        }
    }
}

fn composite_over(dst: &mut RgbaImage, src: &RgbaImage, ox: u32, oy: u32) {
    let dw = dst.width() as usize;
    let dh = dst.height() as usize;
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    let (ox, oy) = (ox as usize, oy as usize);
    if ox >= dw || oy >= dh || sw == 0 || sh == 0 {
        return;
    }
    let copy_w = sw.min(dw - ox);
    let rows = sh.min(dh - oy);
    let src_raw = src.as_raw();
    let dst_raw: &mut [u8] = &mut *dst;

    for sy in 0..rows {
        let s_start = sy * sw * 4;
        let s_row = &src_raw[s_start..s_start + copy_w * 4];
        let d_start = ((oy + sy) * dw + ox) * 4;
        let d_row = &mut dst_raw[d_start..d_start + copy_w * 4];
        for (sp, dp) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(4)) {
            let a = sp[3];
            if a == 255 {
                dp.copy_from_slice(sp);
            } else if a > 0 {
                let sa = a as f32 / 255.0;
                let da = dp[3] as f32 / 255.0;
                let out_a = sa + da * (1.0 - sa);
                if out_a > 0.001 {
                    let inv_sa = 1.0 - sa;
                    for ch in 0..3 {
                        dp[ch] = ((sp[ch] as f32 * sa + dp[ch] as f32 * da * inv_sa) / out_a)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                    dp[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

fn draw_rounded_inner_border(
    canvas: &mut RgbaImage,
    cx: u32,
    cy: u32,
    cw: u32,
    ch: u32,
    radius: f32,
) {
    let half_w = cw as f32 * 0.5;
    let half_h = ch as f32 * 0.5;
    let center_x = cx as f32 + half_w;
    let center_y = cy as f32 + half_h;
    let r = radius.min(half_w).min(half_h);

    let x0 = cx;
    let y0 = cy;
    let x1 = (cx + cw).min(canvas.width());
    let y1 = (cy + ch).min(canvas.height());

    for py in y0..y1 {
        let dy = ((py as f32 + 0.5) - center_y).abs() - (half_h - r);
        for px in x0..x1 {
            let dx = ((px as f32 + 0.5) - center_x).abs() - (half_w - r);
            let qx = dx.max(0.0);
            let qy = dy.max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r;
            if (-1.2..=0.2).contains(&sdf) {
                let alpha = 0.22;
                let inv = 1.0 - alpha;
                let dp = canvas.get_pixel_mut(px, py);
                dp.0[0] = (255.0 * alpha + dp.0[0] as f32 * inv).round() as u8;
                dp.0[1] = (255.0 * alpha + dp.0[1] as f32 * inv).round() as u8;
                dp.0[2] = (255.0 * alpha + dp.0[2] as f32 * inv).round() as u8;
            }
        }
    }
}

const STUDIO_WIN_W: f32 = 1140.0;
const STUDIO_WIN_H: f32 = 760.0;
const SIDEBAR_W: f32 = 268.0;
const CANVAS_PAD: f32 = 56.0;
const COLOR_WHEEL_SIZE: u32 = 160;

fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> [u8; 3] {
    let h = (h_deg.rem_euclid(360.0)) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    [
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn build_color_wheel_image(size: u32, value: f32) -> Arc<RenderImage> {
    let mut img = RgbaImage::new(size, size);
    let r = size as f32 * 0.5;
    let center = r - 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r {
                let sat = (dist / r).clamp(0.0, 1.0);
                let hue = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                let [rr, gg, bb] = hsv_to_rgb(hue, sat, value);
                let edge_alpha = (r - dist).clamp(0.0, 1.5) / 1.5;
                let a = (edge_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, Rgba([rr, gg, bb, a]));
            } else {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
    }
    rgba_to_render_image(&img)
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let hue = if d < 1e-5 {
        0.0
    } else if (max - rf).abs() < 1e-5 {
        60.0 * (((gf - bf) / d) % 6.0)
    } else if (max - gf).abs() < 1e-5 {
        60.0 * (((bf - rf) / d) + 2.0)
    } else {
        60.0 * (((rf - gf) / d) + 4.0)
    }
    .rem_euclid(360.0);
    let sat = if max < 1e-5 { 0.0 } else { d / max };
    (hue, sat, max)
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if (max - rf).abs() < 1e-5 {
        60.0 * (((gf - bf) / d) % 6.0)
    } else if (max - gf).abs() < 1e-5 {
        60.0 * (((bf - rf) / d) + 2.0)
    } else {
        60.0 * (((rf - gf) / d) + 4.0)
    }
    .rem_euclid(360.0);
    (
        h.round() as u16 % 360,
        (s * 100.0).round().clamp(0.0, 100.0) as u8,
        (l * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

fn parse_color_input(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(',') {
        let parts: Vec<&str> = s.split(',').map(str::trim).collect();
        if parts.len() == 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            return Some([r, g, b, 255]);
        }
        return None;
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some([r, g, b, 255]);
    }
    if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
        let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
        let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
        return Some([r, g, b, 255]);
    }
    None
}

fn build_brightness_bar_image(width: u32, height: u32, hue: f32, sat: f32) -> Arc<RenderImage> {
    let mut img = RgbaImage::new(width.max(1), height.max(1));
    let denom = (width.saturating_sub(1)).max(1) as f32;
    for x in 0..width.max(1) {
        let val = (x as f32 / denom).clamp(0.0, 1.0);
        let [rr, gg, bb] = hsv_to_rgb(hue, sat, val);
        for y in 0..height.max(1) {
            img.put_pixel(x, y, Rgba([rr, gg, bb, 255]));
        }
    }
    rgba_to_render_image(&img)
}

#[allow(clippy::too_many_arguments)]
fn map_canvas_point_to_source(
    mx: f32,
    my: f32,
    bx: f32,
    by: f32,
    bw: f32,
    bh: f32,
    layout: &CanvasLayout,
    full_w: u32,
    full_h: u32,
) -> Option<(f32, f32)> {
    let cw = layout.canvas_w.max(1) as f32;
    let ch = layout.canvas_h.max(1) as f32;
    let bw = bw.max(1.0);
    let bh = bh.max(1.0);

    let fit = (bw / cw).min(bh / ch);
    let disp_w = cw * fit;
    let disp_h = ch * fit;
    let disp_x = bx + (bw - disp_w) * 0.5;
    let disp_y = by + (bh - disp_h) * 0.5;

    let canvas_x = (mx - disp_x) / fit;
    let canvas_y = (my - disp_y) / fit;

    let sx = ((canvas_x - layout.card_x as f32) / layout.card_w.max(1) as f32) * full_w as f32;
    let sy = ((canvas_y - layout.card_y as f32) / layout.card_h.max(1) as f32) * full_h as f32;

    if sx < -24.0 || sy < -24.0 || sx > full_w as f32 + 24.0 || sy > full_h as f32 + 24.0 {
        return None;
    }
    Some((
        sx.clamp(0.0, full_w as f32),
        sy.clamp(0.0, full_h as f32),
    ))
}

/// Non-destructive GPUI Beautify & Annotate Studio window.
pub struct StudioWindow;

impl StudioWindow {
    /// Opens the Studio editor window for `image` starting on `initial_tool`.
    pub fn open(
        image: RgbaImage,
        initial_tool: StudioTool,
        config: Config,
        cx: &mut App,
    ) -> Result<()> {
        let (work, _) = win_window::primary_work_area();
        let w = STUDIO_WIN_W.min((work.width - 40).max(760) as f32);
        let h = STUDIO_WIN_H.min((work.height - 40).max(520) as f32);
        let x = work.x as f32 + (work.width as f32 - w) * 0.5;
        let y = work.y as f32 + (work.height as f32 - h) * 0.5;

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(x), px(y)),
                size: size(px(w), px(h)),
            })),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(SharedString::from("Lumen Studio")),
                appears_transparent: false,
                ..Default::default()
            }),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(820.0), px(540.0))),
            ..Default::default()
        };

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    win_window::install_settingchange_guard(hwnd);
                }
            }
            let view = cx.new(|cx| StudioView::new(image, initial_tool, config, cx));
            let focus_handle = view.read(cx).focus_handle.clone();
            window.focus(&focus_handle);
            view
        })?;

        active_studios().lock().expect("studio lock").push(handle.into());
        Ok(())
    }

    /// Closes all open Studio windows cleanly (used on app quit).
    pub fn close_all(cx: &mut App) {
        let handles = std::mem::take(&mut *active_studios().lock().expect("studio lock"));
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| {
                if let Ok(raw) = HasWindowHandle::window_handle(window) {
                    if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                        win_window::uninstall_settingchange_guard(HWND(
                            win32.hwnd.get() as *mut _,
                        ));
                    }
                }
                window.remove_window();
            });
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DragShape {
    start_x: f32,
    start_y: f32,
    curr_x: f32,
    curr_y: f32,
}

#[derive(Debug, Clone)]
struct PendingText {
    x: f32,
    y: f32,
    buffer: String,
    scale: u32,
    max_width: Option<f32>,
    is_callout: bool,
    callout_w: f32,
    callout_h: f32,
}

#[derive(Debug, Clone, Copy)]
struct MoveAnnotationDrag {
    index: usize,
    last_x: f32,
    last_y: f32,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextHandle {
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl TextHandle {
    fn is_left(self) -> bool {
        matches!(self, TextHandle::Left | TextHandle::TopLeft | TextHandle::BottomLeft)
    }

    fn is_top(self) -> bool {
        matches!(self, TextHandle::TopLeft | TextHandle::TopRight)
    }

    fn is_corner(self) -> bool {
        !matches!(self, TextHandle::Left | TextHandle::Right)
    }
}

#[derive(Debug, Clone, Copy)]
struct ResizeTextState {
    handle: TextHandle,
    origin_x: f32,
    anchor_right: f32,
    start_y: f32,
    start_scale: u32,
}

#[derive(Debug, Clone, Copy)]
struct ResizeTextDrag {
    index: usize,
    state: ResizeTextState,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy)]
enum PendingTextDrag {
    Move { last_x: f32, last_y: f32 },
    Resize(ResizeTextState),
    CalloutResize { anchor_x: f32, anchor_y: f32 },
}

fn hit_test_text_handle(
    sx: f32,
    sy: f32,
    bx: f32,
    by: f32,
    bw: f32,
    bh: f32,
    tol: f32,
) -> Option<TextHandle> {
    let left = bx - 6.0;
    let right = bx + bw + 6.0;
    let top = by - 6.0;
    let bottom = by + bh + 6.0;

    let corners = [
        (TextHandle::TopLeft, left, top),
        (TextHandle::TopRight, right, top),
        (TextHandle::BottomLeft, left, bottom),
        (TextHandle::BottomRight, right, bottom),
    ];
    if let Some((h, _)) = corners
        .into_iter()
        .map(|(h, hx, hy)| (h, ((sx - hx).powi(2) + (sy - hy).powi(2)).sqrt()))
        .filter(|(_, d)| *d <= tol)
        .min_by(|a, b| a.1.total_cmp(&b.1))
    {
        return Some(h);
    }

    // Entire vertical edge bars are grabbable so widening/reflowing is effortless.
    let edge_tol = (tol * 0.75).max(12.0);
    let in_v = sy >= top - 4.0 && sy <= bottom + 4.0;
    if in_v && (sx - left).abs() <= edge_tol {
        return Some(TextHandle::Left);
    }
    if in_v && (sx - right).abs() <= edge_tol {
        return Some(TextHandle::Right);
    }
    None
}

fn compute_text_resize(
    state: ResizeTextState,
    sx: f32,
    sy: f32,
    max_w: f32,
) -> (Option<f32>, f32, u32) {
    let (next_x, next_w) = if state.handle.is_left() {
        let w = (state.anchor_right - sx).clamp(60.0, max_w);
        (Some(state.anchor_right - w), w)
    } else {
        let w = (sx - state.origin_x).clamp(60.0, max_w);
        (None, w)
    };
    let next_scale = if state.handle.is_corner() {
        let raw_dy = if state.handle.is_top() {
            state.start_y - sy
        } else {
            sy - state.start_y
        };
        let scale_delta = (raw_dy / 22.0).round() as i32;
        (state.start_scale as i32 + scale_delta).clamp(1, 6) as u32
    } else {
        state.start_scale
    };
    (next_x, next_w, next_scale)
}

fn push_text_selection_handles(
    list: &mut Vec<Annotation>,
    bx: f32,
    by: f32,
    bw: f32,
    bh: f32,
    sc: f32,
) {
    let left = (bx - 6.0) * sc;
    let right = (bx + bw + 6.0) * sc;
    let top = (by - 6.0) * sc;
    let bottom = (by + bh + 6.0) * sc;
    let mid_y = (top + bottom) * 0.5;
    let pill_h = (bottom - top).clamp(18.0, 32.0) * 0.55;

    // Frame
    list.push(Annotation::Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
        color: [56, 189, 248, 220],
        thickness: 1.5,
        filled: false,
    });
    // Left & right edge wrap-width grip pills
    for hx in [left, right] {
        list.push(Annotation::Rect {
            x: hx - 3.5,
            y: mid_y - pill_h * 0.5,
            w: 7.0,
            h: pill_h,
            color: [255, 255, 255, 255],
            thickness: 2.0,
            filled: true,
        });
        list.push(Annotation::Rect {
            x: hx - 3.5,
            y: mid_y - pill_h * 0.5,
            w: 7.0,
            h: pill_h,
            color: [56, 189, 248, 255],
            thickness: 1.5,
            filled: false,
        });
    }
    // All 4 corner resize handles (width + font size)
    for (hx, hy) in [(left, top), (right, top), (left, bottom), (right, bottom)] {
        list.push(Annotation::Rect {
            x: hx - 5.0,
            y: hy - 5.0,
            w: 10.0,
            h: 10.0,
            color: [255, 255, 255, 255],
            thickness: 1.5,
            filled: true,
        });
        list.push(Annotation::Rect {
            x: hx - 5.0,
            y: hy - 5.0,
            w: 10.0,
            h: 10.0,
            color: [56, 189, 248, 255],
            thickness: 2.2,
            filled: false,
        });
    }
}

#[derive(Debug, Clone, Copy)]
struct EndpointDrag {
    index: usize,
    which: u8,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy)]
struct ResizeBoxDrag {
    index: usize,
    anchor_x: f32,
    anchor_y: f32,
    is_magnify: bool,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Frame,
    Style,
    Layers,
}

struct StudioView {
    original_source: RgbaImage,
    full_source: RgbaImage,
    preview_source: RgbaImage,
    preview_scale: f32,
    is_cropped: bool,
    settings: BeautifySettings,
    history: AnnotationHistory,
    tool: StudioTool,
    stroke_preset: StrokePreset,
    shape_filled: bool,
    active_color: [u8; 4],
    text_scale: u32,
    text_box_width: Option<f32>,
    preview_image: Arc<RenderImage>,
    preview_dirty: bool,
    bg_cache: BgCache,
    canvas_img_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    config: Config,
    palette: ThemePalette,
    focus_handle: FocusHandle,
    drag_shape: Option<DragShape>,
    freehand_points: Vec<(f32, f32)>,
    move_drag: Option<MoveAnnotationDrag>,
    resize_text_drag: Option<ResizeTextDrag>,
    endpoint_drag: Option<EndpointDrag>,
    resize_box_drag: Option<ResizeBoxDrag>,
    selected_annotation: Option<usize>,
    pending_text: Option<PendingText>,
    pending_text_drag: Option<PendingTextDrag>,
    export_format: ExportImageFormat,
    sidebar_tab: SidebarTab,
    sidebar_collapsed: bool,
    color_picker_open: bool,
    color_wheel_hue: f32,
    color_wheel_sat: f32,
    color_wheel_val: f32,
    color_wheel_image: Arc<RenderImage>,
    color_wheel_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    color_wheel_dragging: bool,
    brightness_bar_image: Arc<RenderImage>,
    brightness_bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    brightness_dragging: bool,
    hex_input_active: bool,
    hex_input_buf: String,
    recent_colors: Vec<[u8; 4]>,
    eyedropper_active: bool,
    canvas_zoom: f32,
    canvas_pan: (f32, f32),
    pan_drag: Option<(f32, f32)>,
    space_held: bool,
    qr_open: bool,
    qr_input_active: bool,
    qr_input_buf: String,
    qr_cursor: usize,
    qr_sel_anchor: Option<usize>,
    qr_selecting: bool,
    qr_scroll_x: Rc<Cell<f32>>,
    qr_input_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hovered_tool: Option<(usize, &'static str)>,
    toast: Option<String>,
}

impl StudioView {
    fn compute_preview(full_source: &RgbaImage) -> (RgbaImage, f32) {
        let max_preview = 900.0f32;
        let max_dim = full_source.width().max(full_source.height()) as f32;
        let preview_scale = if max_dim > max_preview {
            max_preview / max_dim
        } else {
            1.0
        };
        let preview_source = if preview_scale < 0.99 {
            let pw = (full_source.width() as f32 * preview_scale).round().max(1.0) as u32;
            let ph = (full_source.height() as f32 * preview_scale).round().max(1.0) as u32;
            image::imageops::resize(full_source, pw, ph, FilterType::Triangle)
        } else {
            full_source.clone()
        };
        (preview_source, preview_scale)
    }

    fn new(
        full_source: RgbaImage,
        initial_tool: StudioTool,
        config: Config,
        cx: &mut Context<Self>,
    ) -> Self {
        let (preview_source, preview_scale) = Self::compute_preview(&full_source);
        let original_source = full_source.clone();

        let settings = BeautifySettings::default();
        let palette = config.theme.palette();
        let mut view = Self {
            original_source,
            full_source,
            preview_source,
            preview_scale,
            is_cropped: false,
            settings,
            history: AnnotationHistory::default(),
            tool: initial_tool,
            stroke_preset: StrokePreset::Medium,
            shape_filled: false,
            active_color: [248, 250, 252, 255],
            text_scale: 3,
            text_box_width: None,
            preview_image: Arc::new(RenderImage::new(smallvec::SmallVec::new())),
            preview_dirty: false,
            bg_cache: None,
            canvas_img_bounds: Rc::new(Cell::new(None)),
            config,
            palette,
            focus_handle: cx.focus_handle(),
            drag_shape: None,
            freehand_points: Vec::new(),
            move_drag: None,
            resize_text_drag: None,
            endpoint_drag: None,
            resize_box_drag: None,
            selected_annotation: None,
            pending_text: None,
            pending_text_drag: None,
            export_format: ExportImageFormat::Png,
            sidebar_tab: SidebarTab::Frame,
            sidebar_collapsed: true,
            color_picker_open: false,
            color_wheel_hue: 210.0,
            color_wheel_sat: 0.02,
            color_wheel_val: 0.99,
            color_wheel_image: build_color_wheel_image(COLOR_WHEEL_SIZE, 0.99),
            color_wheel_bounds: Rc::new(Cell::new(None)),
            color_wheel_dragging: false,
            brightness_bar_image: build_brightness_bar_image(COLOR_WHEEL_SIZE, 14, 210.0, 0.02),
            brightness_bar_bounds: Rc::new(Cell::new(None)),
            brightness_dragging: false,
            hex_input_active: false,
            hex_input_buf: "#F8FAFC".to_owned(),
            recent_colors: Vec::new(),
            eyedropper_active: false,
            canvas_zoom: 1.0,
            canvas_pan: (0.0, 0.0),
            pan_drag: None,
            space_held: false,
            qr_open: false,
            qr_input_active: false,
            qr_input_buf: String::new(),
            qr_cursor: 0,
            qr_sel_anchor: None,
            qr_selecting: false,
            qr_scroll_x: Rc::new(Cell::new(0.0)),
            qr_input_bounds: Rc::new(Cell::new(None)),
            hovered_tool: None,
            toast: None,
        };
        view.rebuild_preview(None);
        view
    }

    fn scaled_settings_for_preview(&self) -> BeautifySettings {
        let mut s = self.settings.clone();
        s.padding = (s.padding as f32 * self.preview_scale).round() as u32;
        s.corner_radius = (s.corner_radius as f32 * self.preview_scale).round() as u32;
        s
    }

    fn scaled_annotations_for_preview(&self) -> Vec<Annotation> {
        let sc = self.preview_scale;
        let mut list: Vec<Annotation> = self
            .history
            .items()
            .iter()
            .map(|ann| match ann {
                Annotation::Arrow {
                    x1,
                    y1,
                    x2,
                    y2,
                    color,
                    thickness,
                } => Annotation::Arrow {
                    x1: x1 * sc,
                    y1: y1 * sc,
                    x2: x2 * sc,
                    y2: y2 * sc,
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
                },
                Annotation::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    color,
                    thickness,
                } => Annotation::Line {
                    x1: x1 * sc,
                    y1: y1 * sc,
                    x2: x2 * sc,
                    y2: y2 * sc,
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
                },
                Annotation::Pen {
                    points,
                    color,
                    thickness,
                } => Annotation::Pen {
                    points: points.iter().map(|&(px, py)| (px * sc, py * sc)).collect(),
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
                },
                Annotation::Highlight {
                    points,
                    color,
                    thickness,
                } => Annotation::Highlight {
                    points: points.iter().map(|&(px, py)| (px * sc, py * sc)).collect(),
                    color: *color,
                    thickness: (*thickness * sc).max(4.0),
                },
                Annotation::Rect {
                    x,
                    y,
                    w,
                    h,
                    color,
                    thickness,
                    filled,
                } => Annotation::Rect {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
                    filled: *filled,
                },
                Annotation::Text {
                    x,
                    y,
                    text,
                    color,
                    scale,
                    max_width,
                } => Annotation::Text {
                    x: x * sc,
                    y: y * sc,
                    text: text.clone(),
                    color: *color,
                    scale: ((*scale as f32) * sc).round().max(1.0) as u32,
                    max_width: max_width.map(|mw| mw * sc),
                },
                Annotation::Callout {
                    x,
                    y,
                    w,
                    h,
                    text,
                    color,
                    scale,
                } => Annotation::Callout {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    text: text.clone(),
                    color: *color,
                    scale: ((*scale as f32) * sc).round().max(1.0) as u32,
                },
                Annotation::ImageStamp {
                    x,
                    y,
                    w,
                    h,
                    image,
                    crisp,
                } => Annotation::ImageStamp {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    image: image.clone(),
                    crisp: *crisp,
                },
                Annotation::StepBadge {
                    x,
                    y,
                    number,
                    color,
                    radius,
                } => Annotation::StepBadge {
                    x: x * sc,
                    y: y * sc,
                    number: *number,
                    color: *color,
                    radius: (*radius * sc).max(8.0),
                },
                Annotation::Spotlight { x, y, w, h } => Annotation::Spotlight {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                },
                Annotation::Ellipse {
                    x,
                    y,
                    w,
                    h,
                    color,
                    thickness,
                    filled,
                } => Annotation::Ellipse {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
                    filled: *filled,
                },
                Annotation::Magnify {
                    cx,
                    cy,
                    radius,
                    zoom,
                } => Annotation::Magnify {
                    cx: cx * sc,
                    cy: cy * sc,
                    radius: (*radius * sc).max(12.0),
                    zoom: *zoom,
                },
                Annotation::Blur {
                    x,
                    y,
                    w,
                    h,
                    block_size,
                    label,
                } => Annotation::Blur {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    block_size: ((*block_size as f32) * sc).round().max(4.0) as u32,
                    label: label.clone(),
                },
                Annotation::Pixelate {
                    x,
                    y,
                    w,
                    h,
                    block_size,
                } => Annotation::Pixelate {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    block_size: ((*block_size as f32) * sc).round().max(4.0) as u32,
                },
                Annotation::SmartErase {
                    x,
                    y,
                    w,
                    h,
                    fill_color,
                } => Annotation::SmartErase {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    fill_color: *fill_color,
                },
            })
            .collect();

        if let Some(ref drag) = self.drag_shape {
            if let Some(preview_ann) = self.build_annotation_from_drag(drag) {
                list.push(match preview_ann {
                    Annotation::Arrow {
                        x1,
                        y1,
                        x2,
                        y2,
                        color,
                        thickness,
                    } => Annotation::Arrow {
                        x1: x1 * sc,
                        y1: y1 * sc,
                        x2: x2 * sc,
                        y2: y2 * sc,
                        color,
                        thickness: (thickness * sc).max(1.5),
                    },
                    Annotation::Line {
                        x1,
                        y1,
                        x2,
                        y2,
                        color,
                        thickness,
                    } => Annotation::Line {
                        x1: x1 * sc,
                        y1: y1 * sc,
                        x2: x2 * sc,
                        y2: y2 * sc,
                        color,
                        thickness: (thickness * sc).max(1.5),
                    },
                    Annotation::Rect {
                        x,
                        y,
                        w,
                        h,
                        color,
                        thickness,
                        filled,
                    } => Annotation::Rect {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        color,
                        thickness: (thickness * sc).max(1.5),
                        filled,
                    },
                    Annotation::Spotlight { x, y, w, h } => Annotation::Spotlight {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                    },
                    Annotation::Ellipse {
                        x,
                        y,
                        w,
                        h,
                        color,
                        thickness,
                        filled,
                    } => Annotation::Ellipse {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        color,
                        thickness: (thickness * sc).max(1.5),
                        filled,
                    },
                    Annotation::Magnify {
                        cx,
                        cy,
                        radius,
                        zoom,
                    } => Annotation::Magnify {
                        cx: cx * sc,
                        cy: cy * sc,
                        radius: (radius * sc).max(12.0),
                        zoom,
                    },
                    Annotation::Blur {
                        x,
                        y,
                        w,
                        h,
                        block_size,
                        label,
                    } => Annotation::Blur {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        block_size: ((block_size as f32) * sc).round().max(4.0) as u32,
                        label,
                    },
                    Annotation::Pixelate {
                        x,
                        y,
                        w,
                        h,
                        block_size,
                    } => Annotation::Pixelate {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        block_size: ((block_size as f32) * sc).round().max(4.0) as u32,
                    },
                    Annotation::SmartErase {
                        x,
                        y,
                        w,
                        h,
                        fill_color,
                    } => Annotation::SmartErase {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        fill_color,
                    },
                    other => other,
                });
            }
        }
        if self.freehand_points.len() >= 2 {
            let scaled_pts: Vec<(f32, f32)> = self
                .freehand_points
                .iter()
                .map(|&(px, py)| (px * sc, py * sc))
                .collect();
            if self.tool == StudioTool::Highlight {
                list.push(Annotation::Highlight {
                    points: scaled_pts,
                    color: self.active_color,
                    thickness: (16.0 * self.stroke_preset.multiplier() * self.stroke_scale() * sc)
                        .max(6.0),
                });
            } else {
                list.push(Annotation::Pen {
                    points: scaled_pts,
                    color: self.active_color,
                    thickness: (3.8 * self.stroke_preset.multiplier() * self.stroke_scale() * sc)
                        .max(1.5),
                });
            }
        }
        if let Some(ref pending) = self.pending_text {
            let txt = if pending.buffer.is_empty() {
                "TYPE...".to_owned()
            } else {
                pending.buffer.clone()
            };
            if pending.is_callout {
                list.push(Annotation::Callout {
                    x: pending.x * sc,
                    y: pending.y * sc,
                    w: pending.callout_w * sc,
                    h: pending.callout_h * sc,
                    text: txt,
                    color: self.active_color,
                    scale: ((pending.scale as f32) * sc).round().max(1.0) as u32,
                });
                let (bx, by, bw, bh) = (pending.x, pending.y, pending.callout_w, pending.callout_h);
                let left = (bx - 6.0) * sc;
                let right = (bx + bw + 6.0) * sc;
                let top = (by - 6.0) * sc;
                let bottom = (by + bh + 6.0) * sc;
                list.push(Annotation::Rect {
                    x: left,
                    y: top,
                    w: right - left,
                    h: bottom - top,
                    color: [56, 189, 248, 220],
                    thickness: 1.5,
                    filled: false,
                });
                for (hx, hy) in [(left, top), (right, top), (left, bottom), (right, bottom)] {
                    list.push(Annotation::Rect {
                        x: hx - 5.0,
                        y: hy - 5.0,
                        w: 10.0,
                        h: 10.0,
                        color: [56, 189, 248, 255],
                        thickness: 2.5,
                        filled: false,
                    });
                }
            } else {
                let source_ann = Annotation::Text {
                    x: pending.x,
                    y: pending.y,
                    text: txt.clone(),
                    color: self.active_color,
                    scale: pending.scale,
                    max_width: pending.max_width,
                };
                let (bx, by, bw, bh) = source_ann.bounding_box();
                list.push(Annotation::Text {
                    x: pending.x * sc,
                    y: pending.y * sc,
                    text: txt,
                    color: self.active_color,
                    scale: ((pending.scale as f32) * sc).round().max(1.0) as u32,
                    max_width: pending.max_width.map(|mw| mw * sc),
                });
                push_text_selection_handles(&mut list, bx, by, bw, bh, sc);
            }
        }
        if let Some(sel_idx) = self.selected_annotation {
            if let Some(ann) = self.history.items().get(sel_idx) {
                let (bx, by, bw, bh) = ann.bounding_box();
                match ann {
                    Annotation::Text { .. } => {
                        push_text_selection_handles(&mut list, bx, by, bw, bh, sc);
                    }
                    Annotation::Arrow { x1, y1, x2, y2, .. }
                    | Annotation::Line { x1, y1, x2, y2, .. } => {
                        list.push(Annotation::Rect {
                            x: (bx - 6.0) * sc,
                            y: (by - 6.0) * sc,
                            w: (bw + 12.0) * sc,
                            h: (bh + 12.0) * sc,
                            color: [56, 189, 248, 220],
                            thickness: 1.5,
                            filled: false,
                        });
                        for (hx, hy) in [(*x1, *y1), (*x2, *y2)] {
                            list.push(Annotation::Rect {
                                x: hx * sc - 5.0,
                                y: hy * sc - 5.0,
                                w: 10.0,
                                h: 10.0,
                                color: [56, 189, 248, 255],
                                thickness: 2.5,
                                filled: false,
                            });
                        }
                    }
                    other if other.is_box_resizable() => {
                        list.push(Annotation::Rect {
                            x: (bx - 6.0) * sc,
                            y: (by - 6.0) * sc,
                            w: (bw + 12.0) * sc,
                            h: (bh + 12.0) * sc,
                            color: [56, 189, 248, 220],
                            thickness: 1.5,
                            filled: false,
                        });
                        for (hx, hy) in [
                            (bx, by),
                            (bx + bw, by),
                            (bx, by + bh),
                            (bx + bw, by + bh),
                        ] {
                            list.push(Annotation::Rect {
                                x: hx * sc - 5.0,
                                y: hy * sc - 5.0,
                                w: 10.0,
                                h: 10.0,
                                color: [56, 189, 248, 255],
                                thickness: 2.5,
                                filled: false,
                            });
                        }
                    }
                    _ => {
                        list.push(Annotation::Rect {
                            x: (bx - 6.0) * sc,
                            y: (by - 6.0) * sc,
                            w: (bw + 12.0) * sc,
                            h: (bh + 12.0) * sc,
                            color: [56, 189, 248, 220],
                            thickness: 1.5,
                            filled: false,
                        });
                    }
                }
            }
        }
        list
    }

    /// Defers the preview rebuild to the next render so a burst of mouse-move events between two
    /// frames costs one rebuild instead of one per event.
    fn mark_preview_dirty(&mut self) {
        self.preview_dirty = true;
    }

    fn rebuild_preview(&mut self, window: Option<&mut Window>) {
        self.preview_dirty = false;
        let preview_settings = self.scaled_settings_for_preview();
        let preview_anns = self.scaled_annotations_for_preview();
        let rendered = render_beautified_cached(
            &self.preview_source,
            &preview_settings,
            &preview_anns,
            &mut self.bg_cache,
        );
        let new_image = rgba_to_render_image(&rendered);
        let old = std::mem::replace(&mut self.preview_image, new_image);
        if let Some(window) = window {
            if old.frame_count() > 0 {
                let _ = window.drop_image(old);
            }
        }
    }

    fn render_full_output(&self) -> RgbaImage {
        render_beautified(&self.full_source, &self.settings, self.history.items())
    }

    fn stroke_scale(&self) -> f32 {
        (self.full_source.width().max(self.full_source.height()) as f32 / 800.0).clamp(1.0, 2.5)
    }

    fn window_pos_to_source(&self, pos: Point<Pixels>, window: &Window) -> Option<(f32, f32)> {
        let preview_settings = self.scaled_settings_for_preview();
        let chrome_h = window_chrome_height(self.preview_source.height(), &preview_settings);
        let mut preview_layout = compute_canvas_layout(
            self.preview_source.width(),
            self.preview_source.height() + chrome_h,
            &preview_settings,
        );
        if chrome_h > 0 {
            let total_framed_h = (self.preview_source.height() + chrome_h).max(1) as f32;
            let scaled_chrome = ((chrome_h as f32 / total_framed_h) * preview_layout.card_h as f32)
                .round() as u32;
            preview_layout.card_y += scaled_chrome;
            preview_layout.card_h = preview_layout.card_h.saturating_sub(scaled_chrome).max(1);
        }

        let mx = f32::from(pos.x);
        let my = f32::from(pos.y);

        if let Some(rendered) = self.canvas_img_bounds.get() {
            let disp_x = f32::from(rendered.origin.x);
            let disp_y = f32::from(rendered.origin.y);
            let disp_w = f32::from(rendered.size.width).max(1.0);
            let disp_h = f32::from(rendered.size.height).max(1.0);

            let canvas_x = ((mx - disp_x) / disp_w) * preview_layout.canvas_w.max(1) as f32;
            let canvas_y = ((my - disp_y) / disp_h) * preview_layout.canvas_h.max(1) as f32;

            let full_w = self.full_source.width();
            let full_h = self.full_source.height();
            let sx = ((canvas_x - preview_layout.card_x as f32) / preview_layout.card_w.max(1) as f32)
                * full_w as f32;
            let sy = ((canvas_y - preview_layout.card_y as f32) / preview_layout.card_h.max(1) as f32)
                * full_h as f32;

            if sx < -24.0 || sy < -24.0 || sx > full_w as f32 + 24.0 || sy > full_h as f32 + 24.0
            {
                return None;
            }
            return Some((sx.clamp(0.0, full_w as f32), sy.clamp(0.0, full_h as f32)));
        }

        let vp = window.viewport_size();
        let win_w = f32::from(vp.width);
        let win_h = f32::from(vp.height);

        map_canvas_point_to_source(
            mx,
            my,
            CANVAS_PAD,
            CANVAS_PAD,
            (win_w - CANVAS_PAD * 2.0).max(1.0),
            (win_h - CANVAS_PAD * 2.0).max(1.0),
            &preview_layout,
            self.full_source.width(),
            self.full_source.height(),
        )
    }

    fn on_canvas_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.modifiers.control {
            return;
        }
        let delta_y = match event.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y),
        };
        if delta_y.abs() <= f32::EPSILON {
            return;
        }
        let factor = if delta_y > 0.0 { 1.12 } else { 1.0 / 1.12 };
        self.canvas_zoom = (self.canvas_zoom * factor).clamp(0.5, 4.0);
        cx.notify();
    }

    fn build_annotation_from_drag(&self, drag: &DragShape) -> Option<Annotation> {
        let min_x = drag.start_x.min(drag.curr_x);
        let min_y = drag.start_y.min(drag.curr_y);
        let w = (drag.curr_x - drag.start_x).abs();
        let h = (drag.curr_y - drag.start_y).abs();
        let thick_mult = self.stroke_preset.multiplier();

        match self.tool {
            StudioTool::Arrow => {
                if ((drag.curr_x - drag.start_x).powi(2) + (drag.curr_y - drag.start_y).powi(2))
                    .sqrt()
                    < 6.0
                {
                    return None;
                }
                Some(Annotation::Arrow {
                    x1: drag.start_x,
                    y1: drag.start_y,
                    x2: drag.curr_x,
                    y2: drag.curr_y,
                    color: self.active_color,
                    thickness: 4.5 * thick_mult * self.stroke_scale(),
                })
            }
            StudioTool::Line => {
                if ((drag.curr_x - drag.start_x).powi(2) + (drag.curr_y - drag.start_y).powi(2))
                    .sqrt()
                    < 4.0
                {
                    return None;
                }
                Some(Annotation::Line {
                    x1: drag.start_x,
                    y1: drag.start_y,
                    x2: drag.curr_x,
                    y2: drag.curr_y,
                    color: self.active_color,
                    thickness: 4.0 * thick_mult * self.stroke_scale(),
                })
            }
            StudioTool::Rect => {
                if w < 4.0 || h < 4.0 {
                    return None;
                }
                Some(Annotation::Rect {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    color: self.active_color,
                    thickness: 3.5 * thick_mult * self.stroke_scale(),
                    filled: self.shape_filled,
                })
            }
            StudioTool::Ellipse => {
                if w < 4.0 || h < 4.0 {
                    return None;
                }
                Some(Annotation::Ellipse {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    color: self.active_color,
                    thickness: 3.5 * thick_mult * self.stroke_scale(),
                    filled: self.shape_filled,
                })
            }
            StudioTool::Crop => {
                if w < 8.0 || h < 8.0 {
                    return None;
                }
                Some(Annotation::Rect {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    color: [52, 211, 153, 240],
                    thickness: 2.0,
                    filled: false,
                })
            }
            StudioTool::Spotlight => {
                if w < 6.0 || h < 6.0 {
                    return None;
                }
                Some(Annotation::Spotlight {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                })
            }
            StudioTool::Magnify => {
                let r = w.hypot(h).max(20.0);
                Some(Annotation::Magnify {
                    cx: drag.start_x,
                    cy: drag.start_y,
                    radius: r,
                    zoom: 2.0,
                })
            }
            StudioTool::Blur => {
                if w < 6.0 || h < 6.0 {
                    return None;
                }
                Some(Annotation::Blur {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    block_size: 14,
                    label: None,
                })
            }
            StudioTool::Pixelate => {
                if w < 6.0 || h < 6.0 {
                    return None;
                }
                Some(Annotation::Pixelate {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    block_size: (12.0 * self.stroke_scale()).round() as u32,
                })
            }
            StudioTool::SmartErase => {
                if w < 4.0 || h < 4.0 {
                    return None;
                }
                let fill_color =
                    crate::annotate::sample_perimeter_color(&self.full_source, min_x, min_y, w, h);
                Some(Annotation::SmartErase {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    fill_color,
                })
            }
            StudioTool::Text | StudioTool::Callout => {
                if w < 8.0 || h < 8.0 {
                    return None;
                }
                Some(Annotation::Rect {
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                    color: [56, 189, 248, 220],
                    thickness: 2.0,
                    filled: false,
                })
            }
            StudioTool::Select | StudioTool::Step | StudioTool::Pen | StudioTool::Highlight => None,
        }
    }

    fn apply_stroke_preset(&mut self, preset: StrokePreset, window: &mut Window) {
        self.stroke_preset = preset;
        let mult = preset.multiplier();
        let scale = self.stroke_scale();
        if let Some(sel_idx) = self.selected_annotation {
            let base = match self.history.items().get(sel_idx) {
                Some(Annotation::Arrow { .. }) => Some(4.5 * mult * scale),
                Some(Annotation::Line { .. }) => Some(4.0 * mult * scale),
                Some(Annotation::Rect { .. }) | Some(Annotation::Ellipse { .. }) => {
                    Some(3.5 * mult * scale)
                }
                Some(Annotation::Pen { .. }) => Some(3.8 * mult * scale),
                Some(Annotation::Highlight { .. }) => Some(16.0 * mult * scale),
                _ => None,
            };
            if let Some(new_thick) = base {
                self.history.save_undo_snapshot();
                if let Some(ann) = self.history.get_mut(sel_idx) {
                    ann.set_thickness(new_thick);
                }
                self.rebuild_preview(Some(window));
            }
        }
    }

    fn apply_crop(&mut self, x: f32, y: f32, w: f32, h: f32, window: &mut Window) {
        let src_w = self.full_source.width();
        let src_h = self.full_source.height();
        let rx = (x.floor().max(0.0) as u32).min(src_w.saturating_sub(24));
        let ry = (y.floor().max(0.0) as u32).min(src_h.saturating_sub(24));
        let rw = (w.round() as u32).max(24).min(src_w - rx);
        let rh = (h.round() as u32).max(24).min(src_h - ry);
        self.full_source = image::imageops::crop_imm(&self.full_source, rx, ry, rw, rh).to_image();
        let (ps, pscale) = Self::compute_preview(&self.full_source);
        self.preview_source = ps;
        self.bg_cache = None;
        self.preview_scale = pscale;
        if rx > 0 || ry > 0 {
            self.history.save_undo_snapshot();
            for i in 0..self.history.items().len() {
                if let Some(ann) = self.history.get_mut(i) {
                    ann.translate(-(rx as f32), -(ry as f32));
                }
            }
        }
        self.is_cropped = true;
        self.selected_annotation = None;
        self.tool = StudioTool::Select;
        self.toast = Some(format!("Cropped to {}x{}", rw, rh));
        self.rebuild_preview(Some(window));
    }

    fn reset_crop(&mut self, window: &mut Window) {
        self.full_source = self.original_source.clone();
        let (ps, pscale) = Self::compute_preview(&self.full_source);
        self.preview_source = ps;
        self.bg_cache = None;
        self.preview_scale = pscale;
        self.is_cropped = false;
        self.toast = Some("Restored original uncropped image".into());
        self.rebuild_preview(Some(window));
    }

    fn run_auto_redact_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match ocr::recognize_image(&self.full_source) {
            Ok(out) => {
                let secrets = ocr::detect_secret_boxes(&out.words);
                if secrets.is_empty() {
                    self.toast = Some("No emails, tokens, IPs, or user paths detected".into());
                } else {
                    let count = secrets.len();
                    let (anns, msg) = match self.tool {
                        StudioTool::Pixelate => {
                            let bs = (12.0 * self.stroke_scale()).round() as u32;
                            let anns = secrets
                                .into_iter()
                                .map(|m| Annotation::Pixelate {
                                    x: m.x,
                                    y: m.y,
                                    w: m.w,
                                    h: m.h,
                                    block_size: bs,
                                })
                                .collect();
                            (anns, format!("Auto-pixelated {count} secret(s)"))
                        }
                        StudioTool::SmartErase => {
                            let anns = secrets
                                .into_iter()
                                .map(|m| {
                                    let fill_color = crate::annotate::sample_perimeter_color(
                                        &self.full_source,
                                        m.x,
                                        m.y,
                                        m.w,
                                        m.h,
                                    );
                                    Annotation::SmartErase {
                                        x: m.x,
                                        y: m.y,
                                        w: m.w,
                                        h: m.h,
                                        fill_color,
                                    }
                                })
                                .collect();
                            (anns, format!("Auto-erased {count} secret(s)"))
                        }
                        _ => {
                            let anns = secrets
                                .into_iter()
                                .map(|m| Annotation::Blur {
                                    x: m.x,
                                    y: m.y,
                                    w: m.w,
                                    h: m.h,
                                    block_size: 12,
                                    label: Some(m.kind.to_owned()),
                                })
                                .collect();
                            (anns, format!("Auto-blurred {count} secret(s)"))
                        }
                    };
                    self.history.push_many(anns);
                    self.toast = Some(msg);
                    self.rebuild_preview(Some(window));
                }
            }
            Err(err) => {
                self.toast = Some(format!("OCR failed: {err}"));
            }
        }
        cx.notify();
    }

    fn run_ocr_copy(&mut self, cx: &mut Context<Self>) {
        match ocr::recognize_image(&self.full_source) {
            Ok(out) if out.full_text.trim().is_empty() => {
                self.toast = Some("No text detected in screenshot".into());
            }
            Ok(out) => match copy_text_to_clipboard(&out.full_text) {
                Ok(()) => {
                    self.toast = Some(format!("Pulled {} words to clipboard", out.words.len()));
                }
                Err(err) => self.toast = Some(format!("Clipboard failed: {err}")),
            },
            Err(err) => self.toast = Some(format!("Pull Text failed: {err}")),
        }
        cx.notify();
    }

    fn commit_pending_text(&mut self, window: Option<&mut Window>) {
        self.pending_text_drag = None;
        if let Some(pending) = self.pending_text.take() {
            if !pending.buffer.trim().is_empty() {
                let ann = if pending.is_callout {
                    Annotation::Callout {
                        x: pending.x,
                        y: pending.y,
                        w: pending.callout_w,
                        h: pending.callout_h,
                        text: pending.buffer,
                        color: self.active_color,
                        scale: pending.scale,
                    }
                } else {
                    Annotation::Text {
                        x: pending.x,
                        y: pending.y,
                        text: pending.buffer,
                        color: self.active_color,
                        scale: pending.scale,
                        max_width: pending.max_width,
                    }
                };
                self.history.push(ann);
                self.selected_annotation = self.history.items().len().checked_sub(1);
            }
            self.rebuild_preview(window);
        }
    }

    fn paste_clipboard_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match capture::read_image_from_clipboard() {
            Ok(img) => {
                let sw = self.full_source.width().max(1) as f32;
                let sh = self.full_source.height().max(1) as f32;
                let iw = img.width().max(1) as f32;
                let ih = img.height().max(1) as f32;
                let fit = ((sw * 0.45) / iw).min((sh * 0.45) / ih).min(1.0);
                let w = (iw * fit).max(24.0);
                let h = (ih * fit).max(24.0);
                let x = (sw - w) * 0.5;
                let y = (sh - h) * 0.5;
                self.history.push(Annotation::ImageStamp {
                    x,
                    y,
                    w,
                    h,
                    image: img,
                    crisp: false,
                });
                self.tool = StudioTool::Select;
                self.selected_annotation = self.history.items().len().checked_sub(1);
                self.toast = Some("Pasted image — drag to move, corners to resize".into());
                self.rebuild_preview(Some(window));
            }
            Err(err) => {
                self.toast = Some(format!("Paste failed: {err}"));
            }
        }
        cx.notify();
    }

    fn qr_selection_range(&self) -> Option<(usize, usize)> {
        let len = self.qr_input_buf.len();
        let cur = self.qr_cursor.min(len);
        let anc = self.qr_sel_anchor?.min(len);
        if anc == cur {
            None
        } else {
            Some((anc.min(cur), anc.max(cur)))
        }
    }

    fn qr_delete_selection(&mut self) -> bool {
        if let Some((start, end)) = self.qr_selection_range() {
            self.qr_input_buf.replace_range(start..end, "");
            self.qr_cursor = start;
            self.qr_sel_anchor = None;
            true
        } else {
            false
        }
    }

    fn qr_insert_str(&mut self, s: &str) {
        self.qr_delete_selection();
        let avail = 200usize.saturating_sub(self.qr_input_buf.len());
        if avail == 0 {
            return;
        }
        let mut clipped = String::new();
        for ch in s.chars() {
            if clipped.len() + ch.len_utf8() > avail {
                break;
            }
            clipped.push(ch);
        }
        let pos = self.qr_cursor.min(self.qr_input_buf.len());
        self.qr_input_buf.insert_str(pos, &clipped);
        self.qr_cursor = pos + clipped.len();
        self.qr_sel_anchor = None;
    }

    fn qr_index_for_mouse_x(&self, mouse_x: Pixels, window: &Window) -> usize {
        if self.qr_input_buf.is_empty() {
            return 0;
        }
        let Some(bounds) = self.qr_input_bounds.get() else {
            return self.qr_input_buf.len();
        };
        let rel_x = (f32::from(mouse_x) - f32::from(bounds.origin.x) + self.qr_scroll_x.get())
            .max(0.0);
        let run = gpui::TextRun {
            len: self.qr_input_buf.len(),
            font: window.text_style().font(),
            color: self.palette.text_primary.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(
            self.qr_input_buf.clone().into(),
            px(12.0),
            &[run],
            None,
        );
        shaped.closest_index_for_x(px(rel_x)).min(self.qr_input_buf.len())
    }

    fn stamp_qr_on_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let txt = self.qr_input_buf.trim().to_owned();
        if txt.is_empty() {
            self.toast = Some("Enter text or URL for QR code".into());
            cx.notify();
            return;
        }
        match crate::qr::render_qr_rgba(&txt, 6, 2, [15, 23, 42, 255], [255, 255, 255, 255]) {
            Ok(qr_img) => {
                let sw = self.full_source.width().max(1) as f32;
                let sh = self.full_source.height().max(1) as f32;
                let target = (sw.min(sh) * 0.34).clamp(96.0, 260.0);
                let x = (sw - target) * 0.5;
                let y = (sh - target) * 0.5;
                self.history.push(Annotation::ImageStamp {
                    x,
                    y,
                    w: target,
                    h: target,
                    image: qr_img,
                    crisp: true,
                });
                self.qr_open = false;
                self.qr_input_active = false;
                self.tool = StudioTool::Select;
                self.selected_annotation = self.history.items().len().checked_sub(1);
                self.toast = Some("QR code stamped — drag to move, corners to resize".into());
                self.rebuild_preview(Some(window));
            }
            Err(err) => {
                self.toast = Some(format!("QR failed: {err}"));
            }
        }
        cx.notify();
    }

    fn copy_qr_to_clipboard(&mut self, cx: &mut Context<Self>) {
        let txt = self.qr_input_buf.trim().to_owned();
        if txt.is_empty() {
            self.toast = Some("Enter text or URL for QR code".into());
            cx.notify();
            return;
        }
        match crate::qr::render_qr_rgba(&txt, 8, 2, [15, 23, 42, 255], [255, 255, 255, 255])
            .and_then(|img| copy_image_to_clipboard(&img))
        {
            Ok(()) => {
                self.qr_open = false;
                self.qr_input_active = false;
                self.toast = Some("QR code copied to clipboard".into());
            }
            Err(err) => self.toast = Some(format!("QR copy failed: {err}")),
        }
        cx.notify();
    }

    fn pin_qr_window(&mut self, cx: &mut Context<Self>) {
        let txt = self.qr_input_buf.trim().to_owned();
        if txt.is_empty() {
            self.toast = Some("Enter text or URL for QR code".into());
            cx.notify();
            return;
        }
        match crate::qr::render_qr_rgba(&txt, 8, 2, [15, 23, 42, 255], [255, 255, 255, 255]) {
            Ok(img) => {
                let cfg = self.config.clone();
                self.qr_open = false;
                self.qr_input_active = false;
                App::defer(cx, move |cx| {
                    let _ = PinWindow::open(img, None, cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("QR pin failed: {err}"));
            }
        }
        cx.notify();
    }

    fn adjust_text_scale(&mut self, delta: i32, window: &mut Window) {
        let next = (self.text_scale as i32 + delta).clamp(1, 6) as u32;
        self.text_scale = next;
        if let Some(ref mut pending) = self.pending_text {
            pending.scale = next;
            self.rebuild_preview(Some(window));
            return;
        }
        if let Some(sel_idx) = self.selected_annotation {
            if matches!(self.history.items().get(sel_idx), Some(Annotation::Text { .. })) {
                self.history.save_undo_snapshot();
                if let Some(Annotation::Text { ref mut scale, .. }) = self.history.get_mut(sel_idx)
                {
                    *scale = next;
                }
                self.rebuild_preview(Some(window));
            }
        }
    }

    fn adjust_text_width(&mut self, next_width: Option<f32>, window: &mut Window) {
        let max_w = (self.full_source.width() as f32).max(1600.0);
        let clamped = next_width.map(|w| w.clamp(60.0, max_w));
        self.text_box_width = clamped;
        if let Some(ref mut pending) = self.pending_text {
            pending.max_width = clamped;
            self.rebuild_preview(Some(window));
            return;
        }
        if let Some(sel_idx) = self.selected_annotation {
            if matches!(self.history.items().get(sel_idx), Some(Annotation::Text { .. })) {
                self.history.save_undo_snapshot();
                if let Some(Annotation::Text {
                    ref mut max_width, ..
                }) = self.history.get_mut(sel_idx)
                {
                    *max_width = clamped;
                }
                self.rebuild_preview(Some(window));
            }
        }
    }

    fn export_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_text(Some(window));
        let out = self.render_full_output();
        match copy_image_to_clipboard(&out) {
            Ok(()) => {
                let cfg = self.config.clone();
                self.close_studio(window);
                App::defer(cx, move |cx| {
                    let _ = CornerStack::push(out, None, cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("Copy failed: {err}"));
                cx.notify();
            }
        }
    }

    fn export_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_text(Some(window));
        let out = self.render_full_output();
        let cfg = self.config.clone();
        let save_dir = cfg.save_dir.clone();
        let format = self.export_format;
        let window_handle = Window::window_handle(window);
        cx.spawn(async move |this, cx| {
            let chosen = cx
                .background_executor()
                .spawn(async move { prompt_save_image_path_sta(save_dir, format) })
                .await;
            let Some(chosen) = chosen else {
                return;
            };
            if cfg.auto_copy {
                let _ = copy_image_to_clipboard(&out);
            }
            match save_image_to_path(&out, &chosen) {
                Ok(path) => {
                    let cfg_for_stack = cfg.clone();
                    let _ = window_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |view, _| {
                            view.close_studio(window);
                        });
                    });
                    let _ = cx.update(|cx| {
                        let _ = CornerStack::push(out, Some(path), cfg_for_stack, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |view, cx| {
                        view.toast = Some(format!("Save failed: {err}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn export_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_text(Some(window));
        let out = self.render_full_output();
        let cfg = self.config.clone();
        self.close_studio(window);
        App::defer(cx, move |cx| {
            let _ = PinWindow::open(out, None, cfg, cx);
        });
    }

    fn push_recent_color(&mut self, rgba: [u8; 4]) {
        self.recent_colors.retain(|c| *c != rgba);
        self.recent_colors.insert(0, rgba);
        self.recent_colors.truncate(6);
    }

    fn sync_wheel_from_rgba(&mut self, rgba: [u8; 4], mut window: Option<&mut Window>) {
        let (h, s, v) = rgb_to_hsv(rgba[0], rgba[1], rgba[2]);
        self.color_wheel_hue = h;
        self.color_wheel_sat = s;
        self.color_wheel_val = v;
        self.hex_input_buf = format!("#{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2]);
        let wheel_v = v.max(0.08);
        let old_wheel = std::mem::replace(
            &mut self.color_wheel_image,
            build_color_wheel_image(COLOR_WHEEL_SIZE, wheel_v),
        );
        let old_bar = std::mem::replace(
            &mut self.brightness_bar_image,
            build_brightness_bar_image(COLOR_WHEEL_SIZE, 14, h, s),
        );
        if let Some(ref mut w) = window {
            if old_wheel.frame_count() > 0 {
                let _ = w.drop_image(old_wheel);
            }
            if old_bar.frame_count() > 0 {
                let _ = w.drop_image(old_bar);
            }
        }
    }

    fn apply_active_color(&mut self, rgba: [u8; 4], window: &mut Window) {
        self.active_color = rgba;
        self.hex_input_buf = format!("#{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2]);
        self.push_recent_color(rgba);
        let mut changed = self.pending_text.is_some();
        if let Some(sel_idx) = self.selected_annotation {
            if self.history.items().get(sel_idx).is_some() {
                self.history.save_undo_snapshot();
                if let Some(ann) = self.history.get_mut(sel_idx) {
                    if ann.set_color(rgba) {
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.rebuild_preview(Some(window));
        }
    }

    fn pick_wheel_color_at(&mut self, pos: Point<Pixels>, window: &mut Window) {
        let Some(bounds) = self.color_wheel_bounds.get() else {
            return;
        };
        let bw = f32::from(bounds.size.width).max(1.0);
        let bh = f32::from(bounds.size.height).max(1.0);
        let cx = f32::from(bounds.origin.x) + bw * 0.5;
        let cy = f32::from(bounds.origin.y) + bh * 0.5;
        let r = bw.min(bh) * 0.5;
        let dx = f32::from(pos.x) - cx;
        let dy = f32::from(pos.y) - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        let sat = (dist / r).clamp(0.0, 1.0);
        let hue = dy.atan2(dx).to_degrees().rem_euclid(360.0);
        self.color_wheel_hue = hue;
        self.color_wheel_sat = sat;
        let old_bar = std::mem::replace(
            &mut self.brightness_bar_image,
            build_brightness_bar_image(COLOR_WHEEL_SIZE, 14, hue, sat),
        );
        if old_bar.frame_count() > 0 {
            let _ = window.drop_image(old_bar);
        }
        let rgb = hsv_to_rgb(hue, sat, self.color_wheel_val);
        self.apply_active_color([rgb[0], rgb[1], rgb[2], 255], window);
    }

    fn pick_brightness_at(&mut self, pos: Point<Pixels>, window: &mut Window) {
        let Some(bounds) = self.brightness_bar_bounds.get() else {
            return;
        };
        let bw = f32::from(bounds.size.width).max(1.0);
        let val = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / bw).clamp(0.0, 1.0);
        self.color_wheel_val = val;
        let old_wheel = std::mem::replace(
            &mut self.color_wheel_image,
            build_color_wheel_image(COLOR_WHEEL_SIZE, val.max(0.08)),
        );
        if old_wheel.frame_count() > 0 {
            let _ = window.drop_image(old_wheel);
        }
        let rgb = hsv_to_rgb(self.color_wheel_hue, self.color_wheel_sat, val);
        self.apply_active_color([rgb[0], rgb[1], rgb[2], 255], window);
    }

    fn close_studio(&self, window: &mut Window) {
        win_window::release_mouse_capture();
        if self.preview_image.frame_count() > 0 {
            let _ = window.drop_image(self.preview_image.clone());
        }
        if self.color_wheel_image.frame_count() > 0 {
            let _ = window.drop_image(self.color_wheel_image.clone());
        }
        if self.brightness_bar_image.frame_count() > 0 {
            let _ = window.drop_image(self.brightness_bar_image.clone());
        }
        if let Ok(raw) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                win_window::uninstall_settingchange_guard(HWND(win32.hwnd.get() as *mut _));
            }
        }
        let wid = Window::window_handle(window).window_id();
        active_studios()
            .lock()
            .expect("studio lock")
            .retain(|h| h.window_id() != wid);
        window.remove_window();
        crate::system::trim_working_set();
    }

    fn on_canvas_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if self.color_picker_open {
            self.color_picker_open = false;
            self.hex_input_active = false;
            self.color_wheel_dragging = false;
            self.brightness_dragging = false;
        }
        if self.qr_open {
            self.qr_open = false;
            self.qr_input_active = false;
            self.qr_selecting = false;
        }
        if event.button == MouseButton::Middle || (event.button == MouseButton::Left && self.space_held) {
            self.pan_drag = Some((f32::from(event.position.x), f32::from(event.position.y)));
            cx.notify();
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        if self.eyedropper_active {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                let px_x = (sx.round() as u32).min(self.full_source.width().saturating_sub(1));
                let px_y = (sy.round() as u32).min(self.full_source.height().saturating_sub(1));
                let p = self.full_source.get_pixel(px_x, px_y).0;
                let rgba = [p[0], p[1], p[2], 255];
                self.apply_active_color(rgba, window);
                self.sync_wheel_from_rgba(rgba, Some(window));
                self.eyedropper_active = false;
                self.toast = Some(format!("Picked #{:02X}{:02X}{:02X}", p[0], p[1], p[2]));
                cx.notify();
            }
            return;
        }
        if let Ok(raw) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                win_window::capture_mouse(HWND(win32.hwnd.get() as *mut _));
            }
        }
        let Some((sx, sy)) = self.window_pos_to_source(event.position, window) else {
            return;
        };

        // Allow dragging or resizing the active text/callout box while typing.
        if let Some(ref pending) = self.pending_text {
            let handle_tol = 20.0 * self.stroke_scale();
            if pending.is_callout {
                let (bx, by, bw, bh) = (pending.x, pending.y, pending.callout_w, pending.callout_h);
                let corners = [
                    (bx - 6.0, by - 6.0, bx + bw, by + bh),
                    (bx + bw + 6.0, by - 6.0, bx, by + bh),
                    (bx - 6.0, by + bh + 6.0, bx + bw, by),
                    (bx + bw + 6.0, by + bh + 6.0, bx, by),
                ];
                let corner_hit = corners
                    .into_iter()
                    .map(|(hx, hy, ax, ay)| {
                        (((sx - hx).powi(2) + (sy - hy).powi(2)).sqrt(), ax, ay)
                    })
                    .filter(|(d, _, _)| *d <= handle_tol)
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((_, anchor_x, anchor_y)) = corner_hit {
                    self.pending_text_drag = Some(PendingTextDrag::CalloutResize {
                        anchor_x,
                        anchor_y,
                    });
                    cx.notify();
                    return;
                }
                if sx >= bx - 10.0 && sx <= bx + bw + 10.0 && sy >= by - 10.0 && sy <= by + bh + 10.0 {
                    self.pending_text_drag = Some(PendingTextDrag::Move {
                        last_x: sx,
                        last_y: sy,
                    });
                    cx.notify();
                    return;
                }
            } else {
                let txt = if pending.buffer.is_empty() {
                    "TYPE...".to_owned()
                } else {
                    pending.buffer.clone()
                };
                let (bx, by, bw, bh) = Annotation::Text {
                    x: pending.x,
                    y: pending.y,
                    text: txt,
                    color: self.active_color,
                    scale: pending.scale,
                    max_width: pending.max_width,
                }
                .bounding_box();
                if let Some(handle) = hit_test_text_handle(sx, sy, bx, by, bw, bh, handle_tol) {
                    self.pending_text_drag = Some(PendingTextDrag::Resize(ResizeTextState {
                        handle,
                        origin_x: bx,
                        anchor_right: bx + bw,
                        start_y: sy,
                        start_scale: pending.scale,
                    }));
                    self.toast = Some(if handle.is_corner() {
                        "Dragging corner — resize text box & font size".into()
                    } else {
                        "Dragging edge — adjust text wrap width".into()
                    });
                    cx.notify();
                    return;
                }
                if sx >= bx - 10.0 && sx <= bx + bw + 10.0 && sy >= by - 10.0 && sy <= by + bh + 10.0 {
                    self.pending_text_drag = Some(PendingTextDrag::Move {
                        last_x: sx,
                        last_y: sy,
                    });
                    self.toast = Some("Dragging text box — release to continue typing".into());
                    cx.notify();
                    return;
                }
            }
        }

        self.commit_pending_text(Some(window));

        match self.tool {
            StudioTool::Step => {
                self.selected_annotation = None;
                let num = self.history.next_step_number();
                self.history.push(Annotation::StepBadge {
                    x: sx,
                    y: sy,
                    number: num,
                    color: self.active_color,
                    radius: 16.0 * self.stroke_scale(),
                });
                self.rebuild_preview(Some(window));
                cx.notify();
            }
            StudioTool::Text => {
                // Allow resizing/moving/editing an existing text box directly while in Text tool.
                if let Some(sel_idx) = self.selected_annotation {
                    if let Some(Annotation::Text { scale, .. }) = self.history.items().get(sel_idx) {
                        let ann = &self.history.items()[sel_idx];
                        let (bx, by, bw, bh) = ann.bounding_box();
                        let handle_tol = 20.0 * self.stroke_scale();
                        if let Some(handle) =
                            hit_test_text_handle(sx, sy, bx, by, bw, bh, handle_tol)
                        {
                            self.resize_text_drag = Some(ResizeTextDrag {
                                index: sel_idx,
                                state: ResizeTextState {
                                    handle,
                                    origin_x: bx,
                                    anchor_right: bx + bw,
                                    start_y: sy,
                                    start_scale: *scale,
                                },
                                snapshot_saved: false,
                            });
                            cx.notify();
                            return;
                        }
                    }
                }
                let tol = 14.0 * self.stroke_scale();
                if let Some((idx, _)) = self
                    .history
                    .items()
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, ann)| matches!(ann, Annotation::Text { .. }) && ann.hit_test(sx, sy, tol))
                {
                    if event.click_count >= 2 {
                        if let Some(Annotation::Text {
                            x,
                            y,
                            text,
                            color,
                            scale,
                            max_width,
                        }) = self.history.items().get(idx).cloned()
                        {
                            self.history.remove(idx);
                            self.selected_annotation = None;
                            self.move_drag = None;
                            self.active_color = color;
                            self.text_scale = scale;
                            self.text_box_width = max_width;
                            self.pending_text = Some(PendingText {
                                x,
                                y,
                                buffer: text,
                                scale,
                                max_width,
                                is_callout: false,
                                callout_w: 0.0,
                                callout_h: 0.0,
                            });
                            self.rebuild_preview(Some(window));
                            cx.notify();
                            return;
                        }
                    }
                    self.selected_annotation = Some(idx);
                    self.move_drag = Some(MoveAnnotationDrag {
                        index: idx,
                        last_x: sx,
                        last_y: sy,
                        snapshot_saved: false,
                    });
                    self.rebuild_preview(Some(window));
                    cx.notify();
                    return;
                }

                self.selected_annotation = None;
                self.drag_shape = Some(DragShape {
                    start_x: sx,
                    start_y: sy,
                    curr_x: sx,
                    curr_y: sy,
                });
                cx.notify();
            }
            StudioTool::Arrow
            | StudioTool::Line
            | StudioTool::Rect
            | StudioTool::Ellipse
            | StudioTool::Callout
            | StudioTool::Spotlight
            | StudioTool::Magnify
            | StudioTool::Blur
            | StudioTool::Pixelate
            | StudioTool::SmartErase
            | StudioTool::Crop => {
                self.selected_annotation = None;
                self.drag_shape = Some(DragShape {
                    start_x: sx,
                    start_y: sy,
                    curr_x: sx,
                    curr_y: sy,
                });
                cx.notify();
            }
            StudioTool::Pen | StudioTool::Highlight => {
                self.selected_annotation = None;
                self.freehand_points.clear();
                self.freehand_points.push((sx, sy));
                cx.notify();
            }
            StudioTool::Select => {
                if let Some(sel_idx) = self.selected_annotation {
                    match self.history.items().get(sel_idx) {
                        Some(Annotation::Text { scale, .. }) => {
                            let ann = &self.history.items()[sel_idx];
                            let (bx, by, bw, bh) = ann.bounding_box();
                            let handle_tol = 20.0 * self.stroke_scale();
                            if let Some(handle) =
                                hit_test_text_handle(sx, sy, bx, by, bw, bh, handle_tol)
                            {
                                self.resize_text_drag = Some(ResizeTextDrag {
                                    index: sel_idx,
                                    state: ResizeTextState {
                                        handle,
                                        origin_x: bx,
                                        anchor_right: bx + bw,
                                        start_y: sy,
                                        start_scale: *scale,
                                    },
                                    snapshot_saved: false,
                                });
                                self.toast = Some(if handle.is_corner() {
                                    "Dragging corner — adjust text box width & size".into()
                                } else {
                                    "Dragging edge — adjust text wrap width".into()
                                });
                                cx.notify();
                                return;
                            }
                        }
                        Some(
                            Annotation::Arrow { x1, y1, x2, y2, .. }
                            | Annotation::Line { x1, y1, x2, y2, .. },
                        ) => {
                            let handle_tol = 18.0 * self.stroke_scale();
                            let d0 = ((sx - *x1).powi(2) + (sy - *y1).powi(2)).sqrt();
                            let d1 = ((sx - *x2).powi(2) + (sy - *y2).powi(2)).sqrt();
                            if d0 <= handle_tol || d1 <= handle_tol {
                                let which = if d0 <= d1 { 0 } else { 1 };
                                self.endpoint_drag = Some(EndpointDrag {
                                    index: sel_idx,
                                    which,
                                    snapshot_saved: false,
                                });
                                self.toast = Some("Dragging endpoint handle".into());
                                cx.notify();
                                return;
                            }
                        }
                        Some(ann) if ann.is_box_resizable() => {
                            let (bx, by, bw, bh) = ann.bounding_box();
                            let handle_tol = 18.0 * self.stroke_scale();
                            let is_magnify = matches!(ann, Annotation::Magnify { .. });
                            let corners = [
                                (bx, by, bx + bw, by + bh),
                                (bx + bw, by, bx, by + bh),
                                (bx, by + bh, bx + bw, by),
                                (bx + bw, by + bh, bx, by),
                            ];
                            let best = corners
                                .into_iter()
                                .map(|(hx, hy, ax, ay)| {
                                    (((sx - hx).powi(2) + (sy - hy).powi(2)).sqrt(), ax, ay)
                                })
                                .filter(|(d, _, _)| *d <= handle_tol)
                                .min_by(|a, b| a.0.total_cmp(&b.0));
                            if let Some((_, anchor_x, anchor_y)) = best {
                                self.resize_box_drag = Some(ResizeBoxDrag {
                                    index: sel_idx,
                                    anchor_x,
                                    anchor_y,
                                    is_magnify,
                                    snapshot_saved: false,
                                });
                                self.toast = Some(
                                    "Dragging corner — hold Shift to lock square".into(),
                                );
                                cx.notify();
                                return;
                            }
                        }
                        _ => {}
                    }
                }

                let tolerance = 14.0 * self.stroke_scale();
                let hit = self
                    .history
                    .items()
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, ann)| ann.hit_test(sx, sy, tolerance))
                    .map(|(idx, _)| idx);

                if event.click_count >= 2 {
                    if let Some(idx) = hit {
                        if let Some(Annotation::Text {
                            x,
                            y,
                            text,
                            color,
                            scale,
                            max_width,
                        }) = self.history.items().get(idx).cloned()
                        {
                            self.history.remove(idx);
                            self.selected_annotation = None;
                            self.move_drag = None;
                            self.active_color = color;
                            self.text_scale = scale;
                            self.text_box_width = max_width;
                            self.pending_text = Some(PendingText {
                                x,
                                y,
                                buffer: text,
                                scale,
                                max_width,
                                is_callout: false,
                                callout_w: 0.0,
                                callout_h: 0.0,
                            });
                            self.toast = Some(
                                "Editing text — Enter to place, Esc to cancel".into(),
                            );
                            self.rebuild_preview(Some(window));
                            cx.notify();
                            return;
                        }
                        if let Some(Annotation::Callout {
                            x,
                            y,
                            w,
                            h,
                            text,
                            color,
                            scale,
                        }) = self.history.items().get(idx).cloned()
                        {
                            self.history.remove(idx);
                            self.selected_annotation = None;
                            self.move_drag = None;
                            self.active_color = color;
                            self.text_scale = scale;
                            self.pending_text = Some(PendingText {
                                x,
                                y,
                                buffer: text,
                                scale,
                                max_width: Some((w - 20.0).max(40.0)),
                                is_callout: true,
                                callout_w: w,
                                callout_h: h,
                            });
                            self.toast = Some(
                                "Editing callout — Enter to place, Esc to cancel".into(),
                            );
                            self.rebuild_preview(Some(window));
                            cx.notify();
                            return;
                        }
                    }
                }

                self.selected_annotation = hit;
                self.resize_text_drag = None;
                self.endpoint_drag = None;
                self.resize_box_drag = None;
                if let Some(idx) = hit {
                    if let Some(Annotation::Text {
                        scale, max_width, ..
                    }) = self.history.items().get(idx)
                    {
                        self.text_scale = *scale;
                        self.text_box_width = *max_width;
                        self.toast = Some(
                            "Text selected — drag to move, corner to resize, double-click to edit"
                                .into(),
                        );
                    } else if matches!(
                        self.history.items().get(idx),
                        Some(Annotation::Arrow { .. } | Annotation::Line { .. })
                    ) {
                        self.toast = Some(
                            "Selected — drag body to move, drag endpoint handle to aim".into(),
                        );
                    } else if self
                        .history
                        .items()
                        .get(idx)
                        .is_some_and(Annotation::is_box_resizable)
                    {
                        self.toast = Some(
                            "Selected — drag to move, drag corners to resize, Delete to remove"
                                .into(),
                        );
                    } else {
                        self.toast = Some("Selected — drag to move, Delete to remove".into());
                    }
                    self.move_drag = Some(MoveAnnotationDrag {
                        index: idx,
                        last_x: sx,
                        last_y: sy,
                        snapshot_saved: false,
                    });
                } else {
                    self.move_drag = None;
                    self.toast = None;
                }
                self.rebuild_preview(Some(window));
                cx.notify();
            }
        }
    }

    fn on_canvas_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((lx, ly)) = self.pan_drag {
            let nx = f32::from(event.position.x);
            let ny = f32::from(event.position.y);
            self.canvas_pan.0 += nx - lx;
            self.canvas_pan.1 += ny - ly;
            self.pan_drag = Some((nx, ny));
            cx.notify();
            return;
        }
        if self.qr_selecting {
            self.qr_cursor = self.qr_index_for_mouse_x(event.position.x, window);
            cx.notify();
            return;
        }
        if let Some(mut epd) = self.endpoint_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                if !epd.snapshot_saved {
                    self.history.save_undo_snapshot();
                    epd.snapshot_saved = true;
                }
                self.endpoint_drag = Some(epd);
                let (nx, ny) = if event.modifiers.shift {
                    let opp = match self.history.items().get(epd.index) {
                        Some(
                            Annotation::Arrow { x1, y1, x2, y2, .. }
                            | Annotation::Line { x1, y1, x2, y2, .. },
                        ) => {
                            if epd.which == 0 {
                                Some((*x2, *y2))
                            } else {
                                Some((*x1, *y1))
                            }
                        }
                        _ => None,
                    };
                    if let Some((ox, oy)) = opp {
                        crate::annotate::constrain_drag_point(ox, oy, sx, sy, true)
                    } else {
                        (sx, sy)
                    }
                } else {
                    (sx, sy)
                };
                if let Some(ann) = self.history.get_mut(epd.index) {
                    ann.set_endpoint(epd.which, nx, ny);
                }
                self.mark_preview_dirty();
                cx.notify();
            }
            return;
        }

        if let Some(mut rbd) = self.resize_box_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                if !rbd.snapshot_saved {
                    self.history.save_undo_snapshot();
                    rbd.snapshot_saved = true;
                }
                self.resize_box_drag = Some(rbd);
                let (tx, ty) = if event.modifiers.shift || rbd.is_magnify {
                    crate::annotate::constrain_drag_point(rbd.anchor_x, rbd.anchor_y, sx, sy, false)
                } else {
                    (sx, sy)
                };
                let nx = rbd.anchor_x.min(tx);
                let ny = rbd.anchor_y.min(ty);
                let nw = (tx - rbd.anchor_x).abs().max(8.0);
                let nh = (ty - rbd.anchor_y).abs().max(8.0);
                let fill_update = if matches!(
                    self.history.items().get(rbd.index),
                    Some(Annotation::SmartErase { .. })
                ) {
                    Some(crate::annotate::sample_perimeter_color(
                        &self.full_source,
                        nx,
                        ny,
                        nw,
                        nh,
                    ))
                } else {
                    None
                };
                if let Some(ann) = self.history.get_mut(rbd.index) {
                    ann.set_rect_bounds(nx, ny, nw, nh);
                    if let (Some(fc), Annotation::SmartErase { fill_color, .. }) =
                        (fill_update, ann)
                    {
                        *fill_color = fc;
                    }
                }
                self.mark_preview_dirty();
                cx.notify();
            }
            return;
        }

        if let Some(pdrag) = self.pending_text_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                let max_w = (self.full_source.width() as f32).max(1600.0);
                match pdrag {
                    PendingTextDrag::Move { last_x, last_y } => {
                        let dx = sx - last_x;
                        let dy = sy - last_y;
                        if dx.abs() > 0.01 || dy.abs() > 0.01 {
                            if let Some(ref mut pending) = self.pending_text {
                                pending.x += dx;
                                pending.y += dy;
                            }
                            self.pending_text_drag = Some(PendingTextDrag::Move {
                                last_x: sx,
                                last_y: sy,
                            });
                            self.mark_preview_dirty();
                            cx.notify();
                        }
                    }
                    PendingTextDrag::Resize(state) => {
                        let (next_x, next_w, next_scale) =
                            compute_text_resize(state, sx, sy, max_w);
                        self.text_box_width = Some(next_w);
                        self.text_scale = next_scale;
                        if let Some(ref mut pending) = self.pending_text {
                            if let Some(nx) = next_x {
                                pending.x = nx;
                            }
                            pending.max_width = Some(next_w);
                            if state.handle.is_corner() {
                                pending.scale = next_scale;
                            }
                        }
                        self.mark_preview_dirty();
                        cx.notify();
                    }
                    PendingTextDrag::CalloutResize { anchor_x, anchor_y } => {
                        let nx = anchor_x.min(sx);
                        let ny = anchor_y.min(sy);
                        let nw = (sx - anchor_x).abs().clamp(60.0, max_w);
                        let nh = (sy - anchor_y).abs().clamp(40.0, 800.0);
                        if let Some(ref mut pending) = self.pending_text {
                            pending.x = nx;
                            pending.y = ny;
                            pending.callout_w = nw;
                            pending.callout_h = nh;
                            pending.max_width = Some((nw - 20.0).max(40.0));
                        }
                        self.mark_preview_dirty();
                        cx.notify();
                    }
                }
            }
            return;
        }

        if let Some(mut rtd) = self.resize_text_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                if !rtd.snapshot_saved {
                    self.history.save_undo_snapshot();
                    rtd.snapshot_saved = true;
                }
                let max_w = (self.full_source.width() as f32).max(1600.0);
                let (next_x, next_w, next_scale) =
                    compute_text_resize(rtd.state, sx, sy, max_w);
                self.resize_text_drag = Some(rtd);
                self.text_box_width = Some(next_w);
                self.text_scale = next_scale;
                if let Some(Annotation::Text {
                    ref mut x,
                    ref mut scale,
                    ref mut max_width,
                    ..
                }) = self.history.get_mut(rtd.index)
                {
                    if let Some(nx) = next_x {
                        *x = nx;
                    }
                    if rtd.state.handle.is_corner() {
                        *scale = next_scale;
                    }
                    *max_width = Some(next_w);
                }
                self.mark_preview_dirty();
                cx.notify();
            }
            return;
        }

        if let Some(mut mv) = self.move_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                let dx = sx - mv.last_x;
                let dy = sy - mv.last_y;
                if dx.abs() > 0.01 || dy.abs() > 0.01 {
                    if !mv.snapshot_saved {
                        self.history.save_undo_snapshot();
                        mv.snapshot_saved = true;
                    }
                    mv.last_x = sx;
                    mv.last_y = sy;
                    self.move_drag = Some(mv);
                    if let Some(ann) = self.history.get_mut(mv.index) {
                        ann.translate(dx, dy);
                    }
                    self.mark_preview_dirty();
                    cx.notify();
                }
            }
            return;
        }

        if !self.freehand_points.is_empty() {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                let should_push = self
                    .freehand_points
                    .last()
                    .is_none_or(|&(lx, ly)| ((sx - lx).powi(2) + (sy - ly).powi(2)).sqrt() >= 2.5);
                if should_push {
                    self.freehand_points.push((sx, sy));
                    self.mark_preview_dirty();
                    cx.notify();
                }
            }
            return;
        }

        if self.drag_shape.is_none() {
            return;
        }
        if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
            let tool = self.tool;
            if let Some(ref mut drag) = self.drag_shape {
                let (cx_pos, cy_pos) =
                    if event.modifiers.shift && !matches!(tool, StudioTool::Magnify | StudioTool::Text) {
                        crate::annotate::constrain_drag_point(
                            drag.start_x,
                            drag.start_y,
                            sx,
                            sy,
                            matches!(tool, StudioTool::Arrow | StudioTool::Line),
                        )
                    } else {
                        (sx, sy)
                    };
                drag.curr_x = cx_pos;
                drag.curr_y = cy_pos;
            }
            self.mark_preview_dirty();
            cx.notify();
        }
    }

    fn on_canvas_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pan_drag.is_some() && (event.button == MouseButton::Middle || event.button == MouseButton::Left) {
            self.pan_drag = None;
            cx.notify();
            return;
        }
        if self.qr_selecting && event.button == MouseButton::Left {
            self.qr_selecting = false;
            if self.qr_sel_anchor == Some(self.qr_cursor) {
                self.qr_sel_anchor = None;
            }
            cx.notify();
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        win_window::release_mouse_capture();
        self.color_wheel_dragging = false;
        self.brightness_dragging = false;
        self.move_drag = None;
        self.resize_text_drag = None;
        self.pending_text_drag = None;
        self.endpoint_drag = None;
        self.resize_box_drag = None;

        if !self.freehand_points.is_empty() {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                self.freehand_points.push((sx, sy));
            }
            let pts = std::mem::take(&mut self.freehand_points);
            if pts.len() >= 2 {
                let mult = self.stroke_preset.multiplier();
                let ann = if self.tool == StudioTool::Highlight {
                    Annotation::Highlight {
                        points: pts,
                        color: self.active_color,
                        thickness: 16.0 * mult * self.stroke_scale(),
                    }
                } else {
                    Annotation::Pen {
                        points: pts,
                        color: self.active_color,
                        thickness: 3.8 * mult * self.stroke_scale(),
                    }
                };
                self.history.push(ann);
            }
            self.rebuild_preview(Some(window));
            cx.notify();
            return;
        }

        let Some(mut drag) = self.drag_shape.take() else {
            return;
        };
        if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
            let (cx_pos, cy_pos) = if event.modifiers.shift
                && !matches!(self.tool, StudioTool::Magnify | StudioTool::Text)
            {
                crate::annotate::constrain_drag_point(
                    drag.start_x,
                    drag.start_y,
                    sx,
                    sy,
                    matches!(self.tool, StudioTool::Arrow | StudioTool::Line),
                )
            } else {
                (sx, sy)
            };
            drag.curr_x = cx_pos;
            drag.curr_y = cy_pos;
        }
        if self.tool == StudioTool::Crop {
            let min_x = drag.start_x.min(drag.curr_x);
            let min_y = drag.start_y.min(drag.curr_y);
            let w = (drag.curr_x - drag.start_x).abs();
            let h = (drag.curr_y - drag.start_y).abs();
            if w >= 24.0 && h >= 24.0 {
                self.apply_crop(min_x, min_y, w, h, window);
            } else {
                self.rebuild_preview(Some(window));
            }
            cx.notify();
            return;
        }
        if self.tool == StudioTool::Text || self.tool == StudioTool::Callout {
            let min_x = drag.start_x.min(drag.curr_x);
            let min_y = drag.start_y.min(drag.curr_y);
            let w = (drag.curr_x - drag.start_x).abs();
            let h = (drag.curr_y - drag.start_y).abs();
            let is_callout = self.tool == StudioTool::Callout;
            let (px, py, scale, max_width, cw, ch) = if is_callout {
                let cw = if w >= 48.0 { w.clamp(80.0, 560.0) } else { 200.0 };
                let ch = if h >= 32.0 { h.clamp(48.0, 320.0) } else { 78.0 };
                (
                    if w >= 48.0 { min_x } else { drag.start_x },
                    if h >= 32.0 { min_y } else { drag.start_y },
                    self.text_scale,
                    Some((cw - 20.0).max(40.0)),
                    cw,
                    ch,
                )
            } else if w >= 36.0 && h >= 18.0 {
                let sc = ((h / 16.0).round().clamp(1.0, 6.0)) as u32;
                let max_w = (self.full_source.width() as f32).max(1600.0);
                self.text_scale = sc;
                self.text_box_width = Some(w.clamp(60.0, max_w));
                (min_x, min_y, sc, self.text_box_width, 0.0, 0.0)
            } else {
                (drag.start_x, drag.start_y, self.text_scale, self.text_box_width, 0.0, 0.0)
            };
            self.pending_text = Some(PendingText {
                x: px,
                y: py,
                buffer: String::new(),
                scale,
                max_width,
                is_callout,
                callout_w: cw,
                callout_h: ch,
            });
            self.toast = Some(if is_callout {
                "Type callout · drag to move, corners resize · Enter to place".into()
            } else {
                "Type text · drag to move, edges widen, corners resize · Enter to place".into()
            });
            self.rebuild_preview(Some(window));
            cx.notify();
            return;
        }
        if let Some(ann) = self.build_annotation_from_drag(&drag) {
            self.history.push(ann);
        }
        self.rebuild_preview(Some(window));
        cx.notify();
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        if self.eyedropper_active && key == "escape" {
            self.eyedropper_active = false;
            self.toast = None;
            cx.notify();
            return;
        }

        if self.color_picker_open && self.hex_input_active {
            match key {
                "escape" => {
                    self.hex_input_active = false;
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(rgba) = parse_color_input(&self.hex_input_buf) {
                        self.apply_active_color(rgba, window);
                        self.sync_wheel_from_rgba(rgba, Some(window));
                    }
                    self.hex_input_active = false;
                    cx.notify();
                    return;
                }
                "backspace" => {
                    self.hex_input_buf.pop();
                    cx.notify();
                    return;
                }
                "v" if mods.control => {
                    if let Some(txt) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let clipped: String = txt.trim().chars().take(16).collect();
                        self.hex_input_buf = clipped;
                        if let Some(rgba) = parse_color_input(&self.hex_input_buf) {
                            self.apply_active_color(rgba, window);
                            self.sync_wheel_from_rgba(rgba, Some(window));
                        }
                        cx.notify();
                    }
                    return;
                }
                _ => {
                    if !mods.control && !mods.alt {
                        let ch_str = event.keystroke.key_char.as_deref().unwrap_or(key);
                        if ch_str.len() == 1 {
                            let c = ch_str.chars().next().unwrap_or('\0');
                            if (c.is_ascii_hexdigit() || c == '#' || c == ',' || c == ' ')
                                && self.hex_input_buf.len() < 16
                            {
                                self.hex_input_buf.push(c.to_ascii_uppercase());
                                if self.hex_input_buf.trim_start_matches('#').len() == 6 {
                                    if let Some(rgba) = parse_color_input(&self.hex_input_buf) {
                                        self.apply_active_color(rgba, window);
                                        self.sync_wheel_from_rgba(rgba, Some(window));
                                    }
                                }
                                cx.notify();
                            }
                        }
                    }
                    return;
                }
            }
        }

        if self.qr_open && self.qr_input_active {
            match key {
                "escape" => {
                    self.qr_open = false;
                    self.qr_input_active = false;
                    self.qr_selecting = false;
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.stamp_qr_on_canvas(window, cx);
                    return;
                }
                "a" if mods.control => {
                    self.qr_sel_anchor = Some(0);
                    self.qr_cursor = self.qr_input_buf.len();
                    cx.notify();
                    return;
                }
                "c" if mods.control => {
                    let slice = if let Some((s, e)) = self.qr_selection_range() {
                        &self.qr_input_buf[s..e]
                    } else {
                        self.qr_input_buf.as_str()
                    };
                    if !slice.is_empty() {
                        let _ = copy_text_to_clipboard(slice);
                    }
                    return;
                }
                "x" if mods.control => {
                    let slice = if let Some((s, e)) = self.qr_selection_range() {
                        self.qr_input_buf[s..e].to_owned()
                    } else {
                        self.qr_input_buf.clone()
                    };
                    if !slice.is_empty() {
                        let _ = copy_text_to_clipboard(&slice);
                        if !self.qr_delete_selection() {
                            self.qr_input_buf.clear();
                            self.qr_cursor = 0;
                            self.qr_sel_anchor = None;
                        }
                        cx.notify();
                    }
                    return;
                }
                "v" if mods.control => {
                    if let Ok(txt) = capture::read_text_from_clipboard() {
                        self.qr_insert_str(txt.trim());
                        cx.notify();
                    }
                    return;
                }
                "left" => {
                    if mods.shift {
                        if self.qr_sel_anchor.is_none() {
                            self.qr_sel_anchor = Some(self.qr_cursor);
                        }
                        if let Some((prev_idx, _)) =
                            self.qr_input_buf[..self.qr_cursor].char_indices().next_back()
                        {
                            self.qr_cursor = prev_idx;
                        }
                    } else if let Some((s, _)) = self.qr_selection_range() {
                        self.qr_cursor = s;
                        self.qr_sel_anchor = None;
                    } else if let Some((prev_idx, _)) =
                        self.qr_input_buf[..self.qr_cursor].char_indices().next_back()
                    {
                        self.qr_cursor = prev_idx;
                    }
                    cx.notify();
                    return;
                }
                "right" => {
                    if mods.shift {
                        if self.qr_sel_anchor.is_none() {
                            self.qr_sel_anchor = Some(self.qr_cursor);
                        }
                        if let Some(ch) = self.qr_input_buf[self.qr_cursor..].chars().next() {
                            self.qr_cursor += ch.len_utf8();
                        }
                    } else if let Some((_, e)) = self.qr_selection_range() {
                        self.qr_cursor = e;
                        self.qr_sel_anchor = None;
                    } else if let Some(ch) = self.qr_input_buf[self.qr_cursor..].chars().next() {
                        self.qr_cursor += ch.len_utf8();
                    }
                    cx.notify();
                    return;
                }
                "home" => {
                    if mods.shift && self.qr_sel_anchor.is_none() {
                        self.qr_sel_anchor = Some(self.qr_cursor);
                    } else if !mods.shift {
                        self.qr_sel_anchor = None;
                    }
                    self.qr_cursor = 0;
                    cx.notify();
                    return;
                }
                "end" => {
                    if mods.shift && self.qr_sel_anchor.is_none() {
                        self.qr_sel_anchor = Some(self.qr_cursor);
                    } else if !mods.shift {
                        self.qr_sel_anchor = None;
                    }
                    self.qr_cursor = self.qr_input_buf.len();
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if !self.qr_delete_selection() && self.qr_cursor > 0 {
                        if let Some((prev_idx, _)) =
                            self.qr_input_buf[..self.qr_cursor].char_indices().next_back()
                        {
                            self.qr_input_buf.replace_range(prev_idx..self.qr_cursor, "");
                            self.qr_cursor = prev_idx;
                        }
                    }
                    cx.notify();
                    return;
                }
                "delete" => {
                    if !self.qr_delete_selection() && self.qr_cursor < self.qr_input_buf.len() {
                        if let Some(ch) = self.qr_input_buf[self.qr_cursor..].chars().next() {
                            let next_idx = self.qr_cursor + ch.len_utf8();
                            self.qr_input_buf.replace_range(self.qr_cursor..next_idx, "");
                        }
                    }
                    cx.notify();
                    return;
                }
                "space" if !mods.control && !mods.alt => {
                    self.qr_insert_str(" ");
                    cx.notify();
                    return;
                }
                _ => {
                    if !mods.control && !mods.alt {
                        if let Some(ref ch) = event.keystroke.key_char {
                            self.qr_insert_str(ch);
                            cx.notify();
                        }
                    }
                    return;
                }
            }
        }

        if self.pending_text.is_some() {
            match key {
                "escape" => {
                    self.pending_text = None;
                    self.pending_text_drag = None;
                    self.toast = None;
                    self.rebuild_preview(Some(window));
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.commit_pending_text(Some(window));
                    self.toast = None;
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some(ref mut pending) = self.pending_text {
                        pending.buffer.pop();
                    }
                    self.rebuild_preview(Some(window));
                    cx.notify();
                    return;
                }
                _ => {
                    if let Some(ref ch) = event.keystroke.key_char {
                        if !mods.control && !mods.alt {
                            if let Some(ref mut pending) = self.pending_text {
                                pending.buffer.push_str(ch);
                            }
                            self.rebuild_preview(Some(window));
                            cx.notify();
                            return;
                        }
                    }
                }
            }
        }

        if mods.control && key == "z" {
            if self.history.undo() {
                self.selected_annotation = None;
                self.move_drag = None;
                self.endpoint_drag = None;
                self.resize_text_drag = None;
                self.resize_box_drag = None;
                self.rebuild_preview(Some(window));
                cx.notify();
            }
            return;
        }
        if mods.control && key == "y" {
            if self.history.redo() {
                self.selected_annotation = None;
                self.move_drag = None;
                self.endpoint_drag = None;
                self.resize_text_drag = None;
                self.resize_box_drag = None;
                self.rebuild_preview(Some(window));
                cx.notify();
            }
            return;
        }
        if key == "delete" || key == "backspace" {
            if let Some(idx) = self.selected_annotation.take() {
                self.move_drag = None;
                self.endpoint_drag = None;
                self.resize_text_drag = None;
                self.resize_box_drag = None;
                if self.history.remove(idx) {
                    self.toast = None;
                    self.rebuild_preview(Some(window));
                    cx.notify();
                }
            }
            return;
        }
        if key == "space" && !mods.control && !mods.alt {
            self.space_held = true;
            cx.notify();
            return;
        }
        if mods.control && key == "v" {
            self.paste_clipboard_image(window, cx);
            return;
        }
        if mods.control && key == "c" {
            self.export_copy(window, cx);
            return;
        }
        if mods.control && key == "s" {
            self.export_save(window, cx);
            return;
        }
        if key == "escape" && (self.color_picker_open || self.qr_open) {
            self.color_picker_open = false;
            self.hex_input_active = false;
            self.color_wheel_dragging = false;
            self.brightness_dragging = false;
            self.qr_open = false;
            self.qr_input_active = false;
            cx.notify();
            return;
        }
        if key == "escape" {
            if self.selected_annotation.is_some()
                || self.drag_shape.is_some()
                || !self.freehand_points.is_empty()
            {
                self.selected_annotation = None;
                self.drag_shape = None;
                self.freehand_points.clear();
                self.move_drag = None;
                self.endpoint_drag = None;
                self.resize_text_drag = None;
                self.resize_box_drag = None;
                self.toast = None;
                self.rebuild_preview(Some(window));
                cx.notify();
            } else if self.tool != StudioTool::Select {
                self.tool = StudioTool::Select;
                self.toast = None;
                cx.notify();
            }
            return;
        }
        if mods.control && key == "w" {
            self.close_studio(window);
        }
    }

    fn on_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key.as_str() == "space" {
            self.space_held = false;
            if self.pan_drag.is_some() {
                self.pan_drag = None;
            }
            cx.notify();
        }
    }
}

impl Render for StudioView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview_dirty {
            self.rebuild_preview(Some(window));
        }
        let rail_groups: [(&'static str, &'static str, StudioTool, bool); 8] = [
            ("↖", "Select", StudioTool::Select, self.tool == StudioTool::Select),
            ("↗", "Arrow", StudioTool::Arrow, self.tool == StudioTool::Arrow),
            (
                "▭",
                "Shape",
                StudioTool::Rect,
                matches!(
                    self.tool,
                    StudioTool::Rect | StudioTool::Ellipse | StudioTool::Line
                ),
            ),
            (
                "✎",
                "Draw",
                StudioTool::Pen,
                matches!(self.tool, StudioTool::Pen | StudioTool::Highlight),
            ),
            (
                "T",
                "Text",
                StudioTool::Text,
                matches!(
                    self.tool,
                    StudioTool::Text | StudioTool::Callout | StudioTool::Step
                ),
            ),
            (
                "▒",
                "Redact",
                StudioTool::Blur,
                matches!(
                    self.tool,
                    StudioTool::Blur | StudioTool::Pixelate | StudioTool::SmartErase
                ),
            ),
            (
                "◎",
                "Focus",
                StudioTool::Spotlight,
                matches!(self.tool, StudioTool::Spotlight | StudioTool::Magnify),
            ),
            ("✂", "Crop", StudioTool::Crop, self.tool == StudioTool::Crop),
        ];

        let sub_modes: &'static [(&'static str, StudioTool)] = match self.tool {
            StudioTool::Rect | StudioTool::Ellipse | StudioTool::Line => &[
                ("Rect", StudioTool::Rect),
                ("Ellipse", StudioTool::Ellipse),
                ("Line", StudioTool::Line),
            ],
            StudioTool::Pen | StudioTool::Highlight => {
                &[("Pen", StudioTool::Pen), ("Highlight", StudioTool::Highlight)]
            }
            StudioTool::Text | StudioTool::Callout | StudioTool::Step => &[
                ("Text", StudioTool::Text),
                ("Callout", StudioTool::Callout),
                ("Step ①", StudioTool::Step),
            ],
            StudioTool::Blur | StudioTool::Pixelate | StudioTool::SmartErase => &[
                ("Blur", StudioTool::Blur),
                ("Pixelate", StudioTool::Pixelate),
                ("Smart Erase", StudioTool::SmartErase),
            ],
            StudioTool::Spotlight | StudioTool::Magnify => &[
                ("Spotlight", StudioTool::Spotlight),
                ("Magnify 2×", StudioTool::Magnify),
            ],
            _ => &[],
        };

        let strokes = [StrokePreset::Thin, StrokePreset::Medium, StrokePreset::Thick];

        let gradients = [
            GradientPreset::CarbonDark,
            GradientPreset::TokyoNight,
            GradientPreset::CatppuccinMocha,
            GradientPreset::NocturneViolet,
            GradientPreset::Obsidian,
            GradientPreset::SolidSlate,
            GradientPreset::SolidLight,
            GradientPreset::Transparent,
            GradientPreset::AutoMatch,
        ];

        let aspects = [
            AspectPreset::Auto,
            AspectPreset::Ratio16x9,
            AspectPreset::Ratio4x3,
            AspectPreset::Ratio1x1,
            AspectPreset::Ratio9x16,
        ];

        let chip = |id: SharedString, label: SharedString, active: bool| {
            div()
                .id(id)
                .px_2p5()
                .py_1()
                .rounded(px(6.0))
                .bg(if active {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(if active {
                    gpui::black()
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        let show_color = !matches!(
            self.tool,
            StudioTool::Crop
                | StudioTool::Blur
                | StudioTool::Pixelate
                | StudioTool::SmartErase
                | StudioTool::Spotlight
                | StudioTool::Magnify
        );
        let show_stroke = matches!(
            self.tool,
            StudioTool::Arrow
                | StudioTool::Line
                | StudioTool::Rect
                | StudioTool::Ellipse
                | StudioTool::Pen
                | StudioTool::Highlight
                | StudioTool::Step
        );
        let show_text = self.tool == StudioTool::Text
            || self.pending_text.is_some()
            || matches!(
                self.selected_annotation
                    .and_then(|i| self.history.items().get(i)),
                Some(Annotation::Text { .. } | Annotation::Callout { .. })
            );
        let show_fill = matches!(self.tool, StudioTool::Rect | StudioTool::Ellipse)
            || matches!(
                self.selected_annotation
                    .and_then(|i| self.history.items().get(i)),
                Some(Annotation::Rect { .. } | Annotation::Ellipse { .. })
            );
        let show_redact = matches!(
            self.tool,
            StudioTool::Blur | StudioTool::Pixelate | StudioTool::SmartErase
        );
        let dims_readout = format!("{} × {}", self.full_source.width(), self.full_source.height());
        let active_tool_name = match self.tool {
            StudioTool::Select => "Select",
            StudioTool::Arrow => "Arrow",
            StudioTool::Line => "Line",
            StudioTool::Rect => "Rectangle",
            StudioTool::Ellipse => "Ellipse",
            StudioTool::Pen => "Pen",
            StudioTool::Highlight => "Highlight",
            StudioTool::Text => "Text",
            StudioTool::Callout => "Callout",
            StudioTool::Step => "Step Badge",
            StudioTool::Spotlight => "Spotlight",
            StudioTool::Magnify => "Magnify 2×",
            StudioTool::Blur => "Blur",
            StudioTool::Pixelate => "Pixelate",
            StudioTool::SmartErase => "Smart Erase",
            StudioTool::Crop => "Crop",
        };
        let tool_badge_label = self
            .hovered_tool
            .map(|(_, l)| l)
            .unwrap_or(active_tool_name);

        let ghost_btn = |id: SharedString, label: SharedString, active: bool| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(px(8.0))
                .bg(if active {
                    self.palette.accent
                } else {
                    gpui::rgba(0x00000000).into()
                })
                .hover(|s| {
                    if active {
                        s.bg(self.palette.accent_hover)
                    } else {
                        s.bg(self.palette.surface_elevated)
                    }
                })
                .text_xs()
                .text_color(if active {
                    gpui::black()
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        let divider = || {
            div()
                .w(px(1.0))
                .h(px(16.0))
                .mx_0p5()
                .bg(self.palette.border)
        };

        let top_left_pill = div()
            .id("studio-top-left-pill")
            .absolute()
            .top(px(14.0))
            .left(px(14.0))
            .px_2()
            .py_1()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ghost_btn("btn-undo".into(), "Undo".into(), false)
                    .opacity(if self.history.can_undo() { 1.0 } else { 0.4 })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.history.undo() {
                            this.selected_annotation = None;
                            this.move_drag = None;
                            this.endpoint_drag = None;
                            this.resize_text_drag = None;
                            this.resize_box_drag = None;
                            this.rebuild_preview(Some(window));
                            cx.notify();
                        }
                    })),
            )
            .child(
                ghost_btn("btn-redo".into(), "Redo".into(), false)
                    .opacity(if self.history.can_redo() { 1.0 } else { 0.4 })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.history.redo() {
                            this.selected_annotation = None;
                            this.move_drag = None;
                            this.endpoint_drag = None;
                            this.resize_text_drag = None;
                            this.resize_box_drag = None;
                            this.rebuild_preview(Some(window));
                            cx.notify();
                        }
                    })),
            )
            .child(divider())
            .child(
                ghost_btn("btn-autoblur".into(), "Auto-Redact".into(), false).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.run_auto_redact_secrets(window, cx);
                    }),
                ),
            )
            .child(
                ghost_btn("btn-ocr-copy".into(), "Pull Text".into(), false).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.run_ocr_copy(cx);
                    }),
                ),
            )
            .child(
                ghost_btn("btn-studio-qr".into(), "QR".into(), self.qr_open).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.qr_open = !this.qr_open;
                        this.color_picker_open = false;
                        this.qr_input_active = this.qr_open;
                        if this.qr_open && this.qr_input_buf.is_empty() {
                            if let Ok(txt) = capture::read_text_from_clipboard() {
                                this.qr_input_buf = txt.trim().chars().take(200).collect();
                                this.qr_cursor = this.qr_input_buf.len();
                                this.qr_sel_anchor = Some(0);
                            }
                        } else if this.qr_open {
                            this.qr_cursor = this.qr_cursor.min(this.qr_input_buf.len());
                        }
                        cx.notify();
                    }),
                ),
            );

        let top_right_pill = div()
            .id("studio-top-right-pill")
            .absolute()
            .top(px(14.0))
            .right(px(14.0))
            .px_2()
            .py_1()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ghost_btn(
                    "btn-toggle-sidebar".into(),
                    "Beautify".into(),
                    !self.sidebar_collapsed,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sidebar_collapsed = !this.sidebar_collapsed;
                    cx.notify();
                })),
            )
            .child(divider())
            .child(
                ghost_btn("btn-studio-pin".into(), "Pin".into(), false).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.export_pin(window, cx);
                    }),
                ),
            )
            .child(
                ghost_btn(
                    "btn-studio-fmt".into(),
                    SharedString::from(self.export_format.label()),
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.export_format = match this.export_format {
                        ExportImageFormat::Png => ExportImageFormat::Jpg,
                        ExportImageFormat::Jpg => ExportImageFormat::WebP,
                        ExportImageFormat::WebP => ExportImageFormat::Png,
                    };
                    cx.notify();
                })),
            )
            .child(
                ghost_btn("btn-studio-save".into(), "Save".into(), false).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.export_save(window, cx);
                    }),
                ),
            )
            .child(
                ghost_btn("btn-studio-copy".into(), "Copy".into(), true).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.export_copy(window, cx);
                    }),
                ),
            );

        let left_tool_rail = div()
            .id("studio-tool-rail")
            .absolute()
            .left(px(14.0))
            .top(px(68.0))
            .w(px(44.0))
            .py_1p5()
            .px_1()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(rail_groups.into_iter().enumerate().map(|(idx, (icon, label, default_tool, active))| {
                div()
                    .id(SharedString::from(format!("tool-{label}")))
                    .w(px(34.0))
                    .h(px(32.0))
                    .rounded(px(8.0))
                    .bg(if active {
                        self.palette.accent
                    } else {
                        gpui::rgba(0x00000000).into()
                    })
                    .hover(|s| {
                        if active {
                            s.bg(self.palette.accent_hover)
                        } else {
                            s.bg(self.palette.surface_elevated)
                        }
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_tool = Some((idx, label));
                        } else if this.hovered_tool == Some((idx, label)) {
                            this.hovered_tool = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.commit_pending_text(Some(window));
                        if !active {
                            this.tool = default_tool;
                        }
                        this.freehand_points.clear();
                        this.endpoint_drag = None;
                        this.resize_text_drag = None;
                        this.resize_box_drag = None;
                        if this.tool != StudioTool::Select {
                            this.selected_annotation = None;
                            this.move_drag = None;
                            this.toast = None;
                            this.rebuild_preview(Some(window));
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if active {
                                gpui::black()
                            } else {
                                self.palette.text_primary
                            })
                            .child(icon),
                    )
            }));

        let bottom_center_pill = div()
            .absolute()
            .bottom(px(14.0))
            .left(px(72.0))
            .right(px(136.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("studio-bottom-pill")
                    .px_2p5()
                    .py_1()
                    .rounded(px(12.0))
                    .bg(self.palette.surface)
                    .border_1()
                    .border_color(self.palette.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(sub_modes.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(self.palette.text_muted)
                                .child(tool_badge_label),
                        )
                    })
                    .when(!sub_modes.is_empty(), |d| {
                        d.children(sub_modes.iter().map(|&(sub_label, sub_tool)| {
                            ghost_btn(
                                SharedString::from(format!("subtool-{sub_label}")),
                                SharedString::from(sub_label),
                                self.tool == sub_tool,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.commit_pending_text(Some(window));
                                this.tool = sub_tool;
                                this.freehand_points.clear();
                                this.endpoint_drag = None;
                                this.resize_text_drag = None;
                                this.resize_box_drag = None;
                                this.selected_annotation = None;
                                this.move_drag = None;
                                this.toast = None;
                                this.rebuild_preview(Some(window));
                                cx.notify();
                            }))
                        }))
                    })
                    .when(show_color, |d| {
                        let [cr, cg, cb, _] = self.active_color;
                        let active_hex = ((cr as u32) << 16) | ((cg as u32) << 8) | (cb as u32);
                        let hex_label = format!("#{cr:02X}{cg:02X}{cb:02X}");
                        d.child(divider())
                            .child(
                                div()
                                    .id("btn-color-picker")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(8.0))
                                    .bg(self.palette.surface_elevated)
                                    .border_1()
                                    .border_color(if self.color_picker_open {
                                        self.palette.accent
                                    } else {
                                        self.palette.border
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.color_picker_open = !this.color_picker_open;
                                        this.hex_input_active = false;
                                        this.color_wheel_dragging = false;
                                        this.brightness_dragging = false;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(px(13.0))
                                            .h(px(13.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(active_hex))
                                            .border_1()
                                            .border_color(gpui::white()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(self.palette.text_primary)
                                            .child(SharedString::from(hex_label)),
                                    ),
                            )
                            .child(
                                ghost_btn(
                                    "btn-studio-eyedropper".into(),
                                    if self.eyedropper_active {
                                        "Picking..."
                                    } else {
                                        "Pick"
                                    }
                                    .into(),
                                    self.eyedropper_active,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.eyedropper_active = !this.eyedropper_active;
                                    this.color_picker_open = false;
                                    this.toast = if this.eyedropper_active {
                                        Some("Click image to sample color (Esc to cancel)".into())
                                    } else {
                                        None
                                    };
                                    cx.notify();
                                })),
                            )
                    })
                    .when(show_stroke, |d| {
                        d.child(divider()).children(strokes.into_iter().map(|preset| {
                            let short = match preset {
                                StrokePreset::Thin => "S",
                                StrokePreset::Medium => "M",
                                StrokePreset::Thick => "L",
                            };
                            ghost_btn(
                                SharedString::from(format!("stroke-{}", preset.label())),
                                SharedString::from(short),
                                self.stroke_preset == preset,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_stroke_preset(preset, window);
                                cx.notify();
                            }))
                        }))
                    })
                    .when(show_fill, |d| {
                        let sel_filled = self
                            .selected_annotation
                            .and_then(|i| self.history.items().get(i))
                            .and_then(|ann| match ann {
                                Annotation::Rect { filled, .. }
                                | Annotation::Ellipse { filled, .. } => Some(*filled),
                                _ => None,
                            })
                            .unwrap_or(self.shape_filled);
                        d.child(divider()).child(
                            ghost_btn("btn-shape-fill".into(), "Fill".into(), sel_filled).on_click(
                                cx.listener(|this, _, window, cx| {
                                    let next = !this.shape_filled;
                                    this.shape_filled = next;
                                    if let Some(sel_idx) = this.selected_annotation {
                                        if matches!(
                                            this.history.items().get(sel_idx),
                                            Some(
                                                Annotation::Rect { .. }
                                                    | Annotation::Ellipse { .. }
                                            )
                                        ) {
                                            this.history.save_undo_snapshot();
                                            if let Some(ann) = this.history.get_mut(sel_idx) {
                                                ann.set_filled(next);
                                            }
                                            this.rebuild_preview(Some(window));
                                        }
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                    })
                    .when(show_text, |d| {
                        let w_label = match self.text_box_width {
                            Some(w) => format!("{}px", w.round() as i32),
                            None => "Auto".to_owned(),
                        };
                        d.child(divider())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child("Size"),
                            )
                            .child(
                                ghost_btn("txt-scale-dec".into(), "-".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.adjust_text_scale(-1, window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .child(SharedString::from(format!("{}x", self.text_scale))),
                            )
                            .child(
                                ghost_btn("txt-scale-inc".into(), "+".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.adjust_text_scale(1, window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(divider())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child("W"),
                            )
                            .child(
                                ghost_btn("txt-w-dec".into(), "-40".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        let base = this.text_box_width.unwrap_or(280.0);
                                        this.adjust_text_width(Some(base - 40.0), window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .child(SharedString::from(w_label)),
                            )
                            .child(
                                ghost_btn("txt-w-inc".into(), "+40".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        let base = this.text_box_width.unwrap_or(240.0);
                                        this.adjust_text_width(Some(base + 40.0), window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                ghost_btn(
                                    "txt-w-auto".into(),
                                    "Auto".into(),
                                    self.text_box_width.is_none(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.adjust_text_width(None, window);
                                    cx.notify();
                                })),
                            )
                    })
                    .when(show_redact, |d| {
                        d.child(divider()).child(
                            ghost_btn("btn-bar-autoredact".into(), "Auto-Redact".into(), false)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_auto_redact_secrets(window, cx);
                                })),
                        )
                    })
                    .when(self.is_cropped, |d| {
                        d.child(divider()).child(
                            ghost_btn("btn-reset-crop".into(), "Reset Crop".into(), false)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset_crop(window);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(divider())
                    .child(
                        div()
                            .text_xs()
                            .text_color(if self.toast.is_some() {
                                self.palette.accent
                            } else {
                                self.palette.text_muted
                            })
                            .child(SharedString::from(self.toast.clone().unwrap_or(dims_readout))),
                    ),
            );

        let zoom_pct = (self.canvas_zoom * 100.0).round() as i32;
        let bottom_right_zoom_pill = div()
            .id("studio-zoom-pill")
            .absolute()
            .bottom(px(14.0))
            .right(px(14.0))
            .px_1p5()
            .py_1()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_row()
            .items_center()
            .gap_0p5()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ghost_btn("zoom-out".into(), "-".into(), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.canvas_zoom = (this.canvas_zoom / 1.15).clamp(0.5, 4.0);
                        cx.notify();
                    },
                )),
            )
            .child(
                ghost_btn("zoom-reset".into(), SharedString::from(format!("{zoom_pct}%")), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas_zoom = 1.0;
                        this.canvas_pan = (0.0, 0.0);
                        cx.notify();
                    })),
            )
            .child(
                ghost_btn("zoom-in".into(), "+".into(), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.canvas_zoom = (this.canvas_zoom * 1.15).clamp(0.5, 4.0);
                        cx.notify();
                    },
                )),
            );

        let canvas_cursor = if self.eyedropper_active {
            CursorStyle::Crosshair
        } else {
            match self.tool {
                StudioTool::Select => CursorStyle::Arrow,
                StudioTool::Text => CursorStyle::IBeam,
                _ => CursorStyle::Crosshair,
            }
        };

        let img_bounds_cell = self.canvas_img_bounds.clone();
        let preview_prepaint = self.preview_image.clone();
        let preview_paint = self.preview_image.clone();
        let canvas_zoom = self.canvas_zoom;
        let canvas_pan = self.canvas_pan;
        let center_canvas = div()
            .id("studio-canvas")
            .size_full()
            .overflow_hidden()
            .p(px(CANVAS_PAD))
            .bg(rgb(0x0B0D12))
            .flex()
            .items_center()
            .justify_center()
            .relative()
            .cursor(canvas_cursor)
            .on_scroll_wheel(cx.listener(Self::on_canvas_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_canvas_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_canvas_mouse_down))
            .child(
                canvas(
                    move |bounds, _, _| {
                        let rendered_bounds = if preview_prepaint.frame_count() > 0 {
                            let base = ObjectFit::Contain.get_bounds(bounds, preview_prepaint.size(0));
                            if (canvas_zoom - 1.0).abs() < 0.005
                                && canvas_pan.0.abs() < 0.5
                                && canvas_pan.1.abs() < 0.5
                            {
                                base
                            } else {
                                let w = f32::from(base.size.width) * canvas_zoom;
                                let h = f32::from(base.size.height) * canvas_zoom;
                                let cx = f32::from(base.origin.x)
                                    + f32::from(base.size.width) * 0.5
                                    + canvas_pan.0;
                                let cy = f32::from(base.origin.y)
                                    + f32::from(base.size.height) * 0.5
                                    + canvas_pan.1;
                                Bounds::new(
                                    Point::new(px(cx - w * 0.5), px(cy - h * 0.5)),
                                    size(px(w), px(h)),
                                )
                            }
                        } else {
                            bounds
                        };
                        img_bounds_cell.set(Some(rendered_bounds));
                        rendered_bounds
                    },
                    move |bounds, rendered_bounds, window, _| {
                        // Subtle Figma-style dot grid across the full-bleed canvas
                        let step = 24.0f32;
                        let dot_color = gpui::rgba(0xFFFFFF14);
                        let x0 = f32::from(bounds.origin.x) + 12.0;
                        let y0 = f32::from(bounds.origin.y) + 12.0;
                        let x1 = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
                        let y1 = f32::from(bounds.origin.y) + f32::from(bounds.size.height);
                        let mut gy = y0;
                        while gy < y1 {
                            let mut gx = x0;
                            while gx < x1 {
                                let dot = Bounds::new(
                                    Point::new(px(gx), px(gy)),
                                    size(px(1.5), px(1.5)),
                                );
                                window.paint_quad(gpui::fill(dot, dot_color));
                                gx += step;
                            }
                            gy += step;
                        }
                        if preview_paint.frame_count() > 0 {
                            let _ = window.paint_image(
                                rendered_bounds,
                                Corners::all(px(0.0)),
                                preview_paint,
                                0,
                                false,
                            );
                        }
                    },
                )
                .size_full(),
            );

        let stepper_row = |id_prefix: &'static str, label: &'static str, value_text: String| {
            (
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(self.palette.text_muted)
                    .child(label)
                    .child(
                        div()
                            .text_color(self.palette.text_primary)
                            .child(SharedString::from(value_text)),
                    ),
                format!("{id_prefix}-dec"),
                format!("{id_prefix}-inc"),
            )
        };

        let (pad_hdr, pad_dec_id, pad_inc_id) =
            stepper_row("pad", "Padding", format!("{} px", self.settings.padding));
        let (rad_hdr, rad_dec_id, rad_inc_id) = stepper_row(
            "rad",
            "Corner Radius",
            format!("{} px", self.settings.corner_radius),
        );
        let (shd_hdr, shd_dec_id, shd_inc_id) = stepper_row(
            "shd",
            "Shadow Intensity",
            format!("{}%", (self.settings.shadow_intensity * 100.0).round() as i32),
        );

        let sidebar = div()
            .id("studio-sidebar")
            .absolute()
            .top(px(64.0))
            .right(px(14.0))
            .bottom(px(64.0))
            .w(px(SIDEBAR_W))
            .p_3()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Beautify toggle
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette.text_primary)
                            .child("Beautify Frame"),
                    )
                    .child(
                        chip(
                            "toggle-beautify".into(),
                            if self.settings.enabled { "On" } else { "Off" }.into(),
                            self.settings.enabled,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.settings.enabled = !this.settings.enabled;
                            this.rebuild_preview(Some(window));
                            cx.notify();
                        })),
                    ),
            )
            // Sidebar tabs (Frame | Style)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        chip(
                            "tab-frame".into(),
                            "Frame".into(),
                            self.sidebar_tab == SidebarTab::Frame,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_tab = SidebarTab::Frame;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "tab-style".into(),
                            "Style".into(),
                            self.sidebar_tab == SidebarTab::Style,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_tab = SidebarTab::Style;
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "tab-layers".into(),
                            SharedString::from(format!("Layers ({})", self.history.items().len())),
                            self.sidebar_tab == SidebarTab::Layers,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_tab = SidebarTab::Layers;
                            cx.notify();
                        })),
                    ),
            )
            // One-click Style Presets + Background + Aspect Ratio (Frame tab)
            .when(self.sidebar_tab == SidebarTab::Frame, |d| {
                d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child("Style Presets"),
                            )
                            .child(
                                chip("preset-save-custom".into(), "+ Save".into(), false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let idx = this.config.custom_beautify_presets.len() + 1;
                                        this.config.custom_beautify_presets.push(
                                            CustomBeautifyPreset {
                                                name: format!("Custom {idx}"),
                                                gradient: this.settings.gradient.slug().to_owned(),
                                                aspect: this.settings.aspect.slug().to_owned(),
                                                padding: this.settings.padding,
                                                corner_radius: this.settings.corner_radius,
                                                shadow_enabled: this.settings.shadow_enabled,
                                                shadow_intensity_pct: (this.settings.shadow_intensity
                                                    * 100.0)
                                                    .round()
                                                    as u32,
                                                inner_border: this.settings.inner_border,
                                                window_frame: this.settings.window_frame,
                                            },
                                        );
                                        let _ = this.config.save();
                                        this.toast = Some(format!("Saved preset Custom {idx}"));
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1()
                            .children(
                                [
                                    (
                                        "Nocturne Card",
                                        BeautifySettings {
                                            enabled: true,
                                            gradient: GradientPreset::NocturneViolet,
                                            aspect: AspectPreset::Auto,
                                            padding: 56,
                                            corner_radius: 16,
                                            shadow_enabled: true,
                                            shadow_intensity: 0.65,
                                            inner_border: true,
                                            window_frame: false,
                                        },
                                    ),
                                    (
                                        "Docs",
                                        BeautifySettings {
                                            enabled: true,
                                            gradient: GradientPreset::SolidLight,
                                            aspect: AspectPreset::Auto,
                                            padding: 40,
                                            corner_radius: 10,
                                            shadow_enabled: true,
                                            shadow_intensity: 0.30,
                                            inner_border: true,
                                            window_frame: false,
                                        },
                                    ),
                                    (
                                        "Minimal",
                                        BeautifySettings {
                                            enabled: true,
                                            gradient: GradientPreset::SolidSlate,
                                            aspect: AspectPreset::Auto,
                                            padding: 24,
                                            corner_radius: 8,
                                            shadow_enabled: false,
                                            shadow_intensity: 0.0,
                                            inner_border: false,
                                            window_frame: false,
                                        },
                                    ),
                                    (
                                        "Clean Window",
                                        BeautifySettings {
                                            enabled: true,
                                            gradient: GradientPreset::CarbonDark,
                                            aspect: AspectPreset::Auto,
                                            padding: 48,
                                            corner_radius: 14,
                                            shadow_enabled: true,
                                            shadow_intensity: 0.55,
                                            inner_border: true,
                                            window_frame: true,
                                        },
                                    ),
                                ]
                                .into_iter()
                                .map(|(name, preset)| {
                                    let active = self.settings == preset;
                                    chip(
                                        SharedString::from(format!("style-preset-{name}")),
                                        SharedString::from(name),
                                        active,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.settings = preset.clone();
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    }))
                                }),
                            )
                            .children(
                                self.config
                                    .custom_beautify_presets
                                    .clone()
                                    .into_iter()
                                    .enumerate()
                                    .map(|(idx, cp)| {
                                        let label = cp.name.clone();
                                        let preset = BeautifySettings {
                                            enabled: true,
                                            gradient: GradientPreset::from_slug(&cp.gradient),
                                            aspect: AspectPreset::from_slug(&cp.aspect),
                                            padding: cp.padding,
                                            corner_radius: cp.corner_radius,
                                            shadow_enabled: cp.shadow_enabled,
                                            shadow_intensity: (cp.shadow_intensity_pct as f32
                                                / 100.0)
                                                .clamp(0.0, 1.0),
                                            inner_border: cp.inner_border,
                                            window_frame: cp.window_frame,
                                        };
                                        let active = self.settings == preset;
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_0p5()
                                            .child(
                                                chip(
                                                    SharedString::from(format!(
                                                        "custom-preset-{idx}"
                                                    )),
                                                    SharedString::from(label),
                                                    active,
                                                )
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.settings = preset.clone();
                                                    this.rebuild_preview(Some(window));
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                chip(
                                                    SharedString::from(format!(
                                                        "custom-preset-del-{idx}"
                                                    )),
                                                    "×".into(),
                                                    false,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if idx
                                                        < this.config.custom_beautify_presets.len()
                                                    {
                                                        this.config
                                                            .custom_beautify_presets
                                                            .remove(idx);
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }
                                                })),
                                            )
                                    }),
                            ),
                    ),
            )
            // Gradient presets
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Background"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1()
                            .children(gradients.into_iter().map(|g| {
                                chip(
                                    SharedString::from(format!("grad-{}", g.label())),
                                    SharedString::from(g.label()),
                                    self.settings.gradient == g,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.settings.gradient = g;
                                    this.settings.enabled = true;
                                    this.rebuild_preview(Some(window));
                                    cx.notify();
                                }))
                            })),
                    ),
            )
            // Aspect ratio presets
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Aspect Ratio"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1()
                            .children(aspects.into_iter().map(|a| {
                                chip(
                                    SharedString::from(format!("aspect-{}", a.label())),
                                    SharedString::from(a.label()),
                                    self.settings.aspect == a,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.settings.aspect = a;
                                    this.settings.enabled = true;
                                    this.rebuild_preview(Some(window));
                                    cx.notify();
                                }))
                            })),
                    ),
            )
            })
            // Padding, Corner Radius, Shadow & Window Frame (Style tab)
            .when(self.sidebar_tab == SidebarTab::Style, |d| {
                d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(pad_hdr)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                chip(SharedString::from(pad_dec_id), "- 12".into(), false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings.padding =
                                            this.settings.padding.saturating_sub(12);
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                chip(SharedString::from(pad_inc_id), "+ 12".into(), false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings.padding =
                                            (this.settings.padding + 12).min(160);
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Corner radius stepper
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(rad_hdr)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                chip(SharedString::from(rad_dec_id), "- 4".into(), false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings.corner_radius =
                                            this.settings.corner_radius.saturating_sub(4);
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                chip(SharedString::from(rad_inc_id), "+ 4".into(), false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.settings.corner_radius =
                                            (this.settings.corner_radius + 4).min(40);
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Shadow + Inner border toggles
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(shd_hdr)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                chip(
                                    "toggle-shadow".into(),
                                    if self.settings.shadow_enabled {
                                        "Shadow: On"
                                    } else {
                                        "Shadow: Off"
                                    }
                                    .into(),
                                    self.settings.shadow_enabled,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.settings.shadow_enabled = !this.settings.shadow_enabled;
                                    this.rebuild_preview(Some(window));
                                    cx.notify();
                                })),
                            )
                            .child(
                                chip(SharedString::from(shd_dec_id), "-".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.settings.shadow_intensity =
                                            (this.settings.shadow_intensity - 0.15).max(0.0);
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                chip(SharedString::from(shd_inc_id), "+".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.settings.shadow_intensity =
                                            (this.settings.shadow_intensity + 0.15).min(1.0);
                                        this.settings.shadow_enabled = true;
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        chip(
                            "toggle-inner-border".into(),
                            if self.settings.inner_border {
                                "1px Inner Border: On"
                            } else {
                                "1px Inner Border: Off"
                            }
                            .into(),
                            self.settings.inner_border,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.settings.inner_border = !this.settings.inner_border;
                            this.rebuild_preview(Some(window));
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "toggle-window-frame".into(),
                            if self.settings.window_frame {
                                "Window Frame: On"
                            } else {
                                "Window Frame: Off"
                            }
                            .into(),
                            self.settings.window_frame,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.settings.window_frame = !this.settings.window_frame;
                            this.settings.enabled = true;
                            this.rebuild_preview(Some(window));
                            cx.notify();
                        })),
                    ),
            )
            })
            // Annotations & Auto-Blur Redactions list (Layers tab)
            .when(self.sidebar_tab == SidebarTab::Layers, |d| {
                d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child(SharedString::from(format!(
                                "Annotations ({})",
                                self.history.items().len()
                            ))),
                    )
                    .children(self.history.items().iter().enumerate().map(|(idx, ann)| {
                        let is_selected = self.selected_annotation == Some(idx);
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_2()
                            .py_1()
                            .rounded(px(6.0))
                            .bg(self.palette.surface_elevated)
                            .border_1()
                            .border_color(if is_selected {
                                self.palette.accent
                            } else {
                                self.palette.border
                            })
                            .text_xs()
                            .text_color(self.palette.text_primary)
                            .child(
                                div()
                                    .id(SharedString::from(format!("sel-ann-{idx}")))
                                    .flex_1()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.tool = StudioTool::Select;
                                        this.selected_annotation = Some(idx);
                                        this.move_drag = None;
                                        this.toast = Some(
                                            "Selected — drag to move, Delete to remove".into(),
                                        );
                                        this.rebuild_preview(Some(window));
                                        cx.notify();
                                    }))
                                    .child(SharedString::from(ann.summary())),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("del-ann-{idx}")))
                                    .px_1p5()
                                    .text_color(self.palette.danger)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.history.remove(idx) {
                                            this.move_drag = None;
                                            this.selected_annotation = match this.selected_annotation
                                            {
                                                Some(sel) if sel == idx => None,
                                                Some(sel) if sel > idx => Some(sel - 1),
                                                other => other,
                                            };
                                            this.rebuild_preview(Some(window));
                                            cx.notify();
                                        }
                                    }))
                                    .child("✕"),
                            )
                    })),
            )
            });

        let _ = PhysicalRect::new(0, 0, 1, 1);
        let _ = capture::logical_to_physical(1.0, 1.0);

        let wheel_bounds_cell = self.color_wheel_bounds.clone();
        let wheel_img = self.color_wheel_image.clone();
        let bar_bounds_cell = self.brightness_bar_bounds.clone();
        let bar_img = self.brightness_bar_image.clone();
        let wheel_hue = self.color_wheel_hue;
        let wheel_sat = self.color_wheel_sat;
        let wheel_val = self.color_wheel_val;
        let [ar, ag, ab, _] = self.active_color;
        let (hsl_h, hsl_s, hsl_l) = rgb_to_hsl(ar, ag, ab);
        let rgb_readout = format!("rgb({ar}, {ag}, {ab})");
        let hsl_readout = format!("hsl({hsl_h}, {hsl_s}%, {hsl_l}%)");
        let hex_display = if self.hex_input_active {
            format!("{}|", self.hex_input_buf)
        } else {
            self.hex_input_buf.clone()
        };

        div()
            .id("lumen-studio-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .cursor(CursorStyle::Arrow)
            .bg(rgb(0x0B0D12))
            .on_mouse_move(cx.listener(Self::on_canvas_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_canvas_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_canvas_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .child(center_canvas)
            .child(top_left_pill)
            .child(top_right_pill)
            .child(left_tool_rail)
            .when_some(self.hovered_tool, |d, (idx, label)| {
                d.child(
                    div()
                        .id("tool-hover-tooltip")
                        .absolute()
                        .left(px(64.0))
                        .top(px(74.0 + idx as f32 * 36.0 + 3.0))
                        .px_2p5()
                        .py_1()
                        .rounded(px(8.0))
                        .bg(self.palette.surface_elevated)
                        .border_1()
                        .border_color(self.palette.border)
                        .text_xs()
                        .text_color(self.palette.text_primary)
                        .child(label),
                )
            })
            .child(bottom_center_pill)
            .child(bottom_right_zoom_pill)
            .when(!self.sidebar_collapsed, |d| d.child(sidebar))
            .when(self.qr_open, |d| {
                let qr_text = self.qr_input_buf.clone();
                let qr_cursor = self.qr_cursor.min(qr_text.len());
                let qr_sel = self.qr_selection_range();
                let qr_active = self.qr_input_active;
                let qr_scroll_cell = self.qr_scroll_x.clone();
                let qr_bounds_cell = self.qr_input_bounds.clone();
                let qr_text_color = self.palette.text_primary;
                let qr_muted_color = self.palette.text_muted;
                let qr_accent_color = self.palette.accent;
                d.child(
                    div()
                        .id("qr-generator-popover")
                        .absolute()
                        .top(px(58.0))
                        .left(px(72.0))
                        .w(px(284.0))
                        .p_3()
                        .rounded(px(12.0))
                        .bg(self.palette.surface)
                        .border_1()
                        .border_color(self.palette.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(self.palette.text_primary)
                                        .child("QR Code"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            ghost_btn("qr-scan".into(), "Scan".into(), false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let codes =
                                                        crate::qr::decode_qr_rgba(&this.full_source);
                                                    if let Some(first) = codes.first() {
                                                        let joined = codes.join("\n");
                                                        let _ = copy_text_to_clipboard(&joined);
                                                        this.qr_input_buf = first
                                                            .trim()
                                                            .chars()
                                                            .take(200)
                                                            .collect();
                                                        this.qr_cursor = this.qr_input_buf.len();
                                                        this.qr_sel_anchor = Some(0);
                                                        this.qr_input_active = true;
                                                        this.toast = Some(format!(
                                                            "Scanned {} QR code(s) & copied",
                                                            codes.len()
                                                        ));
                                                    } else {
                                                        this.toast = Some(
                                                            "No QR code found in screenshot".into(),
                                                        );
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            ghost_btn("qr-paste".into(), "Paste".into(), false)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Ok(txt) =
                                                        capture::read_text_from_clipboard()
                                                    {
                                                        this.qr_input_active = true;
                                                        this.qr_insert_str(txt.trim());
                                                        cx.notify();
                                                    } else {
                                                        this.toast =
                                                            Some("Clipboard has no text".into());
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("qr-text-input")
                                .h(px(28.0))
                                .px_2()
                                .rounded(px(8.0))
                                .bg(self.palette.surface_elevated)
                                .border_1()
                                .border_color(if self.qr_input_active {
                                    self.palette.accent
                                } else {
                                    self.palette.border
                                })
                                .overflow_hidden()
                                .cursor(CursorStyle::IBeam)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.qr_input_active = true;
                                        if event.click_count >= 2 {
                                            this.qr_sel_anchor = Some(0);
                                            this.qr_cursor = this.qr_input_buf.len();
                                            this.qr_selecting = false;
                                        } else {
                                            let idx = this.qr_index_for_mouse_x(event.position.x, window);
                                            if event.modifiers.shift {
                                                if this.qr_sel_anchor.is_none() {
                                                    this.qr_sel_anchor = Some(this.qr_cursor);
                                                }
                                            } else {
                                                this.qr_sel_anchor = Some(idx);
                                            }
                                            this.qr_cursor = idx;
                                            this.qr_selecting = true;
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            qr_bounds_cell.set(Some(bounds));
                                            bounds
                                        },
                                        move |bounds, _, window, cx| {
                                            let is_empty = qr_text.is_empty();
                                            let display_str = if is_empty {
                                                "Type or paste URL / text...".to_owned()
                                            } else {
                                                qr_text.clone()
                                            };
                                            let run = gpui::TextRun {
                                                len: display_str.len(),
                                                font: window.text_style().font(),
                                                color: if is_empty {
                                                    qr_muted_color.into()
                                                } else {
                                                    qr_text_color.into()
                                                },
                                                background_color: None,
                                                underline: None,
                                                strikethrough: None,
                                            };
                                            let shaped = window.text_system().shape_line(
                                                display_str.into(),
                                                px(12.0),
                                                &[run],
                                                None,
                                            );
                                            let box_w = f32::from(bounds.size.width).max(1.0);
                                            let caret_x_abs = if is_empty {
                                                0.0
                                            } else {
                                                f32::from(shaped.x_for_index(qr_cursor))
                                            };
                                            let mut scroll_x = qr_scroll_cell.get();
                                            if caret_x_abs - scroll_x > box_w - 4.0 {
                                                scroll_x = (caret_x_abs - box_w + 8.0).max(0.0);
                                            } else if caret_x_abs - scroll_x < 0.0 {
                                                scroll_x = (caret_x_abs - 8.0).max(0.0);
                                            }
                                            qr_scroll_cell.set(scroll_x);

                                            if let Some((s, e)) = qr_sel {
                                                if !is_empty {
                                                    let x0 = (f32::from(shaped.x_for_index(s)) - scroll_x)
                                                        .clamp(0.0, box_w);
                                                    let x1 = (f32::from(shaped.x_for_index(e)) - scroll_x)
                                                        .clamp(0.0, box_w);
                                                    if x1 > x0 {
                                                        let sel_bounds = Bounds::new(
                                                            Point::new(
                                                                bounds.origin.x + px(x0),
                                                                bounds.origin.y + px(4.0),
                                                            ),
                                                            size(px(x1 - x0), bounds.size.height - px(8.0)),
                                                        );
                                                        window.paint_quad(gpui::fill(
                                                            sel_bounds,
                                                            gpui::rgba(0x38BDF84D),
                                                        ));
                                                    }
                                                }
                                            }

                                            let origin = Point::new(
                                                bounds.origin.x - px(scroll_x),
                                                bounds.origin.y + px(5.0),
                                            );
                                            let _ = shaped.paint(origin, px(16.0), window, cx);

                                            if qr_active {
                                                let cx_rel = (caret_x_abs - scroll_x).clamp(0.0, box_w - 1.5);
                                                let caret_bounds = Bounds::new(
                                                    Point::new(
                                                        bounds.origin.x + px(cx_rel),
                                                        bounds.origin.y + px(5.0),
                                                    ),
                                                    size(px(1.5), bounds.size.height - px(10.0)),
                                                );
                                                window.paint_quad(gpui::fill(
                                                    caret_bounds,
                                                    qr_accent_color,
                                                ));
                                            }
                                        },
                                    )
                                    .size_full(),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    ghost_btn("qr-stamp".into(), "Stamp".into(), true).on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.stamp_qr_on_canvas(window, cx);
                                        }),
                                    ),
                                )
                                .child(
                                    ghost_btn("qr-copy".into(), "Copy QR".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.copy_qr_to_clipboard(cx);
                                        }),
                                    ),
                                )
                                .child(
                                    ghost_btn("qr-pin".into(), "Pin QR".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.pin_qr_window(cx);
                                        }),
                                    ),
                                ),
                        ),
                )
            })
            .when(self.color_picker_open, |d| {
                d.child(
                    div()
                        .id("color-wheel-popover")
                        .absolute()
                        .bottom(px(64.0))
                        .left(px(72.0))
                        .w(px(208.0))
                        .p_3()
                        .rounded(px(10.0))
                        .bg(self.palette.surface)
                        .border_1()
                        .border_color(self.palette.border)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.color_wheel_dragging = false;
                                this.brightness_dragging = false;
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .id("color-wheel-surface")
                                .w(px(COLOR_WHEEL_SIZE as f32))
                                .h(px(COLOR_WHEEL_SIZE as f32))
                                .cursor(CursorStyle::Crosshair)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.hex_input_active = false;
                                        this.color_wheel_dragging = true;
                                        this.pick_wheel_color_at(event.position, window);
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_move(cx.listener(
                                    |this, event: &MouseMoveEvent, window, cx| {
                                        if this.color_wheel_dragging {
                                            cx.stop_propagation();
                                            this.pick_wheel_color_at(event.position, window);
                                            cx.notify();
                                        }
                                    },
                                ))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            wheel_bounds_cell.set(Some(bounds));
                                            bounds
                                        },
                                        move |_bounds, wheel_bounds, window, _| {
                                            if wheel_img.frame_count() > 0 {
                                                let _ = window.paint_image(
                                                    wheel_bounds,
                                                    Corners::all(px(0.0)),
                                                    wheel_img,
                                                    0,
                                                    false,
                                                );
                                            }
                                            let r = f32::from(wheel_bounds.size.width)
                                                .min(f32::from(wheel_bounds.size.height))
                                                * 0.5;
                                            let rad = wheel_hue.to_radians();
                                            let ix = f32::from(wheel_bounds.origin.x)
                                                + f32::from(wheel_bounds.size.width) * 0.5
                                                + rad.cos() * wheel_sat * r;
                                            let iy = f32::from(wheel_bounds.origin.y)
                                                + f32::from(wheel_bounds.size.height) * 0.5
                                                + rad.sin() * wheel_sat * r;
                                            let dot = Bounds::new(
                                                Point::new(px(ix - 4.0), px(iy - 4.0)),
                                                size(px(8.0), px(8.0)),
                                            );
                                            window.paint_quad(gpui::outline(
                                                dot,
                                                gpui::white(),
                                                gpui::BorderStyle::Solid,
                                            ));
                                        },
                                    )
                                    .size_full(),
                                ),
                        )
                        .child(
                            div()
                                .id("color-brightness-bar")
                                .w(px(COLOR_WHEEL_SIZE as f32))
                                .h(px(14.0))
                                .rounded(px(4.0))
                                .overflow_hidden()
                                .border_1()
                                .border_color(self.palette.border)
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.hex_input_active = false;
                                        this.brightness_dragging = true;
                                        this.pick_brightness_at(event.position, window);
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_move(cx.listener(
                                    |this, event: &MouseMoveEvent, window, cx| {
                                        if this.brightness_dragging {
                                            cx.stop_propagation();
                                            this.pick_brightness_at(event.position, window);
                                            cx.notify();
                                        }
                                    },
                                ))
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            bar_bounds_cell.set(Some(bounds));
                                            bounds
                                        },
                                        move |_bounds, bar_bounds, window, _| {
                                            if bar_img.frame_count() > 0 {
                                                let _ = window.paint_image(
                                                    bar_bounds,
                                                    Corners::all(px(0.0)),
                                                    bar_img,
                                                    0,
                                                    false,
                                                );
                                            }
                                            let tx = f32::from(bar_bounds.origin.x)
                                                + wheel_val
                                                    * (f32::from(bar_bounds.size.width) - 4.0)
                                                        .max(0.0);
                                            let thumb = Bounds::new(
                                                Point::new(px(tx), bar_bounds.origin.y),
                                                size(px(4.0), bar_bounds.size.height),
                                            );
                                            window.paint_quad(gpui::fill(thumb, gpui::white()));
                                        },
                                    )
                                    .size_full(),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("cw-hex-input")
                                        .flex_1()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.0))
                                        .bg(self.palette.surface_elevated)
                                        .border_1()
                                        .border_color(if self.hex_input_active {
                                            self.palette.accent
                                        } else {
                                            self.palette.border
                                        })
                                        .text_xs()
                                        .text_color(self.palette.text_primary)
                                        .cursor(CursorStyle::IBeam)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.hex_input_active = true;
                                            cx.notify();
                                        }))
                                        .child(SharedString::from(hex_display)),
                                )
                                .child(
                                    chip(
                                        "cw-white".into(),
                                        "W".into(),
                                        self.active_color == [248, 250, 252, 255],
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let rgba = [248, 250, 252, 255];
                                        this.apply_active_color(rgba, window);
                                        this.sync_wheel_from_rgba(rgba, Some(window));
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    chip(
                                        "cw-black".into(),
                                        "B".into(),
                                        self.active_color == [15, 23, 42, 255],
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let rgba = [15, 23, 42, 255];
                                        this.apply_active_color(rgba, window);
                                        this.sync_wheel_from_rgba(rgba, Some(window));
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    chip(
                                        "cw-copy-rgb".into(),
                                        SharedString::from(rgb_readout.clone()),
                                        false,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if copy_text_to_clipboard(&rgb_readout).is_ok() {
                                            this.toast = Some("Copied RGB".into());
                                            cx.notify();
                                        }
                                    })),
                                )
                                .child(
                                    chip(
                                        "cw-copy-hsl".into(),
                                        SharedString::from(hsl_readout.clone()),
                                        false,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if copy_text_to_clipboard(&hsl_readout).is_ok() {
                                            this.toast = Some("Copied HSL".into());
                                            cx.notify();
                                        }
                                    })),
                                ),
                        )
                        .when(!self.recent_colors.is_empty(), |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .children(self.recent_colors.clone().into_iter().enumerate().map(
                                        |(idx, rgba)| {
                                            let [rr, rg, rb, _] = rgba;
                                            let hex_col =
                                                ((rr as u32) << 16) | ((rg as u32) << 8) | (rb as u32);
                                            div()
                                                .id(SharedString::from(format!("cw-recent-{idx}")))
                                                .w(px(16.0))
                                                .h(px(16.0))
                                                .rounded(px(999.0))
                                                .bg(rgb(hex_col))
                                                .border_1()
                                                .border_color(self.palette.border)
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.apply_active_color(rgba, window);
                                                    this.sync_wheel_from_rgba(rgba, Some(window));
                                                    cx.notify();
                                                }))
                                        },
                                    )),
                            )
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_box_six_handle_hit_test_and_resize() {
        let (bx, by, bw, bh) = (100.0, 50.0, 200.0, 60.0);
        assert_eq!(
            hit_test_text_handle(94.0, 44.0, bx, by, bw, bh, 18.0),
            Some(TextHandle::TopLeft)
        );
        assert_eq!(
            hit_test_text_handle(306.0, 116.0, bx, by, bw, bh, 18.0),
            Some(TextHandle::BottomRight)
        );
        // Grabbing anywhere along left or right edge works (not just midpoint).
        assert_eq!(
            hit_test_text_handle(94.0, 72.0, bx, by, bw, bh, 18.0),
            Some(TextHandle::Left)
        );
        assert_eq!(
            hit_test_text_handle(306.0, 90.0, bx, by, bw, bh, 18.0),
            Some(TextHandle::Right)
        );
        assert_eq!(hit_test_text_handle(200.0, 80.0, bx, by, bw, bh, 18.0), None);

        // Left-edge drag anchors right edge and updates x + width cleanly.
        let left_state = ResizeTextState {
            handle: TextHandle::Left,
            origin_x: 100.0,
            anchor_right: 300.0,
            start_y: 80.0,
            start_scale: 2,
        };
        let (nx, nw, sc) = compute_text_resize(left_state, 60.0, 140.0, 1600.0);
        assert_eq!(nx, Some(60.0));
        assert_eq!(nw, 240.0);
        assert_eq!(sc, 2);

        // Top-left corner drag grows font scale when dragged upward and supports wide boxes.
        let tl_state = ResizeTextState {
            handle: TextHandle::TopLeft,
            origin_x: 100.0,
            anchor_right: 1300.0,
            start_y: 100.0,
            start_scale: 2,
        };
        let (nx, nw, sc) = compute_text_resize(tl_state, 100.0, 56.0, 1600.0);
        assert_eq!(nx, Some(100.0));
        assert_eq!(nw, 1200.0);
        assert_eq!(sc, 4);
    }

    #[test]
    fn canvas_layout_supports_auto_and_aspect_presets() {
        let mut s = BeautifySettings {
            enabled: true,
            ..Default::default()
        };
        let auto = compute_canvas_layout(800, 600, &s);
        assert_eq!(auto.canvas_w, 896);
        assert_eq!(auto.canvas_h, 696);
        assert_eq!(auto.card_x, 48);
        assert_eq!(auto.card_y, 48);

        s.aspect = AspectPreset::Ratio16x9;
        let hd = compute_canvas_layout(800, 600, &s);
        assert_eq!((hd.canvas_w, hd.canvas_h), (1920, 1080));
        assert!(hd.card_w <= 1920 - 96 && hd.card_h <= 1080 - 96);

        s.aspect = AspectPreset::Ratio1x1;
        let sq = compute_canvas_layout(800, 400, &s);
        assert_eq!(sq.canvas_w, sq.canvas_h);

        s.aspect = AspectPreset::Ratio4x3;
        let r43 = compute_canvas_layout(800, 600, &s);
        assert_eq!((r43.canvas_w, r43.canvas_h), (1600, 1200));

        s.aspect = AspectPreset::Ratio9x16;
        let r916 = compute_canvas_layout(400, 800, &s);
        assert_eq!((r916.canvas_w, r916.canvas_h), (1080, 1920));
    }

    #[test]
    fn sample_dominant_gradient_extracts_dark_and_accent_tones() {
        let mut img = RgbaImage::from_pixel(64, 64, Rgba([18, 22, 34, 255]));
        for y in 10..20 {
            for x in 10..20 {
                img.put_pixel(x, y, Rgba([240, 80, 120, 255]));
            }
        }
        let (dark, mid, accent) = sample_dominant_gradient(&img);
        assert!(dark[0] < 64 && dark[1] < 64);
        assert!(mid[0] >= dark[0]);
        assert!(accent[0] > accent[1]);
    }

    #[test]
    fn render_beautified_produces_expected_dimensions() {
        let src = RgbaImage::from_pixel(120, 80, Rgba([40, 120, 200, 255]));
        let settings = BeautifySettings {
            enabled: true,
            padding: 20,
            corner_radius: 10,
            ..Default::default()
        };
        let out = render_beautified(&src, &settings, &[]);
        assert_eq!(out.width(), 160);
        assert_eq!(out.height(), 120);
        assert_eq!(out.get_pixel(80, 60).0, [40, 120, 200, 255]);
    }

    #[test]
    fn map_point_to_source_matches_contain_layout() {
        // Test Auto preset with scaled preview layout.
        let full_w = 1800u32;
        let full_h = 1200u32;
        let preview_scale = 0.5f32;
        let settings = BeautifySettings {
            enabled: true,
            padding: 24,
            ..Default::default()
        };
        let layout = compute_canvas_layout(
            (full_w as f32 * preview_scale) as u32,
            (full_h as f32 * preview_scale) as u32,
            &settings,
        );
        // Box is wide so height constrains ObjectFit::Contain.
        let (bx, by, bw, bh) = (18.0f32, 70.0f32, 814.0f32, 652.0f32);
        let fit = (bw / layout.canvas_w as f32).min(bh / layout.canvas_h as f32);
        let disp_w = layout.canvas_w as f32 * fit;
        let disp_h = layout.canvas_h as f32 * fit;
        let disp_x = bx + (bw - disp_w) * 0.5;
        let disp_y = by + (bh - disp_h) * 0.5;

        let card_left = disp_x + layout.card_x as f32 * fit;
        let card_top = disp_y + layout.card_y as f32 * fit;
        let card_right = card_left + layout.card_w as f32 * fit;
        let card_bottom = card_top + layout.card_h as f32 * fit;

        let (x0, y0) =
            map_canvas_point_to_source(card_left, card_top, bx, by, bw, bh, &layout, full_w, full_h)
                .expect("top-left");
        assert!(x0.abs() < 0.5 && y0.abs() < 0.5);

        let (xc, yc) = map_canvas_point_to_source(
            (card_left + card_right) * 0.5,
            (card_top + card_bottom) * 0.5,
            bx,
            by,
            bw,
            bh,
            &layout,
            full_w,
            full_h,
        )
        .expect("center");
        assert!((xc - 900.0).abs() < 1.0 && (yc - 600.0).abs() < 1.0);

        let (x1, y1) = map_canvas_point_to_source(
            card_right,
            card_bottom,
            bx,
            by,
            bw,
            bh,
            &layout,
            full_w,
            full_h,
        )
        .expect("bottom-right");
        assert!((x1 - 1800.0).abs() < 0.5 && (y1 - 1200.0).abs() < 0.5);

        // Test 16:9 aspect preset.
        let hd_settings = BeautifySettings {
            aspect: AspectPreset::Ratio16x9,
            padding: 24,
            ..Default::default()
        };
        let hd_layout = compute_canvas_layout(900, 600, &hd_settings);
        let hd_fit = (bw / hd_layout.canvas_w as f32).min(bh / hd_layout.canvas_h as f32);
        let hd_dx = bx + (bw - hd_layout.canvas_w as f32 * hd_fit) * 0.5;
        let hd_dy = by + (bh - hd_layout.canvas_h as f32 * hd_fit) * 0.5;
        let hd_center_x = hd_dx + (hd_layout.card_x as f32 + hd_layout.card_w as f32 * 0.5) * hd_fit;
        let hd_center_y = hd_dy + (hd_layout.card_y as f32 + hd_layout.card_h as f32 * 0.5) * hd_fit;
        let (hc_x, hc_y) = map_canvas_point_to_source(
            hd_center_x,
            hd_center_y,
            bx,
            by,
            bw,
            bh,
            &hd_layout,
            full_w,
            full_h,
        )
        .expect("16:9 center");
        assert!((hc_x - 900.0).abs() < 1.0 && (hc_y - 600.0).abs() < 1.0);
    }

    #[test]
    fn transparent_background_and_window_chrome_render_cleanly() {
        let src = RgbaImage::from_pixel(160, 100, Rgba([50, 90, 140, 255]));
        let settings = BeautifySettings {
            enabled: true,
            gradient: GradientPreset::Transparent,
            padding: 32,
            corner_radius: 10,
            shadow_enabled: true,
            shadow_intensity: 0.5,
            window_frame: true,
            ..Default::default()
        };
        let out = render_beautified(&src, &settings, &[]);
        let chrome_h = window_chrome_height(100, &settings);
        assert!(chrome_h >= 22);
        assert_eq!(out.width(), 160 + 64);
        assert_eq!(out.height(), 100 + chrome_h + 64);
        // Far top-left corner should stay fully transparent.
        assert_eq!(out.get_pixel(0, 0).0[3], 0);
        // Inside the screenshot area should remain opaque.
        assert_eq!(out.get_pixel(out.width() / 2, out.height() / 2).0, [50, 90, 140, 255]);
    }

    #[test]
    fn cached_render_matches_uncached_and_invalidates_on_settings_change() {
        let mut src = RgbaImage::from_pixel(120, 80, Rgba([40, 120, 200, 255]));
        for y in 10..30 {
            for x in 10..40 {
                src.put_pixel(x, y, Rgba([240, 90, 110, 255]));
            }
        }
        let mut settings = BeautifySettings {
            gradient: GradientPreset::AutoMatch,
            padding: 24,
            corner_radius: 12,
            ..Default::default()
        };

        let expected = render_beautified(&src, &settings, &[]);
        let mut cache: BgCache = None;
        let cold = render_beautified_cached(&src, &settings, &[], &mut cache);
        let warm = render_beautified_cached(&src, &settings, &[], &mut cache);
        assert_eq!(cold.as_raw(), expected.as_raw());
        assert_eq!(warm.as_raw(), expected.as_raw());

        // Changing layout-affecting settings must rebuild the cached background.
        settings.padding = 40;
        settings.gradient = GradientPreset::NocturneViolet;
        let expected2 = render_beautified(&src, &settings, &[]);
        let cached2 = render_beautified_cached(&src, &settings, &[], &mut cache);
        assert_eq!(cached2.dimensions(), expected2.dimensions());
        assert_eq!(cached2.as_raw(), expected2.as_raw());
    }

    #[test]
    fn composite_over_blends_clips_and_copies_opaque_pixels() {
        let mut dst = RgbaImage::from_pixel(6, 4, Rgba([0, 0, 0, 255]));
        let mut src = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        src.put_pixel(1, 0, Rgba([255, 255, 255, 128]));
        src.put_pixel(2, 0, Rgba([200, 100, 50, 0]));

        // Overhangs the right edge (ox = 4 leaves only 2 columns) and bottom (oy = 2 leaves 2 rows).
        composite_over(&mut dst, &src, 4, 2);

        assert_eq!(dst.get_pixel(4, 2).0, [10, 20, 30, 255]);
        assert_eq!(dst.get_pixel(5, 2).0, [128, 128, 128, 255]);
        assert_eq!(dst.get_pixel(0, 0).0, [0, 0, 0, 255]);

        // Fully transparent source pixels leave the destination untouched.
        let mut dst2 = RgbaImage::from_pixel(4, 1, Rgba([7, 8, 9, 255]));
        let src2 = RgbaImage::from_pixel(1, 1, Rgba([200, 100, 50, 0]));
        composite_over(&mut dst2, &src2, 2, 0);
        assert_eq!(dst2.get_pixel(2, 0).0, [7, 8, 9, 255]);

        // Entirely out-of-bounds origin is a no-op rather than a panic.
        composite_over(&mut dst2, &src2, 99, 99);
    }
}
