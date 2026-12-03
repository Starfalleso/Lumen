use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Corners, CursorStyle, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, Render, RenderImage, SharedString, Window, WindowBounds, WindowOptions, canvas, div,
    prelude::*, px, rgb, size,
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
    Pen,
    Highlight,
    Text,
    Step,
    Spotlight,
    Blur,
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
const TOOLBAR_H: f32 = 78.0;
const SIDEBAR_W: f32 = 290.0;
const CANVAS_PAD: f32 = 18.0;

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
}

#[derive(Debug, Clone, Copy)]
struct MoveAnnotationDrag {
    index: usize,
    last_x: f32,
    last_y: f32,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy)]
struct ResizeTextDrag {
    index: usize,
    origin_x: f32,
    start_y: f32,
    start_scale: u32,
    width_only: bool,
    snapshot_saved: bool,
}

#[derive(Debug, Clone, Copy)]
struct EndpointDrag {
    index: usize,
    which: u8,
    snapshot_saved: bool,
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
    selected_annotation: Option<usize>,
    pending_text: Option<PendingText>,
    export_format: ExportImageFormat,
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
            selected_annotation: None,
            pending_text: None,
            export_format: ExportImageFormat::Png,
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
                } => Annotation::Rect {
                    x: x * sc,
                    y: y * sc,
                    w: w * sc,
                    h: h * sc,
                    color: *color,
                    thickness: (*thickness * sc).max(1.5),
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
                    } => Annotation::Rect {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
                        color,
                        thickness: (thickness * sc).max(1.5),
                    },
                    Annotation::Spotlight { x, y, w, h } => Annotation::Spotlight {
                        x: x * sc,
                        y: y * sc,
                        w: w * sc,
                        h: h * sc,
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
            list.push(Annotation::Text {
                x: pending.x * sc,
                y: pending.y * sc,
                text: if pending.buffer.is_empty() {
                    "TYPE...".to_owned()
                } else {
                    pending.buffer.clone()
                },
                color: self.active_color,
                scale: ((pending.scale as f32) * sc).round().max(1.0) as u32,
                max_width: pending.max_width.map(|mw| mw * sc),
            });
        }
        if let Some(sel_idx) = self.selected_annotation {
            if let Some(ann) = self.history.items().get(sel_idx) {
                let (bx, by, bw, bh) = ann.bounding_box();
                list.push(Annotation::Rect {
                    x: (bx - 6.0) * sc,
                    y: (by - 6.0) * sc,
                    w: (bw + 12.0) * sc,
                    h: (bh + 12.0) * sc,
                    color: [56, 189, 248, 220],
                    thickness: 1.5,
                });
                match ann {
                    Annotation::Text { .. } => {
                        // Right-edge wrap width handle
                        list.push(Annotation::Rect {
                            x: (bx + bw + 6.0) * sc - 5.0,
                            y: (by + bh * 0.5) * sc - 5.0,
                            w: 10.0,
                            h: 10.0,
                            color: [255, 255, 255, 255],
                            thickness: 2.5,
                        });
                        // Bottom-right corner font-size & width handle
                        list.push(Annotation::Rect {
                            x: (bx + bw + 6.0) * sc - 5.0,
                            y: (by + bh + 6.0) * sc - 5.0,
                            w: 10.0,
                            h: 10.0,
                            color: [56, 189, 248, 255],
                            thickness: 3.0,
                        });
                    }
                    Annotation::Arrow { x1, y1, x2, y2, .. }
                    | Annotation::Line { x1, y1, x2, y2, .. } => {
                        for (hx, hy) in [(*x1, *y1), (*x2, *y2)] {
                            list.push(Annotation::Rect {
                                x: hx * sc - 5.0,
                                y: hy * sc - 5.0,
                                w: 10.0,
                                h: 10.0,
                                color: [56, 189, 248, 255],
                                thickness: 2.5,
                            });
                        }
                    }
                    _ => {}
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
            TOOLBAR_H + CANVAS_PAD,
            (win_w - SIDEBAR_W - CANVAS_PAD * 2.0).max(1.0),
            (win_h - TOOLBAR_H - CANVAS_PAD * 2.0).max(1.0),
            &preview_layout,
            self.full_source.width(),
            self.full_source.height(),
        )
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
            StudioTool::Text => {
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
                Some(Annotation::Rect { .. }) => Some(3.5 * mult * scale),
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

    fn run_auto_blur_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match ocr::recognize_image(&self.full_source) {
            Ok(out) => {
                let secrets = ocr::detect_secret_boxes(&out.words);
                if secrets.is_empty() {
                    self.toast = Some("No emails, tokens, IPs, or user paths detected".into());
                } else {
                    let count = secrets.len();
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
                    self.history.push_many(anns);
                    self.toast = Some(format!("Auto-blurred {count} secret(s)"));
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
        if let Some(pending) = self.pending_text.take() {
            if !pending.buffer.trim().is_empty() {
                self.history.push(Annotation::Text {
                    x: pending.x,
                    y: pending.y,
                    text: pending.buffer,
                    color: self.active_color,
                    scale: pending.scale,
                    max_width: pending.max_width,
                });
                self.selected_annotation = self.history.items().len().checked_sub(1);
            }
            self.rebuild_preview(window);
        }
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
        let clamped = next_width.map(|w| w.clamp(80.0, 900.0));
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

    fn close_studio(&self, window: &mut Window) {
        win_window::release_mouse_capture();
        if self.preview_image.frame_count() > 0 {
            let _ = window.drop_image(self.preview_image.clone());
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
        if event.button != MouseButton::Left {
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
                        let handle_tol = 18.0 * self.stroke_scale();
                        let near_right = (sx - (bx + bw + 6.0)).abs() <= handle_tol
                            && (sy - (by + bh * 0.5)).abs() <= handle_tol;
                        let near_corner = (sx - (bx + bw + 6.0)).abs() <= handle_tol
                            && (sy - (by + bh + 6.0)).abs() <= handle_tol;
                        if near_right || near_corner {
                            self.resize_text_drag = Some(ResizeTextDrag {
                                index: sel_idx,
                                origin_x: bx,
                                start_y: sy,
                                start_scale: *scale,
                                width_only: near_right && !near_corner,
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
            | StudioTool::Spotlight
            | StudioTool::Blur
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
                            let handle_tol = 18.0 * self.stroke_scale();
                            let near_right = (sx - (bx + bw + 6.0)).abs() <= handle_tol
                                && (sy - (by + bh * 0.5)).abs() <= handle_tol;
                            let near_corner = (sx - (bx + bw + 6.0)).abs() <= handle_tol
                                && (sy - (by + bh + 6.0)).abs() <= handle_tol;
                            if near_right || near_corner {
                                let width_only = near_right && !near_corner;
                                self.resize_text_drag = Some(ResizeTextDrag {
                                    index: sel_idx,
                                    origin_x: bx,
                                    start_y: sy,
                                    start_scale: *scale,
                                    width_only,
                                    snapshot_saved: false,
                                });
                                self.toast = Some(if width_only {
                                    "Dragging edge — adjust text wrap width".into()
                                } else {
                                    "Dragging corner — adjust text box width & size".into()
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
                            });
                            self.toast = Some(
                                "Editing text — Enter to place, Esc to cancel".into(),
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
        if let Some(mut epd) = self.endpoint_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                if !epd.snapshot_saved {
                    self.history.save_undo_snapshot();
                    epd.snapshot_saved = true;
                }
                self.endpoint_drag = Some(epd);
                if let Some(ann) = self.history.get_mut(epd.index) {
                    ann.set_endpoint(epd.which, sx, sy);
                }
                self.mark_preview_dirty();
                cx.notify();
            }
            return;
        }

        if let Some(mut rtd) = self.resize_text_drag {
            if let Some((sx, sy)) = self.window_pos_to_source(event.position, window) {
                if !rtd.snapshot_saved {
                    self.history.save_undo_snapshot();
                    rtd.snapshot_saved = true;
                }
                let next_w = (sx - rtd.origin_x).clamp(80.0, 900.0);
                let next_scale = if rtd.width_only {
                    rtd.start_scale
                } else {
                    let scale_delta = ((sy - rtd.start_y) / 24.0).round() as i32;
                    (rtd.start_scale as i32 + scale_delta).clamp(1, 6) as u32
                };
                self.resize_text_drag = Some(rtd);
                self.text_box_width = Some(next_w);
                self.text_scale = next_scale;
                if let Some(Annotation::Text {
                    ref mut scale,
                    ref mut max_width,
                    ..
                }) = self.history.get_mut(rtd.index)
                {
                    if !rtd.width_only {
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
            if let Some(ref mut drag) = self.drag_shape {
                drag.curr_x = sx;
                drag.curr_y = sy;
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
        if event.button != MouseButton::Left {
            return;
        }
        win_window::release_mouse_capture();
        self.move_drag = None;
        self.resize_text_drag = None;
        self.endpoint_drag = None;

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
            drag.curr_x = sx;
            drag.curr_y = sy;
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
        if self.tool == StudioTool::Text {
            let min_x = drag.start_x.min(drag.curr_x);
            let min_y = drag.start_y.min(drag.curr_y);
            let w = (drag.curr_x - drag.start_x).abs();
            let h = (drag.curr_y - drag.start_y).abs();
            let (px, py, scale, max_width) = if w >= 36.0 && h >= 18.0 {
                let sc = ((h / 16.0).round().clamp(1.0, 6.0)) as u32;
                self.text_scale = sc;
                self.text_box_width = Some(w.clamp(80.0, 900.0));
                (min_x, min_y, sc, self.text_box_width)
            } else {
                (drag.start_x, drag.start_y, self.text_scale, self.text_box_width)
            };
            self.pending_text = Some(PendingText {
                x: px,
                y: py,
                buffer: String::new(),
                scale,
                max_width,
            });
            self.toast = Some("Type text (adjust Size/Width in sidebar), Enter to place, Esc to cancel".into());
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

        if self.pending_text.is_some() {
            match key {
                "escape" => {
                    self.pending_text = None;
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
                self.rebuild_preview(Some(window));
                cx.notify();
            }
            return;
        }
        if mods.control && key == "y" {
            if self.history.redo() {
                self.selected_annotation = None;
                self.move_drag = None;
                self.rebuild_preview(Some(window));
                cx.notify();
            }
            return;
        }
        if key == "delete" || key == "backspace" {
            if let Some(idx) = self.selected_annotation.take() {
                self.move_drag = None;
                if self.history.remove(idx) {
                    self.toast = None;
                    self.rebuild_preview(Some(window));
                    cx.notify();
                }
            }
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
        if key == "escape" || (mods.control && key == "w") {
            self.close_studio(window);
        }
    }
}

impl Render for StudioView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview_dirty {
            self.rebuild_preview(Some(window));
        }
        let tools = [
            (StudioTool::Select, "Select"),
            (StudioTool::Arrow, "Arrow"),
            (StudioTool::Line, "Line"),
            (StudioTool::Rect, "Rect"),
            (StudioTool::Pen, "Pen"),
            (StudioTool::Highlight, "Highlight"),
            (StudioTool::Text, "Text"),
            (StudioTool::Step, "Step"),
            (StudioTool::Spotlight, "Spotlight"),
            (StudioTool::Blur, "Blur"),
            (StudioTool::Crop, "Crop"),
        ];

        let strokes = [StrokePreset::Thin, StrokePreset::Medium, StrokePreset::Thick];

        let swatches: [(&'static str, [u8; 4], u32); 12] = [
            ("swatch-red", [248, 113, 113, 255], 0xF87171),
            ("swatch-orange", [251, 146, 60, 255], 0xFB923C),
            ("swatch-amber", [251, 191, 36, 255], 0xFBBF24),
            ("swatch-yellow", [253, 224, 71, 255], 0xFDE047),
            ("swatch-green", [52, 211, 153, 255], 0x34D399),
            ("swatch-cyan", [34, 211, 238, 255], 0x22D3EE),
            ("swatch-blue", [96, 165, 250, 255], 0x60A5FA),
            ("swatch-indigo", [129, 140, 248, 255], 0x818CF8),
            ("swatch-purple", [192, 132, 252, 255], 0xC084FC),
            ("swatch-pink", [244, 114, 182, 255], 0xF472B6),
            ("swatch-white", [248, 250, 252, 255], 0xF8FAFC),
            ("swatch-black", [15, 23, 42, 255], 0x0F172A),
        ];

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

        let toolbar = div()
            .h(px(TOOLBAR_H))
            .w_full()
            .px_3()
            .py_1p5()
            .bg(self.palette.surface)
            .border_b_1()
            .border_color(self.palette.border)
            .flex()
            .flex_col()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .children(tools.into_iter().map(|(tool, label)| {
                                chip(
                                    SharedString::from(format!("tool-{label}")),
                                    SharedString::from(label),
                                    self.tool == tool,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.commit_pending_text(Some(window));
                                    this.tool = tool;
                                    this.freehand_points.clear();
                                    this.endpoint_drag = None;
                                    this.resize_text_drag = None;
                                    if tool != StudioTool::Select {
                                        this.selected_annotation = None;
                                        this.move_drag = None;
                                        this.toast = None;
                                        this.rebuild_preview(Some(window));
                                    }
                                    cx.notify();
                                }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                chip("btn-autoblur".into(), "Auto-Blur Secrets".into(), false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_auto_blur_secrets(window, cx);
                                    })),
                            )
                            .child(
                                chip("btn-ocr-copy".into(), "Pull Text".into(), false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.run_ocr_copy(cx);
                                    }),
                                ),
                            )
                            .child(
                                chip("btn-undo".into(), "Undo".into(), false)
                                    .opacity(if self.history.can_undo() { 1.0 } else { 0.45 })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.history.undo() {
                                            this.selected_annotation = None;
                                            this.move_drag = None;
                                            this.endpoint_drag = None;
                                            this.resize_text_drag = None;
                                            this.rebuild_preview(Some(window));
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                chip("btn-redo".into(), "Redo".into(), false)
                                    .opacity(if self.history.can_redo() { 1.0 } else { 0.45 })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.history.redo() {
                                            this.selected_annotation = None;
                                            this.move_drag = None;
                                            this.endpoint_drag = None;
                                            this.resize_text_drag = None;
                                            this.rebuild_preview(Some(window));
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                chip("btn-studio-pin".into(), "Pin".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.export_pin(window, cx);
                                    }),
                                ),
                            )
                            .child(
                                chip(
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
                                chip("btn-studio-save".into(), "Save".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.export_save(window, cx);
                                    }),
                                ),
                            )
                            .child(
                                chip("btn-studio-copy".into(), "Copy".into(), true).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.export_copy(window, cx);
                                    }),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child("Color"),
                            )
                            .children(swatches.into_iter().map(|(id, rgba, hex_col)| {
                                let selected = self.active_color == rgba;
                                div()
                                    .id(id)
                                    .w(px(14.0))
                                    .h(px(14.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(hex_col))
                                    .border_2()
                                    .border_color(if selected {
                                        gpui::white()
                                    } else {
                                        self.palette.border
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.active_color = rgba;
                                        let mut changed = this.pending_text.is_some();
                                        if let Some(sel_idx) = this.selected_annotation {
                                            if this.history.items().get(sel_idx).is_some() {
                                                this.history.save_undo_snapshot();
                                                if let Some(ann) = this.history.get_mut(sel_idx) {
                                                    if ann.set_color(rgba) {
                                                        changed = true;
                                                    }
                                                }
                                            }
                                        }
                                        if changed {
                                            this.rebuild_preview(Some(window));
                                        }
                                        cx.notify();
                                    }))
                            }))
                            .child(div().w(px(10.0)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child("Stroke"),
                            )
                            .children(strokes.into_iter().map(|preset| {
                                chip(
                                    SharedString::from(format!("stroke-{}", preset.label())),
                                    SharedString::from(preset.label()),
                                    self.stroke_preset == preset,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_stroke_preset(preset, window);
                                    cx.notify();
                                }))
                            })),
                    )
                    .when(self.is_cropped, |d| {
                        d.child(
                            chip("btn-reset-crop".into(), "Reset Crop".into(), false).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.reset_crop(window);
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            );

        let canvas_cursor = match self.tool {
            StudioTool::Select => CursorStyle::Arrow,
            StudioTool::Text => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        };

        let img_bounds_cell = self.canvas_img_bounds.clone();
        let preview_prepaint = self.preview_image.clone();
        let preview_paint = self.preview_image.clone();
        let center_canvas = div()
            .id("studio-canvas")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .p(px(CANVAS_PAD))
            .bg(rgb(0x0B0D12))
            .flex()
            .items_center()
            .justify_center()
            .relative()
            .cursor(canvas_cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_canvas_mouse_down))
            .child(
                canvas(
                    move |bounds, _, _| {
                        let rendered_bounds = if preview_prepaint.frame_count() > 0 {
                            ObjectFit::Contain.get_bounds(bounds, preview_prepaint.size(0))
                        } else {
                            bounds
                        };
                        img_bounds_cell.set(Some(rendered_bounds));
                        rendered_bounds
                    },
                    move |_bounds, rendered_bounds, window, _| {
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
            )
            .when_some(self.toast.clone(), |d, msg| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(14.0))
                        .px_3()
                        .py_1()
                        .rounded(px(999.0))
                        .bg(self.palette.surface)
                        .border_1()
                        .border_color(self.palette.border)
                        .text_xs()
                        .text_color(self.palette.text_primary)
                        .child(SharedString::from(msg)),
                )
            });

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
            .w(px(SIDEBAR_W))
            .h_full()
            .p_3()
            .bg(self.palette.surface)
            .border_l_1()
            .border_color(self.palette.border)
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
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
            // One-click Style Presets (built-in + user-saved)
            .child(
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
            // Padding stepper
            .child(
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
            // Adjustable Text Box controls
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .pt_2()
                    .border_t_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Text Box Size")
                            .child(
                                div()
                                    .text_color(self.palette.text_primary)
                                    .child(SharedString::from(format!("{}x", self.text_scale))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                chip("txt-scale-dec".into(), "Smaller".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.adjust_text_scale(-1, window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                chip("txt-scale-inc".into(), "Larger".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.adjust_text_scale(1, window);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Box Width")
                            .child(
                                div()
                                    .text_color(self.palette.text_primary)
                                    .child(SharedString::from(match self.text_box_width {
                                        Some(w) => format!("{} px", w.round() as i32),
                                        None => "Auto".to_owned(),
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                chip("txt-w-dec".into(), "- 40".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        let base = this.text_box_width.unwrap_or(280.0);
                                        this.adjust_text_width(Some(base - 40.0), window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                chip("txt-w-inc".into(), "+ 40".into(), false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        let base = this.text_box_width.unwrap_or(240.0);
                                        this.adjust_text_width(Some(base + 40.0), window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                chip(
                                    "txt-w-auto".into(),
                                    "Auto".into(),
                                    self.text_box_width.is_none(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.adjust_text_width(None, window);
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            // Annotations & Auto-Blur Redactions list
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(self.palette.border)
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
            );

        let _ = PhysicalRect::new(0, 0, 1, 1);
        let _ = capture::logical_to_physical(1.0, 1.0);

        div()
            .id("lumen-studio-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::Arrow)
            .bg(self.palette.surface)
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(Self::on_canvas_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_canvas_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(center_canvas)
                    .child(sidebar),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
