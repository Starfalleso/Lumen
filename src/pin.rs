use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Point, Render,
    RenderImage, ScrollDelta, ScrollWheelEvent, SharedString, Window, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions, div, img, prelude::*, px, size,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::capture::{
    self, PhysicalRect, copy_image_to_clipboard, logical_to_physical, physical_to_logical,
    rgba_to_render_image,
};
use crate::config::Config;
use crate::theme::ThemePalette;
use crate::win_window;

const MIN_PIN_SIDE: i32 = 80;
#[allow(dead_code)]
const RESIZE_MARGIN_LOGICAL: f32 = 12.0;
const MIN_OPACITY: f32 = 0.20;
const MAX_OPACITY: f32 = 1.00;

static ACTIVE_PINS: OnceLock<Mutex<Vec<AnyWindowHandle>>> = OnceLock::new();

fn active_pins() -> &'static Mutex<Vec<AnyWindowHandle>> {
    ACTIVE_PINS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Interactive drag/resize zone on a pinned window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ResizeZone {
    Move,
    North,
    South,
    East,
    West,
    NorthWest,
    NorthEast,
    SouthWest,
    SouthEast,
}

impl ResizeZone {
    fn cursor(self) -> CursorStyle {
        match self {
            ResizeZone::Move => CursorStyle::OpenHand,
            ResizeZone::North | ResizeZone::South => CursorStyle::ResizeUpDown,
            ResizeZone::East | ResizeZone::West => CursorStyle::ResizeLeftRight,
            ResizeZone::NorthWest | ResizeZone::SouthEast => CursorStyle::ResizeUpLeftDownRight,
            ResizeZone::NorthEast | ResizeZone::SouthWest => CursorStyle::ResizeUpRightDownLeft,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PinDrag {
    zone: ResizeZone,
    start_cursor: (i32, i32),
    start_rect: PhysicalRect,
    aspect: f32,
}

/// Manages always-on-top pinned screenshot windows.
pub struct PinWindow;

impl PinWindow {
    /// Opens a frameless topmost pinned window displaying `image`.
    pub fn open(
        image: RgbaImage,
        initial_screen_rect: Option<PhysicalRect>,
        config: Config,
        cx: &mut App,
    ) -> Result<()> {
        let (work_area, primary_scale) = win_window::primary_work_area();
        let initial_rect =
            compute_initial_pin_rect(image.width(), image.height(), initial_screen_rect, work_area);

        let scale = primary_scale;
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(
                    px(physical_to_logical(initial_rect.x, scale)),
                    px(physical_to_logical(initial_rect.y, scale)),
                ),
                size: size(
                    px(physical_to_logical(initial_rect.width, scale)),
                    px(physical_to_logical(initial_rect.height, scale)),
                ),
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };

        let palette = config.theme.palette();
        let handle = cx.open_window(opts, move |window, cx| {
            let mut hwnd_val = 0isize;
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    hwnd_val = hwnd.0 as isize;
                    let _ = win_window::style_overlay_window(
                        hwnd,
                        initial_rect.x,
                        initial_rect.y,
                        initial_rect.width,
                        initial_rect.height,
                        true,
                    );
                }
            }

            let view = cx.new(|cx| PinView::new(image, hwnd_val, scale, palette, cx));
            let focus_handle = view.read(cx).focus_handle.clone();
            window.focus(&focus_handle);
            view
        })?;

        active_pins().lock().expect("pins lock").push(handle.into());
        Ok(())
    }

    /// Closes all active pinned windows cleanly (used on app exit).
    pub fn close_all(cx: &mut App) {
        let handles = std::mem::take(&mut *active_pins().lock().expect("pins lock"));
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
        }
    }
}

fn uninstall_guard(window: &Window) {
    if let Ok(raw) = HasWindowHandle::window_handle(window) {
        if let RawWindowHandle::Win32(win32) = raw.as_raw() {
            win_window::uninstall_settingchange_guard(HWND(win32.hwnd.get() as *mut _));
        }
    }
}

fn remove_pin_handle(window_id: gpui::WindowId) {
    active_pins()
        .lock()
        .expect("pins lock")
        .retain(|h| h.window_id() != window_id);
}

/// Computes initial physical screen rectangle for a newly pinned image.
pub fn compute_initial_pin_rect(
    img_w: u32,
    img_h: u32,
    anchor: Option<PhysicalRect>,
    work_area: PhysicalRect,
) -> PhysicalRect {
    let sw = img_w.max(1) as f32;
    let sh = img_h.max(1) as f32;

    if let Some(rect) = anchor {
        let min_factor = (MIN_PIN_SIDE as f32 / rect.width.max(1) as f32)
            .max(MIN_PIN_SIDE as f32 / rect.height.max(1) as f32)
            .max(1.0);
        let w = (rect.width.max(1) as f32 * min_factor).round() as i32;
        let h = (rect.height.max(1) as f32 * min_factor).round() as i32;
        return PhysicalRect::new(rect.x, rect.y, w, h);
    }

    let max_w = (work_area.width as f32 * 0.70).max(MIN_PIN_SIDE as f32);
    let max_h = (work_area.height as f32 * 0.70).max(MIN_PIN_SIDE as f32);
    let max_scale = (max_w / sw).min(max_h / sh).min(1.0);
    let min_scale = (MIN_PIN_SIDE as f32 / sw).max(MIN_PIN_SIDE as f32 / sh);
    let scale = max_scale.max(min_scale.min((max_w / sw).min(max_h / sh)));
    let w = (sw * scale).round().max(MIN_PIN_SIDE as f32) as i32;
    let h = (sh * scale).round().max(MIN_PIN_SIDE as f32) as i32;
    let x = work_area.x + (work_area.width - w) / 2;
    let y = work_area.y + (work_area.height - h) / 2;
    PhysicalRect::new(x, y, w, h)
}

/// Determines which move or resize handle zone contains `(lx, ly)` inside a `(w, h)` rectangle.
#[allow(dead_code)]
pub fn hit_test_resize(lx: f32, ly: f32, w: f32, h: f32, margin: f32) -> ResizeZone {
    let left = lx <= margin;
    let right = lx >= (w - margin);
    let top = ly <= margin;
    let bottom = ly >= (h - margin);

    match (left, right, top, bottom) {
        (true, _, true, _) => ResizeZone::NorthWest,
        (_, true, true, _) => ResizeZone::NorthEast,
        (true, _, _, true) => ResizeZone::SouthWest,
        (_, true, _, true) => ResizeZone::SouthEast,
        (true, _, _, _) => ResizeZone::West,
        (_, true, _, _) => ResizeZone::East,
        (_, _, true, _) => ResizeZone::North,
        (_, _, _, true) => ResizeZone::South,
        _ => ResizeZone::Move,
    }
}

/// Computes a proportionally scaled `PhysicalRect` preserving `aspect = width / height`.
#[allow(clippy::too_many_arguments)]
pub fn compute_proportional_resize(
    start: PhysicalRect,
    zone: ResizeZone,
    dx: i32,
    dy: i32,
    aspect: f32,
    min_side: i32,
    max_w: i32,
    max_h: i32,
) -> PhysicalRect {
    let aspect = aspect.max(0.05);

    let desired_w = match zone {
        ResizeZone::East => (start.width + dx) as f32,
        ResizeZone::West => (start.width - dx) as f32,
        ResizeZone::South => (start.height + dy) as f32 * aspect,
        ResizeZone::North => (start.height - dy) as f32 * aspect,
        ResizeZone::SouthEast | ResizeZone::SouthWest | ResizeZone::NorthEast | ResizeZone::NorthWest => {
            let w0 = start.width.max(1) as f32;
            let h0 = start.height.max(1) as f32;
            let denom = w0 * w0 + h0 * h0;
            let (odx, ody) = match zone {
                ResizeZone::SouthEast => (dx, dy),
                ResizeZone::SouthWest => (-dx, dy),
                ResizeZone::NorthEast => (dx, -dy),
                ResizeZone::NorthWest => (-dx, -dy),
                _ => (0, 0),
            };
            let scale_delta = (odx as f32 * w0 + ody as f32 * h0) / denom;
            w0 * (1.0 + scale_delta)
        }
        ResizeZone::Move => {
            return PhysicalRect::new(start.x + dx, start.y + dy, start.width, start.height);
        }
    };

    let min_w = (min_side as f32).max(min_side as f32 * aspect);
    let max_w_clamped = (max_w as f32).min(max_h as f32 * aspect).max(min_w);
    let w = desired_w.clamp(min_w, max_w_clamped).round() as i32;
    let h = ((w as f32 / aspect).round() as i32).clamp(min_side, max_h);

    let x = match zone {
        ResizeZone::West | ResizeZone::NorthWest | ResizeZone::SouthWest => start.right() - w,
        ResizeZone::North | ResizeZone::South => start.x + (start.width - w) / 2,
        _ => start.x,
    };
    let y = match zone {
        ResizeZone::North | ResizeZone::NorthWest | ResizeZone::NorthEast => start.bottom() - h,
        ResizeZone::East | ResizeZone::West => start.y + (start.height - h) / 2,
        _ => start.y,
    };

    PhysicalRect::new(x, y, w, h)
}

/// Adjusts pin opacity in `[0.20, 1.00]` from a scroll wheel vertical delta.
pub fn adjust_opacity(current: f32, delta_y: f32) -> f32 {
    if delta_y.abs() < f32::EPSILON {
        return current.clamp(MIN_OPACITY, MAX_OPACITY);
    }
    let step = if delta_y > 0.0 { 0.05 } else { -0.05 };
    (current + step).clamp(MIN_OPACITY, MAX_OPACITY)
}

struct PinView {
    image: RgbaImage,
    render_image: Arc<RenderImage>,
    hwnd: isize,
    palette: ThemePalette,
    focus_handle: FocusHandle,
    opacity: f32,
    hovered: bool,
    hovered_zone: ResizeZone,
    drag: Option<PinDrag>,
    status_badge: Option<String>,
}

impl PinView {
    fn new(
        image: RgbaImage,
        hwnd: isize,
        _scale: f32,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Self {
        let render_image = rgba_to_render_image(&image);
        Self {
            image,
            render_image,
            hwnd,
            palette,
            focus_handle: cx.focus_handle(),
            opacity: 1.0,
            hovered: false,
            hovered_zone: ResizeZone::Move,
            drag: None,
            status_badge: None,
        }
    }

    fn hwnd(&self) -> Option<HWND> {
        if self.hwnd == 0 {
            None
        } else {
            Some(HWND(self.hwnd as *mut _))
        }
    }

    fn close_pin(&self, window: &mut Window) {
        win_window::release_mouse_capture();
        remove_pin_handle(Window::window_handle(window).window_id());
        uninstall_guard(window);
        window.remove_window();
    }

    fn copy_image(&mut self, cx: &mut Context<Self>) {
        match copy_image_to_clipboard(&self.image) {
            Ok(()) => self.status_badge = Some("Copied".into()),
            Err(err) => self.status_badge = Some(format!("Copy failed: {err}")),
        }
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if event.button != MouseButton::Left {
            return;
        }
        if event.click_count >= 2 {
            self.close_pin(window);
            return;
        }

        let Some(hwnd) = self.hwnd() else {
            return;
        };
        let Some(start_rect) = win_window::window_rect(hwnd) else {
            return;
        };
        let Some(start_cursor) = capture::cursor_screen_pos() else {
            return;
        };

        let zone = ResizeZone::Move;

        win_window::capture_mouse(hwnd);
        self.hovered_zone = zone;
        self.drag = Some(PinDrag {
            zone,
            start_cursor,
            start_rect,
            aspect: self.image.width().max(1) as f32 / self.image.height().max(1) as f32,
        });
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        _event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(_hwnd) = self.hwnd() else {
            return;
        };

        if let Some(drag) = self.drag {
            if !win_window::is_left_mouse_down() {
                self.drag = None;
                win_window::release_mouse_capture();
                cx.notify();
                return;
            }
            let Some((cx_pos, cy_pos)) = capture::cursor_screen_pos() else {
                return;
            };
            let dx = cx_pos - drag.start_cursor.0;
            let dy = cy_pos - drag.start_cursor.1;
            let hwnd_raw = self.hwnd;

            if drag.zone == ResizeZone::Move {
                let nx = drag.start_rect.x + dx;
                let ny = drag.start_rect.y + dy;
                App::defer(cx, move |_| {
                    win_window::move_topmost(HWND(hwnd_raw as *mut _), nx, ny);
                });
            } else {
                let (work, _) = win_window::primary_work_area();
                let next = compute_proportional_resize(
                    drag.start_rect,
                    drag.zone,
                    dx,
                    dy,
                    drag.aspect,
                    MIN_PIN_SIDE,
                    work.width * 2,
                    work.height * 2,
                );
                App::defer(cx, move |_| {
                    win_window::move_resize_topmost(
                        HWND(hwnd_raw as *mut _),
                        next.x,
                        next.y,
                        next.width,
                        next.height,
                    );
                });
            }
            return;
        }

        if self.hovered_zone != ResizeZone::Move {
            self.hovered_zone = ResizeZone::Move;
            cx.notify();
        }
    }

    fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left && self.drag.take().is_some() {
            win_window::release_mouse_capture();
            cx.notify();
        }
    }

    fn scale_pin(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        let Some(hwnd) = self.hwnd() else {
            return;
        };
        let Some(rect) = win_window::window_rect(hwnd) else {
            return;
        };
        let (work, _) = win_window::primary_work_area();
        let aspect = (self.image.width().max(1) as f32 / self.image.height().max(1) as f32).max(0.05);
        let factor = if zoom_in { 1.1 } else { 1.0 / 1.1 };

        let mut nw = (rect.width as f32 * factor).round() as i32;
        let mut nh = (nw as f32 / aspect).round() as i32;

        if nw < MIN_PIN_SIDE || nh < MIN_PIN_SIDE {
            if aspect >= 1.0 {
                nh = MIN_PIN_SIDE;
                nw = (nh as f32 * aspect).round().max(MIN_PIN_SIDE as f32) as i32;
            } else {
                nw = MIN_PIN_SIDE;
                nh = (nw as f32 / aspect).round().max(MIN_PIN_SIDE as f32) as i32;
            }
        }
        let max_w = (work.width * 2).max(MIN_PIN_SIDE);
        let max_h = (work.height * 2).max(MIN_PIN_SIDE);
        if nw > max_w {
            nw = max_w;
            nh = (nw as f32 / aspect).round().max(MIN_PIN_SIDE as f32) as i32;
        }
        if nh > max_h {
            nh = max_h;
            nw = (nh as f32 * aspect).round().max(MIN_PIN_SIDE as f32) as i32;
        }

        let hwnd_raw = self.hwnd;
        App::defer(cx, move |_| {
            win_window::move_resize_topmost(HWND(hwnd_raw as *mut _), rect.x, rect.y, nw, nh);
        });
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta_y = match event.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y),
        };
        if delta_y.abs() <= f32::EPSILON {
            return;
        }
        if event.modifiers.control {
            let next = adjust_opacity(self.opacity, delta_y);
            if (next - self.opacity).abs() > f32::EPSILON {
                self.opacity = next;
                self.status_badge = Some(format!("{}%", (self.opacity * 100.0).round() as i32));
                cx.notify();
            }
        } else {
            self.scale_pin(delta_y > 0.0, cx);
        }
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        if key == "escape" || (key == "w" && mods.control) {
            self.close_pin(window);
            return;
        }
        if key == "c" && mods.control {
            self.copy_image(cx);
            return;
        }
        if key == "=" || key == "+" || key == "-" {
            let factor = if key == "-" { 0.90 } else { 1.10 };
            if let Some(hwnd) = self.hwnd() {
                if let Some(cur) = win_window::window_rect(hwnd) {
                    let (work, _) = win_window::primary_work_area();
                    let aspect =
                        self.image.width().max(1) as f32 / self.image.height().max(1) as f32;
                    let min_w = (MIN_PIN_SIDE as f32).max(MIN_PIN_SIDE as f32 * aspect);
                    let max_w = ((work.width * 2) as f32)
                        .min((work.height * 2) as f32 * aspect)
                        .max(min_w);
                    let next_w = ((cur.width as f32 * factor).clamp(min_w, max_w)).round() as i32;
                    let next_h =
                        ((next_w as f32 / aspect).round() as i32).clamp(MIN_PIN_SIDE, work.height * 2);
                    let nx = cur.x + (cur.width - next_w) / 2;
                    let ny = cur.y + (cur.height - next_h) / 2;
                    let hwnd_raw = self.hwnd;
                    App::defer(cx, move |_| {
                        win_window::move_resize_topmost(
                            HWND(hwnd_raw as *mut _),
                            nx,
                            ny,
                            next_w,
                            next_h,
                        );
                    });
                }
            }
        }
    }
}

impl Render for PinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let show_badge = viewport.width >= px(150.0) && viewport.height >= px(90.0);
        let show_zoom = viewport.width >= px(110.0) && viewport.height >= px(76.0);
        let cursor = if self.drag.as_ref().is_some_and(|d| d.zone == ResizeZone::Move) {
            CursorStyle::ClosedHand
        } else {
            self.hovered_zone.cursor()
        };

        let border_color = if self.hovered || self.drag.is_some() {
            self.palette.accent
        } else {
            self.palette.border
        };

        let mut root = div()
            .id("lumen-pin-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .opacity(self.opacity)
            .border_1()
            .border_color(border_color)
            .cursor(cursor)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                if !*hovered {
                    this.status_badge = None;
                }
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                img(self.render_image.clone())
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Contain),
            );

        if self.hovered || self.drag.is_some() {
            let pct = format!("{}%", (self.opacity * 100.0).round() as i32);
            let badge = self.status_badge.clone().unwrap_or(pct);

            root = root
                .when(show_badge, |this| {
                    this.child(
                        div()
                            .absolute()
                            .bottom(px(8.0))
                            .left(px(8.0))
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.0))
                            .bg(self.palette.surface)
                            .border_1()
                            .border_color(self.palette.border)
                            .text_xs()
                            .text_color(self.palette.text_primary)
                            .child(SharedString::from(badge)),
                    )
                })
                .when(show_zoom, |this| {
                    this.child(
                        div()
                            .id("pin-zoom-controls")
                            .absolute()
                            .bottom(px(8.0))
                            .right(px(8.0))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("pin-zoom-out")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.0))
                                    .bg(self.palette.surface)
                                    .border_1()
                                    .border_color(self.palette.border)
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .cursor(CursorStyle::PointingHand)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.scale_pin(false, cx);
                                    }))
                                    .child("-"),
                            )
                            .child(
                                div()
                                    .id("pin-zoom-in")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.0))
                                    .bg(self.palette.surface)
                                    .border_1()
                                    .border_color(self.palette.border)
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .cursor(CursorStyle::PointingHand)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.scale_pin(true, cx);
                                    }))
                                    .child("+"),
                            ),
                    )
                })
                .child(
                    div()
                        .id("pin-close-btn")
                        .absolute()
                        .top(px(8.0))
                        .right(px(8.0))
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(6.0))
                        .bg(self.palette.surface)
                        .border_1()
                        .border_color(self.palette.border)
                        .text_xs()
                        .text_color(self.palette.danger)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, _| {
                            this.close_pin(window);
                        }))
                        .child("✕"),
                );
        }

        let _ = logical_to_physical(1.0, 1.0);
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_resize_detects_corners_edges_and_interior() {
        assert_eq!(hit_test_resize(2.0, 2.0, 200.0, 100.0, 10.0), ResizeZone::NorthWest);
        assert_eq!(hit_test_resize(195.0, 2.0, 200.0, 100.0, 10.0), ResizeZone::NorthEast);
        assert_eq!(hit_test_resize(2.0, 95.0, 200.0, 100.0, 10.0), ResizeZone::SouthWest);
        assert_eq!(hit_test_resize(195.0, 95.0, 200.0, 100.0, 10.0), ResizeZone::SouthEast);
        assert_eq!(hit_test_resize(100.0, 3.0, 200.0, 100.0, 10.0), ResizeZone::North);
        assert_eq!(hit_test_resize(198.0, 50.0, 200.0, 100.0, 10.0), ResizeZone::East);
        assert_eq!(hit_test_resize(100.0, 50.0, 200.0, 100.0, 10.0), ResizeZone::Move);
    }

    #[test]
    fn proportional_resize_preserves_aspect_and_anchors_opposite_corner() {
        let start = PhysicalRect::new(100, 100, 400, 200);
        // Drag SouthEast wider by +100px -> width 500, height 250, origin stays (100, 100).
        let se = compute_proportional_resize(start, ResizeZone::SouthEast, 100, 50, 2.0, 80, 1920, 1080);
        assert_eq!(se, PhysicalRect::new(100, 100, 500, 250));

        // Drag NorthWest inward by +100px -> width 300, height 150, bottom-right stays (500, 300).
        let nw = compute_proportional_resize(start, ResizeZone::NorthWest, 100, 50, 2.0, 80, 1920, 1080);
        assert_eq!(nw.right(), start.right());
        assert_eq!(nw.bottom(), start.bottom());
        assert_eq!(nw.width, 300);
        assert_eq!(nw.height, 150);
    }

    #[test]
    fn opacity_clamps_between_20_and_100_percent() {
        let mut op = 1.0;
        for _ in 0..30 {
            op = adjust_opacity(op, -1.0);
        }
        assert!((op - 0.20).abs() < 0.001);

        for _ in 0..30 {
            op = adjust_opacity(op, 1.0);
        }
        assert!((op - 1.00).abs() < 0.001);
    }

    #[test]
    fn initial_pin_rect_preserves_aspect_for_small_and_narrow_images() {
        let work = PhysicalRect::new(0, 0, 1920, 1040);
        let small_narrow = compute_initial_pin_rect(200, 20, None, work);
        assert!(small_narrow.width >= MIN_PIN_SIDE);
        assert!(small_narrow.height >= MIN_PIN_SIDE);
        let ratio = small_narrow.width as f32 / small_narrow.height as f32;
        assert!((ratio - 10.0).abs() < 0.25, "ratio={ratio}");

        let anchored_tiny =
            compute_initial_pin_rect(120, 40, Some(PhysicalRect::new(10, 20, 120, 40)), work);
        assert_eq!(anchored_tiny.width, 240);
        assert_eq!(anchored_tiny.height, 80);
    }

    #[test]
    fn diagonal_corner_resize_grows_smoothly_without_jumps() {
        let start = PhysicalRect::new(200, 200, 400, 200);
        let mut prev_w = start.width;
        for step in 1..=20 {
            let dx = step * 5;
            let dy = (step * 5) / 2;
            let r = compute_proportional_resize(
                start,
                ResizeZone::SouthEast,
                dx,
                dy,
                2.0,
                MIN_PIN_SIDE,
                1920,
                1080,
            );
            assert!(r.width >= prev_w, "width should increase monotonically");
            assert_eq!(r.height, (r.width as f32 / 2.0).round() as i32);
            prev_w = r.width;
        }
        // Horizontal-only drag on SouthEast should also scale smoothly rather than stay fixed.
        let horiz = compute_proportional_resize(
            start,
            ResizeZone::SouthEast,
            100,
            0,
            2.0,
            MIN_PIN_SIDE,
            1920,
            1080,
        );
        assert!(horiz.width > start.width && horiz.width < 500);
    }
}
