use std::cmp::{max, min};

use image::{Rgba, RgbaImage, imageops::FilterType};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, FF_SWISS, FW_SEMIBOLD, GdiFlush, HDC,
    OUT_TT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::w;

/// Vector or redaction annotation stored in source-image pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum Annotation {
    Arrow {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 4],
        thickness: f32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [u8; 4],
        thickness: f32,
    },
    Pen {
        points: Vec<(f32, f32)>,
        color: [u8; 4],
        thickness: f32,
    },
    Highlight {
        points: Vec<(f32, f32)>,
        color: [u8; 4],
        thickness: f32,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [u8; 4],
        thickness: f32,
        filled: bool,
    },
    Ellipse {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [u8; 4],
        thickness: f32,
        filled: bool,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: [u8; 4],
        scale: u32,
        max_width: Option<f32>,
    },
    Callout {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: String,
        color: [u8; 4],
        scale: u32,
    },
    ImageStamp {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        image: RgbaImage,
        crisp: bool,
    },
    StepBadge {
        x: f32,
        y: f32,
        number: u32,
        color: [u8; 4],
        radius: f32,
    },
    Spotlight {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Magnify {
        cx: f32,
        cy: f32,
        radius: f32,
        zoom: f32,
    },
    Blur {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        block_size: u32,
        label: Option<String>,
    },
    Pixelate {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        block_size: u32,
    },
    SmartErase {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill_color: [u8; 4],
    },
}

impl Annotation {
    pub fn summary(&self) -> String {
        match self {
            Annotation::Arrow { .. } => "Arrow".to_owned(),
            Annotation::Line { .. } => "Line".to_owned(),
            Annotation::Pen { .. } => "Pen Stroke".to_owned(),
            Annotation::Highlight { .. } => "Highlight".to_owned(),
            Annotation::Rect { .. } => "Rectangle".to_owned(),
            Annotation::Ellipse { .. } => "Ellipse".to_owned(),
            Annotation::Text { text, .. } => format!("Text: \"{}\"", text),
            Annotation::Callout { text, .. } => format!("Callout: \"{}\"", text),
            Annotation::ImageStamp { crisp, .. } => {
                if *crisp {
                    "QR Code".to_owned()
                } else {
                    "Image Stamp".to_owned()
                }
            }
            Annotation::StepBadge { number, .. } => format!("Step #{number}"),
            Annotation::Spotlight { .. } => "Spotlight".to_owned(),
            Annotation::Magnify { .. } => "Magnify 2×".to_owned(),
            Annotation::Blur { label, .. } => match label {
                Some(l) => format!("Blur ({l})"),
                None => "Blur".to_owned(),
            },
            Annotation::Pixelate { .. } => "Pixelate".to_owned(),
            Annotation::SmartErase { .. } => "Smart Erase".to_owned(),
        }
    }

    pub fn hit_test(&self, px: f32, py: f32, tolerance: f32) -> bool {
        match self {
            Annotation::Arrow {
                x1,
                y1,
                x2,
                y2,
                thickness,
                ..
            }
            | Annotation::Line {
                x1,
                y1,
                x2,
                y2,
                thickness,
                ..
            } => dist_to_segment(px, py, *x1, *y1, *x2, *y2) <= (thickness * 0.5).max(tolerance),
            Annotation::Pen {
                points, thickness, ..
            }
            | Annotation::Highlight {
                points, thickness, ..
            } => dist_to_polyline(px, py, points) <= (thickness * 0.5).max(tolerance),
            Annotation::Rect { x, y, w, h, .. } | Annotation::Ellipse { x, y, w, h, .. } => {
                px >= x - tolerance
                    && px <= x + w + tolerance
                    && py >= y - tolerance
                    && py <= y + h + tolerance
            }
            Annotation::Text {
                x,
                y,
                text,
                scale,
                max_width,
                ..
            } => {
                let (rw, rh) = text_box_dimensions(text, *scale, *max_width);
                px >= x - 6.0 && px <= x + rw + 6.0 && py >= y - 6.0 && py <= y + rh + 6.0
            }
            Annotation::StepBadge { x, y, radius, .. } => {
                let dx = px - x;
                let dy = py - y;
                (dx * dx + dy * dy).sqrt() <= radius.max(10.0) + tolerance
            }
            Annotation::Spotlight { x, y, w, h }
            | Annotation::Blur { x, y, w, h, .. }
            | Annotation::Pixelate { x, y, w, h, .. }
            | Annotation::SmartErase { x, y, w, h, .. }
            | Annotation::Callout { x, y, w, h, .. }
            | Annotation::ImageStamp { x, y, w, h, .. } => {
                px >= x - 4.0 && px <= x + w + 4.0 && py >= y - 4.0 && py <= y + h + 4.0
            }
            Annotation::Magnify { cx, cy, radius, .. } => {
                ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() <= radius + tolerance
            }
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            Annotation::Arrow { x1, y1, x2, y2, .. }
            | Annotation::Line { x1, y1, x2, y2, .. } => {
                *x1 += dx;
                *y1 += dy;
                *x2 += dx;
                *y2 += dy;
            }
            Annotation::Pen { points, .. } | Annotation::Highlight { points, .. } => {
                for (px, py) in points.iter_mut() {
                    *px += dx;
                    *py += dy;
                }
            }
            Annotation::Rect { x, y, .. }
            | Annotation::Ellipse { x, y, .. }
            | Annotation::Text { x, y, .. }
            | Annotation::Callout { x, y, .. }
            | Annotation::ImageStamp { x, y, .. }
            | Annotation::StepBadge { x, y, .. }
            | Annotation::Spotlight { x, y, .. }
            | Annotation::Blur { x, y, .. }
            | Annotation::Pixelate { x, y, .. }
            | Annotation::SmartErase { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Annotation::Magnify { cx, cy, .. } => {
                *cx += dx;
                *cy += dy;
            }
        }
    }

    pub fn bounding_box(&self) -> (f32, f32, f32, f32) {
        match self {
            Annotation::Arrow {
                x1,
                y1,
                x2,
                y2,
                thickness,
                ..
            }
            | Annotation::Line {
                x1,
                y1,
                x2,
                y2,
                thickness,
                ..
            } => {
                let pad = (thickness * 2.0).max(8.0);
                let min_x = x1.min(*x2) - pad;
                let min_y = y1.min(*y2) - pad;
                let max_x = x1.max(*x2) + pad;
                let max_y = y1.max(*y2) + pad;
                (min_x, min_y, (max_x - min_x).max(4.0), (max_y - min_y).max(4.0))
            }
            Annotation::Pen {
                points, thickness, ..
            }
            | Annotation::Highlight {
                points, thickness, ..
            } => {
                if points.is_empty() {
                    return (0.0, 0.0, 4.0, 4.0);
                }
                let mut min_x = f32::MAX;
                let mut min_y = f32::MAX;
                let mut max_x = f32::MIN;
                let mut max_y = f32::MIN;
                for &(px, py) in points {
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px);
                    max_y = max_y.max(py);
                }
                let pad = (*thickness * 0.5).max(4.0);
                (
                    min_x - pad,
                    min_y - pad,
                    (max_x - min_x + pad * 2.0).max(4.0),
                    (max_y - min_y + pad * 2.0).max(4.0),
                )
            }
            Annotation::Rect { x, y, w, h, .. }
            | Annotation::Ellipse { x, y, w, h, .. }
            | Annotation::Callout { x, y, w, h, .. }
            | Annotation::ImageStamp { x, y, w, h, .. }
            | Annotation::Spotlight { x, y, w, h }
            | Annotation::Blur { x, y, w, h, .. }
            | Annotation::Pixelate { x, y, w, h, .. }
            | Annotation::SmartErase { x, y, w, h, .. } => {
                (*x, *y, (*w).max(4.0), (*h).max(4.0))
            }
            Annotation::Magnify { cx, cy, radius, .. } => {
                let r = radius.max(12.0);
                (cx - r, cy - r, r * 2.0, r * 2.0)
            }
            Annotation::Text {
                x,
                y,
                text,
                scale,
                max_width,
                ..
            } => {
                let (rw, rh) = text_box_dimensions(text, *scale, *max_width);
                (*x, *y, rw, rh)
            }
            Annotation::StepBadge { x, y, radius, .. } => {
                let r = radius.max(10.0);
                (x - r, y - r, r * 2.0, r * 2.0)
            }
        }
    }

    pub fn set_color(&mut self, new_color: [u8; 4]) -> bool {
        match self {
            Annotation::Arrow { color, .. }
            | Annotation::Line { color, .. }
            | Annotation::Pen { color, .. }
            | Annotation::Highlight { color, .. }
            | Annotation::Rect { color, .. }
            | Annotation::Ellipse { color, .. }
            | Annotation::Text { color, .. }
            | Annotation::Callout { color, .. }
            | Annotation::StepBadge { color, .. } => {
                *color = new_color;
                true
            }
            Annotation::SmartErase { fill_color, .. } => {
                *fill_color = new_color;
                true
            }
            Annotation::Spotlight { .. }
            | Annotation::Blur { .. }
            | Annotation::Pixelate { .. }
            | Annotation::Magnify { .. }
            | Annotation::ImageStamp { .. } => false,
        }
    }

    pub fn set_thickness(&mut self, new_thickness: f32) -> bool {
        let t = new_thickness.max(1.0);
        match self {
            Annotation::Arrow { thickness, .. }
            | Annotation::Line { thickness, .. }
            | Annotation::Rect { thickness, .. }
            | Annotation::Ellipse { thickness, .. }
            | Annotation::Pen { thickness, .. }
            | Annotation::Highlight { thickness, .. } => {
                *thickness = t;
                true
            }
            _ => false,
        }
    }

    pub fn set_endpoint(&mut self, which: u8, nx: f32, ny: f32) -> bool {
        match self {
            Annotation::Arrow { x1, y1, x2, y2, .. }
            | Annotation::Line { x1, y1, x2, y2, .. } => {
                if which == 0 {
                    *x1 = nx;
                    *y1 = ny;
                } else {
                    *x2 = nx;
                    *y2 = ny;
                }
                true
            }
            _ => false,
        }
    }

    pub fn set_filled(&mut self, next_filled: bool) -> bool {
        match self {
            Annotation::Rect { filled, .. } | Annotation::Ellipse { filled, .. } => {
                *filled = next_filled;
                true
            }
            _ => false,
        }
    }

    pub fn is_box_resizable(&self) -> bool {
        matches!(
            self,
            Annotation::Rect { .. }
                | Annotation::Ellipse { .. }
                | Annotation::Callout { .. }
                | Annotation::ImageStamp { .. }
                | Annotation::Spotlight { .. }
                | Annotation::Blur { .. }
                | Annotation::Pixelate { .. }
                | Annotation::SmartErase { .. }
                | Annotation::Magnify { .. }
        )
    }

    pub fn set_rect_bounds(&mut self, nx: f32, ny: f32, nw: f32, nh: f32) -> bool {
        match self {
            Annotation::Rect { x, y, w, h, .. }
            | Annotation::Ellipse { x, y, w, h, .. }
            | Annotation::Callout { x, y, w, h, .. }
            | Annotation::ImageStamp { x, y, w, h, .. }
            | Annotation::Spotlight { x, y, w, h }
            | Annotation::Blur { x, y, w, h, .. }
            | Annotation::Pixelate { x, y, w, h, .. }
            | Annotation::SmartErase { x, y, w, h, .. } => {
                *x = nx;
                *y = ny;
                *w = nw.max(8.0);
                *h = nh.max(8.0);
                true
            }
            Annotation::Magnify { cx, cy, radius, .. } => {
                *cx = nx + nw * 0.5;
                *cy = ny + nh * 0.5;
                *radius = (nw.max(nh) * 0.5).max(16.0);
                true
            }
            _ => false,
        }
    }
}

/// Constrains a drag endpoint relative to `(start_x, start_y)`.
/// When `snap_45_deg` is true (arrows/lines), snaps to the nearest 45° angle.
/// Otherwise snaps to a 1:1 square/circle preserving the drag quadrant.
pub fn constrain_drag_point(
    start_x: f32,
    start_y: f32,
    curr_x: f32,
    curr_y: f32,
    snap_45_deg: bool,
) -> (f32, f32) {
    let dx = curr_x - start_x;
    let dy = curr_y - start_y;
    if snap_45_deg {
        let dist = dx.hypot(dy);
        if dist < 1e-3 {
            return (curr_x, curr_y);
        }
        let step = std::f32::consts::FRAC_PI_4;
        let angle = (dy.atan2(dx) / step).round() * step;
        (start_x + dist * angle.cos(), start_y + dist * angle.sin())
    } else {
        let side = dx.abs().max(dy.abs());
        let sx = if dx < 0.0 { -side } else { side };
        let sy = if dy < 0.0 { -side } else { side };
        (start_x + sx, start_y + sy)
    }
}

/// Undo/redo stack for non-destructive screenshot annotations.
#[derive(Debug, Clone, Default)]
pub struct AnnotationHistory {
    items: Vec<Annotation>,
    undo_stack: Vec<Vec<Annotation>>,
    redo_stack: Vec<Vec<Annotation>>,
}

impl AnnotationHistory {
    pub fn items(&self) -> &[Annotation] {
        &self.items
    }

    pub fn save_undo_snapshot(&mut self) {
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
    }

    pub fn get_mut(&mut self, idx: usize) -> Option<&mut Annotation> {
        self.items.get_mut(idx)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn push(&mut self, ann: Annotation) {
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.push(ann);
    }

    pub fn push_many(&mut self, anns: Vec<Annotation>) {
        if anns.is_empty() {
            return;
        }
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.extend(anns);
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.remove(index);
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.items.clone());
        self.items = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.items.clone());
        self.items = next;
        true
    }

    pub fn next_step_number(&self) -> u32 {
        let max_num = self
            .items
            .iter()
            .filter_map(|a| match a {
                Annotation::StepBadge { number, .. } => Some(*number),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        max_num + 1
    }
}

/// Renders all annotations cleanly onto a cloned `RgbaImage`.
pub fn apply_annotations(base: &RgbaImage, annotations: &[Annotation]) -> RgbaImage {
    let mut out = base.clone();
    if annotations.is_empty() {
        return out;
    }

    // Pass 1: blur/pixelate/smart-erase redactions so subsequent highlights stay crisp above them.
    for ann in annotations {
        match ann {
            Annotation::Blur {
                x,
                y,
                w,
                h,
                block_size,
                ..
            } => {
                blur_rect(&mut out, *x, *y, *w, *h, (*block_size).max(4));
            }
            Annotation::Pixelate {
                x,
                y,
                w,
                h,
                block_size,
            } => {
                pixelate_rect(&mut out, *x, *y, *w, *h, (*block_size).max(6));
            }
            Annotation::SmartErase {
                x,
                y,
                w,
                h,
                fill_color,
            } => {
                fill_smart_erase(&mut out, *x, *y, *w, *h, *fill_color);
            }
            _ => {}
        }
    }

    // Pass 2: spotlight dimming outside highlighted spotlight rectangles.
    let spotlights: Vec<(f32, f32, f32, f32)> = annotations
        .iter()
        .filter_map(|a| match a {
            Annotation::Spotlight { x, y, w, h } => Some((*x, *y, *w, *h)),
            _ => None,
        })
        .collect();
    if !spotlights.is_empty() {
        apply_spotlight_dim(&mut out, &spotlights);
    }

    // Pass 2.5: translucent highlighter strokes (single-pass per stroke so overlap stays uniform).
    for ann in annotations {
        if let Annotation::Highlight {
            points,
            color,
            thickness,
        } = ann
        {
            draw_highlight_polyline(&mut out, points, *color, *thickness);
        }
    }

    let has_magnify = annotations
        .iter()
        .any(|a| matches!(a, Annotation::Magnify { .. }));
    let magnify_src = if has_magnify { Some(out.clone()) } else { None };

    // Pass 3: crisp vector shapes, arrows, lines, pen strokes, step badges, magnify, and text.
    for ann in annotations {
        match ann {
            Annotation::Rect {
                x,
                y,
                w,
                h,
                color,
                thickness,
                filled,
            } => {
                if *filled {
                    draw_rect_filled(&mut out, *x, *y, *w, *h, *color);
                }
                draw_rect_outline(&mut out, *x, *y, *w, *h, *color, *thickness);
            }
            Annotation::Ellipse {
                x,
                y,
                w,
                h,
                color,
                thickness,
                filled,
            } => {
                if *filled {
                    draw_ellipse_filled(&mut out, *x, *y, *w, *h, *color);
                }
                draw_ellipse_outline(&mut out, *x, *y, *w, *h, *color, *thickness);
            }
            Annotation::ImageStamp {
                x,
                y,
                w,
                h,
                image,
                crisp,
            } => {
                draw_image_stamp(&mut out, *x, *y, *w, *h, image, *crisp);
            }
            Annotation::Arrow {
                x1,
                y1,
                x2,
                y2,
                color,
                thickness,
            } => {
                draw_arrow(&mut out, *x1, *y1, *x2, *y2, *color, *thickness);
            }
            Annotation::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                thickness,
            } => {
                draw_line_segment(&mut out, *x1, *y1, *x2, *y2, *color, *thickness);
            }
            Annotation::Pen {
                points,
                color,
                thickness,
            } => {
                draw_polyline(&mut out, points, *color, *thickness);
            }
            Annotation::StepBadge {
                x,
                y,
                number,
                color,
                radius,
            } => {
                draw_step_badge(&mut out, *x, *y, *number, *color, *radius);
            }
            Annotation::Magnify {
                cx,
                cy,
                radius,
                zoom,
            } => {
                if let Some(ref src) = magnify_src {
                    draw_magnify_lens(&mut out, src, *cx, *cy, *radius, *zoom);
                }
            }
            Annotation::Text {
                x,
                y,
                text,
                color,
                scale,
                max_width,
            } => {
                draw_text_callout(&mut out, *x, *y, text, *color, (*scale).max(1), *max_width);
            }
            Annotation::Callout {
                x,
                y,
                w,
                h,
                text,
                color,
                scale,
            } => {
                draw_speech_callout(&mut out, *x, *y, *w, *h, text, *color, (*scale).max(1));
            }
            Annotation::Spotlight { .. }
            | Annotation::Blur { .. }
            | Annotation::Pixelate { .. }
            | Annotation::SmartErase { .. }
            | Annotation::Highlight { .. } => {}
        }
    }

    out
}

/// Samples the average opaque pixel color around the immediate perimeter of `(x, y, w, h)` for Smart Erase.
pub fn sample_perimeter_color(img: &RgbaImage, x: f32, y: f32, w: f32, h: f32) -> [u8; 4] {
    let iw = img.width() as i32;
    let ih = img.height() as i32;
    if iw <= 0 || ih <= 0 {
        return [255, 255, 255, 255];
    }
    let x0 = (x.floor() as i32 - 2).clamp(0, iw - 1);
    let y0 = (y.floor() as i32 - 2).clamp(0, ih - 1);
    let x1 = ((x + w).ceil() as i32 + 1).clamp(0, iw - 1);
    let y1 = ((y + h).ceil() as i32 + 1).clamp(0, ih - 1);

    let mut sr = 0u64;
    let mut sg = 0u64;
    let mut sb = 0u64;
    let mut count = 0u64;
    for px in x0..=x1 {
        for &py in &[y0, y1] {
            let p = img.get_pixel(px as u32, py as u32).0;
            sr += p[0] as u64;
            sg += p[1] as u64;
            sb += p[2] as u64;
            count += 1;
        }
    }
    for py in y0..=y1 {
        for &px in &[x0, x1] {
            let p = img.get_pixel(px as u32, py as u32).0;
            sr += p[0] as u64;
            sg += p[1] as u64;
            sb += p[2] as u64;
            count += 1;
        }
    }
    if count == 0 {
        return [255, 255, 255, 255];
    }
    [
        (sr / count) as u8,
        (sg / count) as u8,
        (sb / count) as u8,
        255,
    ]
}

fn blur_rect(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, block_size: u32) {
    let x0 = max(0, x.floor() as i32);
    let y0 = max(0, y.floor() as i32);
    let x1 = min(img.width() as i32, (x + w).ceil() as i32);
    let y1 = min(img.height() as i32, (y + h).ceil() as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    let radius = ((block_size / 2) as i32).clamp(3, 18);
    let mut cur: Vec<[u8; 4]> = Vec::with_capacity(rw * rh);
    for py in y0..y1 {
        for px in x0..x1 {
            cur.push(img.get_pixel(px as u32, py as u32).0);
        }
    }
    let mut tmp = cur.clone();
    for _pass in 0..2 {
        for row in 0..rh {
            for col in 0..rw {
                let c0 = (col as i32 - radius).max(0) as usize;
                let c1 = (col as i32 + radius).min(rw as i32 - 1) as usize;
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut sa = 0u32;
                let cnt = (c1 - c0 + 1) as u32;
                for c in c0..=c1 {
                    let p = cur[row * rw + c];
                    sr += p[0] as u32;
                    sg += p[1] as u32;
                    sb += p[2] as u32;
                    sa += p[3] as u32;
                }
                tmp[row * rw + col] = [
                    (sr / cnt) as u8,
                    (sg / cnt) as u8,
                    (sb / cnt) as u8,
                    (sa / cnt) as u8,
                ];
            }
        }
        for row in 0..rh {
            for col in 0..rw {
                let r0 = (row as i32 - radius).max(0) as usize;
                let r1 = (row as i32 + radius).min(rh as i32 - 1) as usize;
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut sa = 0u32;
                let cnt = (r1 - r0 + 1) as u32;
                for r in r0..=r1 {
                    let p = tmp[r * rw + col];
                    sr += p[0] as u32;
                    sg += p[1] as u32;
                    sb += p[2] as u32;
                    sa += p[3] as u32;
                }
                cur[row * rw + col] = [
                    (sr / cnt) as u8,
                    (sg / cnt) as u8,
                    (sb / cnt) as u8,
                    (sa / cnt) as u8,
                ];
            }
        }
    }
    for row in 0..rh {
        for col in 0..rw {
            img.put_pixel((x0 + col as i32) as u32, (y0 + row as i32) as u32, Rgba(cur[row * rw + col]));
        }
    }
}

fn fill_smart_erase(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, fill_color: [u8; 4]) {
    let x0 = max(0, x.floor() as i32);
    let y0 = max(0, y.floor() as i32);
    let x1 = min(img.width() as i32, (x + w).ceil() as i32);
    let y1 = min(img.height() as i32, (y + h).ceil() as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            img.put_pixel(px as u32, py as u32, Rgba(fill_color));
        }
    }
}

fn draw_ellipse_filled(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    let rx = (w * 0.5).max(1.0);
    let ry = (h * 0.5).max(1.0);
    let cx = x + rx;
    let cy = y + ry;
    let scale = (2.0 * rx * ry) / (rx + ry);
    let fill_color = [color[0], color[1], color[2], ((color[3] as f32) * 0.42).round() as u8];
    let min_x = x.floor() as i32;
    let min_y = y.floor() as i32;
    let max_x = (x + w).ceil() as i32;
    let max_y = (y + h).ceil() as i32;
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let dx = (px as f32 + 0.5) - cx;
            let dy = (py as f32 + 0.5) - cy;
            let norm = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
            let signed_dist = (norm - 1.0) * scale;
            let cov = (0.7 - signed_dist).clamp(0.0, 1.0);
            if cov > 0.001 {
                blend_pixel(img, px, py, fill_color, cov);
            }
        }
    }
}

fn draw_rect_filled(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    let fill_color = [color[0], color[1], color[2], ((color[3] as f32) * 0.42).round() as u8];
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x + w).ceil() as i32;
    let y1 = (y + h).ceil() as i32;
    for py in max(0, y0)..min(img.height() as i32, y1) {
        for px in max(0, x0)..min(img.width() as i32, x1) {
            blend_pixel(img, px, py, fill_color, 1.0);
        }
    }
}

fn draw_image_stamp(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    stamp: &RgbaImage,
    crisp: bool,
) {
    let tw = w.round().max(4.0) as u32;
    let th = h.round().max(4.0) as u32;
    if stamp.width() == 0 || stamp.height() == 0 {
        return;
    }
    let filter = if crisp {
        FilterType::Nearest
    } else {
        FilterType::Triangle
    };
    let resized = if stamp.width() == tw && stamp.height() == th {
        std::borrow::Cow::Borrowed(stamp)
    } else {
        std::borrow::Cow::Owned(image::imageops::resize(stamp, tw, th, filter))
    };
    let ox = x.round() as i32;
    let oy = y.round() as i32;
    for sy in 0..th as i32 {
        let dy = oy + sy;
        if dy < 0 || dy >= img.height() as i32 {
            continue;
        }
        for sx in 0..tw as i32 {
            let dx = ox + sx;
            if dx < 0 || dx >= img.width() as i32 {
                continue;
            }
            let sp = resized.get_pixel(sx as u32, sy as u32).0;
            if sp[3] > 0 {
                blend_pixel(img, dx, dy, sp, 1.0);
            }
        }
    }
}

fn draw_speech_callout(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: &str,
    color: [u8; 4],
    scale: u32,
) {
    let bw = w.max(48.0);
    let bh = h.max(32.0);
    let tail_h = (bh * 0.22).clamp(10.0, 22.0);
    let body_h = (bh - tail_h).max(22.0);
    let radius = 10.0f32.min(bw * 0.25).min(body_h * 0.4);
    let fill = [15, 23, 42, 235];

    // Rounded body
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x + bw).ceil() as i32;
    let y1 = (y + body_h).ceil() as i32;
    for py in max(0, y0 - 2)..min(img.height() as i32, y1 + 2) {
        for px in max(0, x0 - 2)..min(img.width() as i32, x1 + 2) {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let cx = fx.clamp(x + radius, x + bw - radius);
            let cy = fy.clamp(y + radius, y + body_h - radius);
            let d = (fx - cx).hypot(fy - cy) - radius;
            if d <= 0.5 {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                blend_pixel(img, px, py, fill, cov);
            }
            let border_dist = d.abs();
            if border_dist <= 1.8 {
                let bcov = (1.8 - border_dist).clamp(0.0, 1.0);
                blend_pixel(img, px, py, color, bcov);
            }
        }
    }

    // Bottom-left pointer tail
    let tx0 = x + (bw * 0.16).max(12.0);
    let tx1 = (tx0 + 18.0).min(x + bw - 10.0);
    let tip_x = x + (bw * 0.10).max(8.0);
    let ty_top = y + body_h - 1.0;
    let ty_bot = y + bh;
    for py in max(0, ty_top.floor() as i32)..min(img.height() as i32, ty_bot.ceil() as i32 + 1) {
        let t = ((py as f32 + 0.5 - ty_top) / (ty_bot - ty_top).max(1.0)).clamp(0.0, 1.0);
        let lx = tx0 + (tip_x - tx0) * t;
        let rx = tx1 + (tip_x - tx1) * t;
        for px in max(0, lx.floor() as i32 - 2)..min(img.width() as i32, rx.ceil() as i32 + 2) {
            let fx = px as f32 + 0.5;
            if fx >= lx && fx <= rx {
                blend_pixel(img, px, py, fill, 1.0);
            }
            if (fx - lx).abs() <= 1.4 || (fx - rx).abs() <= 1.4 {
                blend_pixel(img, px, py, color, 1.0);
            }
        }
    }

    if !text.trim().is_empty() {
        draw_text_callout(
            img,
            x + 10.0,
            y + 6.0,
            text,
            [248, 250, 252, 255],
            scale,
            Some((bw - 20.0).max(40.0)),
        );
    }
}

fn draw_ellipse_outline(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
    thickness: f32,
) {
    let rx = (w * 0.5).max(1.0);
    let ry = (h * 0.5).max(1.0);
    let cx = x + rx;
    let cy = y + ry;
    let half_t = (thickness * 0.5).max(0.5);
    let scale = (2.0 * rx * ry) / (rx + ry);

    let min_x = (x - half_t - 2.0).floor() as i32;
    let min_y = (y - half_t - 2.0).floor() as i32;
    let max_x = (x + w + half_t + 2.0).ceil() as i32;
    let max_y = (y + h + half_t + 2.0).ceil() as i32;

    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let dx = (px as f32 + 0.5) - cx;
            let dy = (py as f32 + 0.5) - cy;
            let norm = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
            let dist = ((norm - 1.0) * scale).abs();
            let cov = (half_t + 0.7 - dist).clamp(0.0, 1.0);
            if cov > 0.001 {
                blend_pixel(img, px, py, color, cov);
            }
        }
    }
}

fn draw_magnify_lens(
    img: &mut RgbaImage,
    src: &RgbaImage,
    cx: f32,
    cy: f32,
    radius: f32,
    zoom: f32,
) {
    let r = radius.max(12.0);
    let z = zoom.max(1.1);
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    if sw <= 0 || sh <= 0 {
        return;
    }

    let min_x = (cx - r - 4.0).floor() as i32;
    let min_y = (cy - r - 4.0).floor() as i32;
    let max_x = (cx + r + 4.0).ceil() as i32;
    let max_y = (cy + r + 4.0).ceil() as i32;

    for py in min_y..=max_y {
        for px in min_x..=max_x {
            if px < 0 || py < 0 || px >= img.width() as i32 || py >= img.height() as i32 {
                continue;
            }
            let dx = (px as f32 + 0.5) - cx;
            let dy = (py as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r {
                let sx = (cx + dx / z).clamp(0.0, (sw - 1) as f32);
                let sy = (cy + dy / z).clamp(0.0, (sh - 1) as f32);
                let x0 = sx.floor() as i32;
                let y0 = sy.floor() as i32;
                let x1 = (x0 + 1).min(sw - 1);
                let y1 = (y0 + 1).min(sh - 1);
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;

                let p00 = src.get_pixel(x0 as u32, y0 as u32).0;
                let p10 = src.get_pixel(x1 as u32, y0 as u32).0;
                let p01 = src.get_pixel(x0 as u32, y1 as u32).0;
                let p11 = src.get_pixel(x1 as u32, y1 as u32).0;

                let mut sampled = [0u8; 4];
                for c in 0..4 {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    sampled[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                let cov = (r - dist).clamp(0.0, 1.0);
                blend_pixel(img, px, py, sampled, cov);
            }
            let ring_dist = (dist - r).abs();
            let white_cov = (1.5 - ring_dist).clamp(0.0, 1.0);
            if white_cov > 0.001 {
                blend_pixel(img, px, py, [248, 250, 252, 255], white_cov);
            }
            let outer_dist = (dist - (r + 1.8)).abs();
            let dark_cov = (1.0 - outer_dist).clamp(0.0, 1.0);
            if dark_cov > 0.001 {
                blend_pixel(img, px, py, [15, 23, 42, 180], dark_cov);
            }
        }
    }
}

fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, color: [u8; 4], coverage: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let alpha = ((color[3] as f32 / 255.0) * coverage).clamp(0.0, 1.0);
    if alpha <= 0.001 {
        return;
    }
    let dst = img.get_pixel_mut(x as u32, y as u32);
    let inv = 1.0 - alpha;
    dst.0[0] = (color[0] as f32 * alpha + dst.0[0] as f32 * inv).round() as u8;
    dst.0[1] = (color[1] as f32 * alpha + dst.0[1] as f32 * inv).round() as u8;
    dst.0[2] = (color[2] as f32 * alpha + dst.0[2] as f32 * inv).round() as u8;
    dst.0[3] = ((alpha + (dst.0[3] as f32 / 255.0) * inv) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
}

fn pixelate_rect(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, block_size: u32) {
    let iw = img.width() as i32;
    let ih = img.height() as i32;
    let x0 = (x.floor() as i32).clamp(0, iw);
    let y0 = (y.floor() as i32).clamp(0, ih);
    let x1 = ((x + w).ceil() as i32).clamp(0, iw);
    let y1 = ((y + h).ceil() as i32).clamp(0, ih);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let bs = block_size as i32;
    let mut by = y0;
    while by < y1 {
        let bh = min(by + bs, y1);
        let mut bx = x0;
        while bx < x1 {
            let bw = min(bx + bs, x1);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for py in by..bh {
                for px in bx..bw {
                    let p = img.get_pixel(px as u32, py as u32).0;
                    sum[0] += p[0] as u64;
                    sum[1] += p[1] as u64;
                    sum[2] += p[2] as u64;
                    sum[3] += p[3] as u64;
                    count += 1;
                }
            }
            if count > 0 {
                let avg = Rgba([
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                    (sum[3] / count) as u8,
                ]);
                for py in by..bh {
                    for px in bx..bw {
                        img.put_pixel(px as u32, py as u32, avg);
                    }
                }
            }
            bx += bs;
        }
        by += bs;
    }
}

fn apply_spotlight_dim(img: &mut RgbaImage, spotlights: &[(f32, f32, f32, f32)]) {
    let w = img.width();
    let h = img.height();
    for y in 0..h {
        let yf = y as f32 + 0.5;
        for x in 0..w {
            let xf = x as f32 + 0.5;
            let inside = spotlights
                .iter()
                .any(|&(sx, sy, sw, sh)| xf >= sx && xf <= sx + sw && yf >= sy && yf <= sy + sh);
            if !inside {
                let px = img.get_pixel_mut(x, y);
                px.0[0] = (px.0[0] as f32 * 0.35).round() as u8;
                px.0[1] = (px.0[1] as f32 * 0.35).round() as u8;
                px.0[2] = (px.0[2] as f32 * 0.35).round() as u8;
            }
        }
    }
}

fn draw_rect_outline(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
    thickness: f32,
) {
    let half = (thickness * 0.5).max(0.5);
    let x0 = (x - half - 1.0).floor() as i32;
    let y0 = (y - half - 1.0).floor() as i32;
    let x1 = (x + w + half + 1.0).ceil() as i32;
    let y1 = (y + h + half + 1.0).ceil() as i32;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            if fx < x - half - 1.0 || fx > x + w + half + 1.0 || fy < y - half - 1.0 || fy > y + h + half + 1.0 {
                continue;
            }
            let dx_outer = (x - fx).max(0.0).max(fx - (x + w));
            let dy_outer = (y - fy).max(0.0).max(fy - (y + h));
            let outside_dist = (dx_outer * dx_outer + dy_outer * dy_outer).sqrt();

            let inside_dist = (fx - x).min(x + w - fx).min(fy - y).min(y + h - fy);
            let dist_to_border = if outside_dist > 0.0 {
                outside_dist
            } else {
                inside_dist.abs()
            };
            let cov = (half + 0.5 - dist_to_border).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov);
            }
        }
    }
}

fn dist_to_segment(px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-5 {
        return ((px - x1).powi(2) + (py - y1).powi(2)).sqrt();
    }
    let t = (((px - x1) * dx + (py - y1) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = x1 + t * dx;
    let proj_y = y1 + t * dy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

fn dist_to_polyline(px: f32, py: f32, points: &[(f32, f32)]) -> f32 {
    if points.is_empty() {
        return f32::MAX;
    }
    if points.len() == 1 {
        let (x0, y0) = points[0];
        return ((px - x0).powi(2) + (py - y0).powi(2)).sqrt();
    }
    let mut best = f32::MAX;
    for win in points.windows(2) {
        let d = dist_to_segment(px, py, win[0].0, win[0].1, win[1].0, win[1].1);
        if d < best {
            best = d;
        }
    }
    best
}

fn draw_line_segment(
    img: &mut RgbaImage,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    color: [u8; 4],
    thickness: f32,
) {
    let radius = (thickness * 0.5).max(0.8);
    let pad = radius.ceil() as i32 + 2;
    let min_x = x1.min(x2).floor() as i32 - pad;
    let max_x = x1.max(x2).ceil() as i32 + pad;
    let min_y = y1.min(y2).floor() as i32 - pad;
    let max_y = y1.max(y2).ceil() as i32 + pad;

    for py in max(0, min_y)..min(img.height() as i32, max_y + 1) {
        for px in max(0, min_x)..min(img.width() as i32, max_x + 1) {
            let d = dist_to_segment(px as f32 + 0.5, py as f32 + 0.5, x1, y1, x2, y2);
            let cov = (radius + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov);
            }
        }
    }
}

fn draw_polyline(
    img: &mut RgbaImage,
    points: &[(f32, f32)],
    color: [u8; 4],
    thickness: f32,
) {
    if points.is_empty() {
        return;
    }
    if points.len() == 1 {
        draw_line_segment(img, points[0].0, points[0].1, points[0].0, points[0].1, color, thickness);
        return;
    }
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for &(px, py) in points {
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let radius = (thickness * 0.5).max(0.8);
    let pad = radius.ceil() as i32 + 2;
    let x0 = max(0, min_x.floor() as i32 - pad);
    let y0 = max(0, min_y.floor() as i32 - pad);
    let x1 = min(img.width() as i32, max_x.ceil() as i32 + pad + 1);
    let y1 = min(img.height() as i32, max_y.ceil() as i32 + pad + 1);

    for py in y0..y1 {
        for px in x0..x1 {
            let d = dist_to_polyline(px as f32 + 0.5, py as f32 + 0.5, points);
            let cov = (radius + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov);
            }
        }
    }
}

fn draw_highlight_polyline(
    img: &mut RgbaImage,
    points: &[(f32, f32)],
    color: [u8; 4],
    thickness: f32,
) {
    if points.is_empty() {
        return;
    }
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for &(px, py) in points {
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let radius = (thickness * 0.5).max(4.0);
    let pad = radius.ceil() as i32 + 2;
    let x0 = max(0, min_x.floor() as i32 - pad);
    let y0 = max(0, min_y.floor() as i32 - pad);
    let x1 = min(img.width() as i32, max_x.ceil() as i32 + pad + 1);
    let y1 = min(img.height() as i32, max_y.ceil() as i32 + pad + 1);

    for py in y0..y1 {
        for px in x0..x1 {
            let d = dist_to_polyline(px as f32 + 0.5, py as f32 + 0.5, points);
            let cov = (radius + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov * 0.36);
            }
        }
    }
}

fn draw_arrow(
    img: &mut RgbaImage,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    color: [u8; 4],
    thickness: f32,
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }

    let ux = dx / len;
    let uy = dy / len;
    let max_head = (len * 0.45).max(4.0);
    let head_len = (thickness * 4.2).min(max_head).max(4.0);
    let head_half_w = head_len * 0.58;
    let shaft_end_x = x2 - ux * (head_len * 0.72);
    let shaft_end_y = y2 - uy * (head_len * 0.72);

    let radius = (thickness * 0.5).max(0.8);
    let min_x = x1.min(x2).floor() as i32 - head_len as i32 - 4;
    let max_x = x1.max(x2).ceil() as i32 + head_len as i32 + 4;
    let min_y = y1.min(y2).floor() as i32 - head_len as i32 - 4;
    let max_y = y1.max(y2).ceil() as i32 + head_len as i32 + 4;

    let base_x = x2 - ux * head_len;
    let base_y = y2 - uy * head_len;
    let left_x = base_x - uy * head_half_w;
    let left_y = base_y + ux * head_half_w;
    let right_x = base_x + uy * head_half_w;
    let right_y = base_y - ux * head_half_w;

    for py in max(0, min_y)..min(img.height() as i32, max_y + 1) {
        for px in max(0, min_x)..min(img.width() as i32, max_x + 1) {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;

            let seg_d = dist_to_segment(fx, fy, x1, y1, shaft_end_x, shaft_end_y);
            let shaft_cov = (radius + 0.5 - seg_d).clamp(0.0, 1.0);

            let tri_cov = triangle_coverage(fx, fy, x2, y2, left_x, left_y, right_x, right_y);
            let cov = shaft_cov.max(tri_cov);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn triangle_coverage(
    px: f32,
    py: f32,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    cx: f32,
    cy: f32,
) -> f32 {
    let cross = |x1: f32, y1: f32, x2: f32, y2: f32, qx: f32, qy: f32| {
        (x2 - x1) * (qy - y1) - (y2 - y1) * (qx - x1)
    };
    let d1 = cross(ax, ay, bx, by, px, py);
    let d2 = cross(bx, by, cx, cy, px, py);
    let d3 = cross(cx, cy, ax, ay, px, py);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    if !(has_neg && has_pos) {
        return 1.0;
    }
    let edge_dist = dist_to_segment(px, py, ax, ay, bx, by)
        .min(dist_to_segment(px, py, bx, by, cx, cy))
        .min(dist_to_segment(px, py, cx, cy, ax, ay));
    (0.7 - edge_dist).clamp(0.0, 1.0)
}

fn draw_step_badge(
    img: &mut RgbaImage,
    cx: f32,
    cy: f32,
    number: u32,
    color: [u8; 4],
    radius: f32,
) {
    let r = radius.max(10.0);
    let min_x = (cx - r - 3.0).floor() as i32;
    let max_x = (cx + r + 3.0).ceil() as i32;
    let min_y = (cy - r - 3.0).floor() as i32;
    let max_y = (cy + r + 3.0).ceil() as i32;

    for py in max(0, min_y)..min(img.height() as i32, max_y + 1) {
        for px in max(0, min_x)..min(img.width() as i32, max_x + 1) {
            let dx = (px as f32 + 0.5) - cx;
            let dy = (py as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r - 1.5 {
                blend_pixel(img, px, py, color, 1.0);
            } else if dist <= r {
                blend_pixel(img, px, py, [255, 255, 255, 255], 1.0);
            } else if dist <= r + 1.0 {
                blend_pixel(img, px, py, [255, 255, 255, 255], (r + 1.0 - dist).clamp(0.0, 1.0));
            }
        }
    }

    let label = number.to_string();
    let font_px = (r * 1.15).round().max(12.0) as i32;
    let box_x = (cx - r).round() as i32;
    let box_y = (cy - r).round() as i32;
    let box_d = (r * 2.0).round() as i32;
    if !gdi_draw_text_into(
        img,
        box_x,
        box_y,
        box_d,
        box_d,
        &label,
        font_px,
        [255, 255, 255, 255],
        true,
    ) {
        let scale = (r / 7.5).round().max(1.0) as u32;
        let text_w = measure_text_width(&label, scale) as f32;
        let text_h = (7 * scale) as f32;
        draw_bitmap_text(
            img,
            (cx - text_w * 0.5).round() as i32,
            (cy - text_h * 0.5).round() as i32,
            &label,
            [255, 255, 255, 255],
            scale,
        );
    }
}

/// Wraps `text` cleanly into lines that fit within optional outer box `max_width`.
pub fn wrap_text_lines(text: &str, scale: u32, max_width: Option<f32>) -> Vec<String> {
    let s = scale.max(1);
    let max_chars = max_width.map(|mw| {
        let pad_x = (8 * s) as f32;
        let inner = (mw - pad_x * 2.0).max((4 * 6 * s) as f32);
        ((inner / (6 * s) as f32).floor() as usize).max(4)
    });

    let mut out = Vec::new();
    for raw_para in text.split('\n') {
        let Some(limit) = max_chars else {
            out.push(raw_para.to_owned());
            continue;
        };
        let mut curr = String::new();
        for word in raw_para.split_whitespace() {
            let word_len = word.chars().count();
            if curr.is_empty() {
                if word_len <= limit {
                    curr.push_str(word);
                } else {
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        chunk.push(ch);
                        if chunk.chars().count() >= limit {
                            out.push(std::mem::take(&mut chunk));
                        }
                    }
                    curr = chunk;
                }
            } else if curr.chars().count() + 1 + word_len <= limit {
                curr.push(' ');
                curr.push_str(word);
            } else {
                out.push(std::mem::take(&mut curr));
                if word_len <= limit {
                    curr.push_str(word);
                } else {
                    let mut chunk = String::new();
                    for ch in word.chars() {
                        chunk.push(ch);
                        if chunk.chars().count() >= limit {
                            out.push(std::mem::take(&mut chunk));
                        }
                    }
                    curr = chunk;
                }
            }
        }
        out.push(curr);
    }

    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn text_font_px(scale: u32) -> i32 {
    (scale.clamp(1, 6) as i32) * 8 + 8
}

fn create_segoe_font(font_px: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe {
        CreateFontW(
            -font_px.max(8),
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn gdi_measure_text(text: &str, font_px: i32, max_inner_w: Option<i32>) -> Option<(i32, i32)> {
    let hdc = unsafe { CreateCompatibleDC(HDC::default()) };
    if hdc.is_invalid() {
        return None;
    }
    let hfont = create_segoe_font(font_px);
    if hfont.is_invalid() {
        unsafe {
            let _ = DeleteDC(hdc);
        }
        return None;
    }
    let old_font = unsafe { SelectObject(hdc, hfont) };

    let mut wide: Vec<u16> = if text.is_empty() {
        " ".encode_utf16().collect()
    } else {
        text.encode_utf16().collect()
    };
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: max_inner_w.unwrap_or(2048).max(40),
        bottom: 0,
    };
    let mut flags = DT_CALCRECT | DT_LEFT | DT_NOPREFIX;
    if max_inner_w.is_some() {
        flags |= DT_WORDBREAK;
    }
    let drawn = unsafe { DrawTextW(hdc, &mut wide, &mut rect, flags) };

    unsafe {
        SelectObject(hdc, old_font);
        let _ = DeleteObject(hfont);
        let _ = DeleteDC(hdc);
    }
    if drawn <= 0 {
        None
    } else {
        Some((
            (rect.right - rect.left).max(font_px / 2),
            (rect.bottom - rect.top).max(font_px),
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn gdi_draw_text_into(
    img: &mut RgbaImage,
    dst_x: i32,
    dst_y: i32,
    box_w: i32,
    box_h: i32,
    text: &str,
    font_px: i32,
    color: [u8; 4],
    centered: bool,
) -> bool {
    if box_w <= 0 || box_h <= 0 || text.is_empty() {
        return false;
    }
    let hdc = unsafe { CreateCompatibleDC(HDC::default()) };
    if hdc.is_invalid() {
        return false;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: box_w,
            biHeight: -box_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp = unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Ok(hbmp) = hbmp else {
        unsafe {
            let _ = DeleteDC(hdc);
        }
        return false;
    };
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(hdc);
        }
        return false;
    }

    let hfont = create_segoe_font(font_px);
    if hfont.is_invalid() {
        unsafe {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(hdc);
        }
        return false;
    }

    unsafe {
        std::ptr::write_bytes(bits, 0, (box_w as usize) * (box_h as usize) * 4);
        let old_bmp = SelectObject(hdc, hbmp);
        let old_font = SelectObject(hdc, hfont);
        let _ = SetTextColor(hdc, COLORREF(0x00FF_FFFF));
        let _ = SetBkMode(hdc, TRANSPARENT);

        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: box_w,
            bottom: box_h,
        };
        let flags = if centered {
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX
        };
        let res = DrawTextW(hdc, &mut wide, &mut rect, flags);
        let _ = GdiFlush();

        if res > 0 {
            let slice =
                std::slice::from_raw_parts(bits as *const u8, (box_w as usize) * (box_h as usize) * 4);
            for py in 0..box_h {
                for px in 0..box_w {
                    let off = ((py * box_w + px) as usize) * 4;
                    let cov_u8 = slice[off].max(slice[off + 1]).max(slice[off + 2]);
                    if cov_u8 > 0 {
                        blend_pixel(img, dst_x + px, dst_y + py, color, cov_u8 as f32 / 255.0);
                    }
                }
            }
        }

        SelectObject(hdc, old_font);
        SelectObject(hdc, old_bmp);
        let _ = DeleteObject(hfont);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        res > 0
    }
}

fn text_box_dimensions(text: &str, scale: u32, max_width: Option<f32>) -> (f32, f32) {
    let s = scale.clamp(1, 6);
    let font_px = text_font_px(s);
    let pad_x = (font_px / 2).max(10);
    let pad_y = (font_px / 3).max(7);
    let max_inner = max_width.map(|mw| (mw.round() as i32 - pad_x * 2).max(font_px * 2));

    if let Some((tw, th)) = gdi_measure_text(text, font_px, max_inner) {
        let rw = max_width
            .map(|mw| (mw.round() as i32).max(tw + pad_x * 2))
            .unwrap_or(tw + pad_x * 2)
            .max(font_px * 2 + pad_x * 2);
        let rh = th + pad_y * 2;
        return (rw as f32, rh as f32);
    }

    let b_pad_x = (8 * s) as i32;
    let b_pad_y = (5 * s) as i32;
    let lines = wrap_text_lines(text, s, max_width);
    let content_w = lines
        .iter()
        .map(|l| measure_text_width(l, s))
        .max()
        .unwrap_or(0) as i32;
    let min_w = (4 * 6 * s) as i32 + b_pad_x * 2;
    let rw = max_width
        .map(|mw| (mw.round() as i32).max(content_w + b_pad_x * 2))
        .unwrap_or(content_w + b_pad_x * 2)
        .max(min_w);
    let line_step = (9 * s) as i32;
    let rh = (lines.len().max(1) as i32 - 1) * line_step + (7 * s) as i32 + b_pad_y * 2;
    (rw as f32, rh as f32)
}

fn draw_text_callout(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    text: &str,
    color: [u8; 4],
    scale: u32,
    max_width: Option<f32>,
) {
    if text.trim().is_empty() {
        return;
    }
    let s = scale.clamp(1, 6);
    let font_px = text_font_px(s);
    let pad_x = (font_px / 2).max(10);
    let pad_y = (font_px / 3).max(7);
    let (fw, fh) = text_box_dimensions(text, s, max_width);

    let rx = x.round() as i32;
    let ry = y.round() as i32;
    let rw = fw.round() as i32;
    let rh = fh.round() as i32;

    for py in ry..(ry + rh) {
        for px in rx..(rx + rw) {
            blend_pixel(img, px, py, [18, 20, 26, 225], 1.0);
        }
    }
    draw_rect_outline(img, rx as f32, ry as f32, rw as f32, rh as f32, color, 1.5);

    if !gdi_draw_text_into(
        img,
        rx + pad_x,
        ry + pad_y,
        (rw - pad_x * 2).max(4),
        (rh - pad_y * 2).max(4),
        text,
        font_px,
        color,
        false,
    ) {
        let b_pad_x = (8 * s) as i32;
        let b_pad_y = (5 * s) as i32;
        let lines = wrap_text_lines(text, s, max_width);
        let line_step = (9 * s) as i32;
        for (idx, line) in lines.iter().enumerate() {
            draw_bitmap_text(
                img,
                rx + b_pad_x,
                ry + b_pad_y + idx as i32 * line_step,
                line,
                color,
                s,
            );
        }
    }
}

fn measure_text_width(text: &str, scale: u32) -> u32 {
    let chars = text.chars().count() as u32;
    if chars == 0 {
        0
    } else {
        (chars * 6 - 1) * scale
    }
}

fn draw_bitmap_text(
    img: &mut RgbaImage,
    start_x: i32,
    start_y: i32,
    text: &str,
    color: [u8; 4],
    scale: u32,
) {
    let mut cursor_x = start_x;
    let step = (6 * scale) as i32;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (row_idx, &bits) in rows.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..(scale as i32) {
                        for sx in 0..(scale as i32) {
                            blend_pixel(
                                img,
                                cursor_x + col * scale as i32 + sx,
                                start_y + row_idx as i32 * scale as i32 + sy,
                                color,
                                1.0,
                            );
                        }
                    }
                }
            }
        }
        cursor_x += step;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        ':' => [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        ' ' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_history_undo_redo_and_step_numbering() {
        let mut hist = AnnotationHistory::default();
        assert_eq!(hist.next_step_number(), 1);
        hist.push(Annotation::StepBadge {
            x: 10.0,
            y: 10.0,
            number: 1,
            color: [255, 0, 0, 255],
            radius: 14.0,
        });
        assert_eq!(hist.next_step_number(), 2);
        hist.push(Annotation::Rect {
            x: 20.0,
            y: 20.0,
            w: 40.0,
            h: 30.0,
            color: [0, 255, 0, 255],
            thickness: 2.0,
            filled: false,
        });
        assert_eq!(hist.items().len(), 2);
        assert!(hist.undo());
        assert_eq!(hist.items().len(), 1);
        assert!(hist.redo());
        assert_eq!(hist.items().len(), 2);
        assert!(hist.remove(0));
        assert_eq!(hist.items().len(), 1);
        assert!(hist.undo());
        assert_eq!(hist.items().len(), 2);
    }

    #[test]
    fn apply_annotations_blurs_and_spotlights_correctly() {
        let mut img = RgbaImage::from_pixel(40, 40, Rgba([200, 200, 200, 255]));
        for x in 0..8 {
            img.put_pixel(x, 0, Rgba([255, 0, 0, 255]));
        }
        let anns = vec![
            Annotation::Blur {
                x: 0.0,
                y: 0.0,
                w: 8.0,
                h: 8.0,
                block_size: 8,
                label: Some("Secret".into()),
            },
            Annotation::Spotlight {
                x: 20.0,
                y: 20.0,
                w: 15.0,
                h: 15.0,
            },
        ];
        let out = apply_annotations(&img, &anns);
        // Outside spotlight should be dimmed (~35%).
        let dim_px = out.get_pixel(15, 15).0;
        assert!(dim_px[0] < 90);
        // Inside spotlight should retain full brightness.
        let bright_px = out.get_pixel(25, 25).0;
        assert_eq!(bright_px[0], 200);
    }

    #[test]
    fn short_and_long_arrows_never_panic() {
        let img = RgbaImage::from_pixel(140, 140, Rgba([20, 24, 32, 255]));
        let lengths = [0.0f32, 1.0, 2.0, 6.0, 10.0, 20.0, 26.0, 100.0];
        for len in lengths {
            let ann = Annotation::Arrow {
                x1: 12.0,
                y1: 12.0,
                x2: 12.0 + len * 0.8,
                y2: 12.0 + len * 0.6,
                color: [248, 113, 113, 255],
                thickness: 4.5,
            };
            let out = apply_annotations(&img, &[ann]);
            if len >= 6.0 {
                let changed = out
                    .pixels()
                    .any(|p| p.0[0] > 30);
                assert!(changed, "arrow of length {len} should paint pixels");
            }
        }

        // Near-edge diagonal arrow should not overflow or panic.
        let edge_ann = Annotation::Arrow {
            x1: 2.0,
            y1: 2.0,
            x2: 138.0,
            y2: 138.0,
            color: [96, 165, 250, 255],
            thickness: 9.0,
        };
        let edge_out = apply_annotations(&img, &[edge_ann]);
        assert!(edge_out.pixels().any(|p| p.0[2] > 100));
    }

    #[test]
    fn hit_test_and_translate_work_for_annotations() {
        let mut arrow = Annotation::Arrow {
            x1: 10.0,
            y1: 20.0,
            x2: 110.0,
            y2: 20.0,
            color: [255, 0, 0, 255],
            thickness: 4.0,
        };
        assert!(arrow.hit_test(60.0, 25.0, 12.0));
        assert!(!arrow.hit_test(60.0, 60.0, 12.0));
        arrow.translate(15.0, -5.0);
        assert!(arrow.hit_test(120.0, 15.0, 8.0));

        let mut rect = Annotation::Rect {
            x: 30.0,
            y: 40.0,
            w: 50.0,
            h: 25.0,
            color: [0, 255, 0, 255],
            thickness: 3.0,
            filled: false,
        };
        assert!(rect.hit_test(45.0, 50.0, 8.0));
        rect.translate(-10.0, 10.0);
        let (rx, ry, rw, rh) = rect.bounding_box();
        assert_eq!((rx, ry, rw, rh), (20.0, 50.0, 50.0, 25.0));

        let mut badge = Annotation::StepBadge {
            x: 50.0,
            y: 50.0,
            number: 1,
            color: [255, 255, 0, 255],
            radius: 14.0,
        };
        assert!(badge.hit_test(58.0, 52.0, 6.0));
        badge.translate(5.0, 5.0);
        assert!(badge.hit_test(55.0, 55.0, 2.0));

        let mut text = Annotation::Text {
            x: 10.0,
            y: 10.0,
            text: "HELLO".into(),
            color: [255, 255, 255, 255],
            scale: 2,
            max_width: None,
        };
        assert!(text.hit_test(25.0, 16.0, 6.0));
        text.translate(20.0, 10.0);
        assert!(text.hit_test(35.0, 25.0, 6.0));

        let mut blur = Annotation::Blur {
            x: 100.0,
            y: 100.0,
            w: 40.0,
            h: 20.0,
            block_size: 8,
            label: None,
        };
        assert!(blur.hit_test(120.0, 110.0, 6.0));
        blur.translate(-20.0, 5.0);
        assert!(blur.hit_test(90.0, 110.0, 6.0));
    }

    #[test]
    fn text_wrapping_and_bounding_box_adjust_with_width_and_scale() {
        let lines = wrap_text_lines("one two three four five", 2, Some(150.0));
        assert!(lines.len() >= 2, "expected wrapped lines, got {lines:?}");

        let mut ann = Annotation::Text {
            x: 20.0,
            y: 30.0,
            text: "one two three four five".into(),
            color: [248, 113, 113, 255],
            scale: 2,
            max_width: Some(150.0),
        };
        let (_, _, w_small, h_small) = ann.bounding_box();
        assert!(w_small >= 150.0);
        assert!(h_small > 40.0);

        if let Annotation::Text {
            ref mut scale,
            ref mut max_width,
            ..
        } = ann
        {
            *scale = 4;
            *max_width = Some(300.0);
        }
        let (_, _, w_big, h_big) = ann.bounding_box();
        assert!(w_big >= 300.0);
        assert!(h_big > h_small);
        assert!(ann.set_color([96, 165, 250, 255]));
    }

    #[test]
    fn line_pen_highlight_and_endpoint_helpers_work() {
        let base = RgbaImage::from_pixel(160, 120, Rgba([240, 240, 240, 255]));
        let mut arrow = Annotation::Arrow {
            x1: 10.0,
            y1: 10.0,
            x2: 80.0,
            y2: 20.0,
            color: [248, 113, 113, 255],
            thickness: 4.0,
        };
        assert!(arrow.set_endpoint(1, 100.0, 50.0));
        assert!(arrow.set_thickness(8.0));

        let line = Annotation::Line {
            x1: 15.0,
            y1: 90.0,
            x2: 140.0,
            y2: 90.0,
            color: [34, 211, 238, 255],
            thickness: 3.0,
        };
        let pen = Annotation::Pen {
            points: vec![(20.0, 40.0), (50.0, 55.0), (90.0, 45.0)],
            color: [192, 132, 252, 255],
            thickness: 4.0,
        };
        let highlight = Annotation::Highlight {
            points: vec![(30.0, 70.0), (120.0, 70.0)],
            color: [253, 224, 71, 255],
            thickness: 16.0,
        };
        assert!(line.hit_test(80.0, 91.0, 8.0));
        assert!(pen.hit_test(50.0, 54.0, 8.0));
        assert!(highlight.hit_test(75.0, 72.0, 8.0));

        let out = apply_annotations(&base, &[arrow, line, pen, highlight]);
        assert!(out.get_pixel(80, 90).0[0] < 100);
        assert!(out.get_pixel(75, 70).0[2] < 220);
    }

    #[test]
    fn gdi_text_renders_nonempty_pixels() {
        let img = RgbaImage::from_pixel(320, 140, Rgba([20, 24, 32, 255]));
        let ann = Annotation::Text {
            x: 16.0,
            y: 16.0,
            text: "Hello Lumen Pro Typography".into(),
            color: [248, 250, 252, 255],
            scale: 3,
            max_width: Some(220.0),
        };
        let out = apply_annotations(&img, &[ann]);
        let bright = out
            .pixels()
            .filter(|p| p.0[0] > 180 && p.0[1] > 180 && p.0[2] > 180)
            .count();
        assert!(bright > 40, "expected crisp rendered text pixels, got {bright}");
    }

    #[test]
    fn resize_rect_bounds_and_shift_constrain_work() {
        let mut rect = Annotation::Rect {
            x: 10.0,
            y: 20.0,
            w: 40.0,
            h: 30.0,
            color: [255, 0, 0, 255],
            thickness: 2.0,
            filled: false,
        };
        assert!(rect.is_box_resizable());
        assert!(rect.set_filled(true));
        assert!(rect.set_rect_bounds(15.0, 25.0, 3.0, 60.0));
        assert_eq!(rect.bounding_box(), (15.0, 25.0, 8.0, 60.0));

        for mut ann in [
            Annotation::Ellipse {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 20.0,
                color: [0, 255, 0, 255],
                thickness: 2.0,
                filled: false,
            },
            Annotation::Blur {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 20.0,
                block_size: 12,
                label: None,
            },
            Annotation::Pixelate {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 20.0,
                block_size: 12,
            },
            Annotation::SmartErase {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 20.0,
                fill_color: [255, 255, 255, 255],
            },
        ] {
            assert!(ann.is_box_resizable());
            assert!(ann.set_rect_bounds(5.0, 6.0, 50.0, 40.0));
            assert_eq!(ann.bounding_box(), (5.0, 6.0, 50.0, 40.0));
        }

        let mut mag = Annotation::Magnify {
            cx: 50.0,
            cy: 50.0,
            radius: 24.0,
            zoom: 2.0,
        };
        assert!(mag.is_box_resizable());
        assert!(mag.set_rect_bounds(10.0, 20.0, 80.0, 60.0));
        assert_eq!(mag.bounding_box(), (10.0, 10.0, 80.0, 80.0));

        // 45-degree angle snapping
        let (hx, hy) = constrain_drag_point(100.0, 100.0, 150.0, 103.0, true);
        assert!((hy - 100.0).abs() < 0.01 && hx > 140.0);
        let (dx, dy) = constrain_drag_point(100.0, 100.0, 142.0, 138.0, true);
        assert!(((dx - 100.0) - (dy - 100.0)).abs() < 0.01);

        // 1:1 square snapping (positive and negative quadrants)
        assert_eq!(
            constrain_drag_point(10.0, 20.0, 40.0, 35.0, false),
            (40.0, 50.0)
        );
        assert_eq!(
            constrain_drag_point(50.0, 50.0, 20.0, 40.0, false),
            (20.0, 20.0)
        );
    }

    #[test]
    fn filled_shapes_callout_and_image_stamp_render_cleanly() {
        let base = RgbaImage::from_pixel(240, 180, Rgba([20, 24, 32, 255]));
        let stamp_img = RgbaImage::from_pixel(16, 16, Rgba([255, 255, 255, 255]));
        let anns = [
            Annotation::Rect {
                x: 10.0,
                y: 10.0,
                w: 50.0,
                h: 40.0,
                color: [239, 68, 68, 255],
                thickness: 2.0,
                filled: true,
            },
            Annotation::Ellipse {
                x: 70.0,
                y: 10.0,
                w: 50.0,
                h: 40.0,
                color: [56, 189, 248, 255],
                thickness: 2.0,
                filled: true,
            },
            Annotation::Callout {
                x: 15.0,
                y: 70.0,
                w: 130.0,
                h: 65.0,
                text: "Look here".into(),
                color: [56, 189, 248, 255],
                scale: 2,
            },
            Annotation::ImageStamp {
                x: 165.0,
                y: 20.0,
                w: 48.0,
                h: 48.0,
                image: stamp_img,
                crisp: true,
            },
        ];
        let out = apply_annotations(&base, &anns);
        assert!(out.get_pixel(35, 30).0[0] > 80);
        assert!(out.get_pixel(95, 30).0[2] > 80);
        assert_eq!(out.get_pixel(185, 40).0, [255, 255, 255, 255]);
        assert!(anns[2].hit_test(60.0, 95.0, 4.0));
        assert!(anns[3].hit_test(185.0, 40.0, 4.0));
    }
}
