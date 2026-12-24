use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, BorderStyle, Bounds, Context, CursorStyle, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, SharedString, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowKind, WindowOptions, canvas, div, fill, outline, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::capture::{
    self, FrozenDesktop, MonitorCapture, PhysicalRect, copy_image_to_clipboard,
    copy_text_to_clipboard, format_hex_rgb, logical_to_physical, physical_to_logical,
    prompt_save_png_path_sta, save_image_to_path,
};
use crate::beautify::{StudioTool, StudioWindow};
use crate::config::Config;
use crate::ocr;
use crate::pin::PinWindow;
use crate::stack::CornerStack;
use crate::theme::ThemePalette;
use crate::{win_hooks, win_window};

/// Requested capture workflow when opening the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Region,
    Window,
    Scroll,
    RecordMp4,
    RecordGif,
    Ocr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionHandle {
    Move,
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

fn hit_test_selection_handle(
    lx: i32,
    ly: i32,
    rect: PhysicalRect,
    scale: f32,
) -> Option<SelectionHandle> {
    let r = (10.0 * scale).round().max(8.0) as i32;
    let l = rect.x;
    let t = rect.y;
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    let mx = rect.x + rect.width / 2;
    let my = rect.y + rect.height / 2;

    let near = |px: i32, py: i32| (lx - px).abs() <= r && (ly - py).abs() <= r;
    if near(l, t) {
        return Some(SelectionHandle::NorthWest);
    }
    if near(right, t) {
        return Some(SelectionHandle::NorthEast);
    }
    if near(l, bottom) {
        return Some(SelectionHandle::SouthWest);
    }
    if near(right, bottom) {
        return Some(SelectionHandle::SouthEast);
    }
    if near(mx, t) {
        return Some(SelectionHandle::North);
    }
    if near(mx, bottom) {
        return Some(SelectionHandle::South);
    }
    if near(l, my) {
        return Some(SelectionHandle::West);
    }
    if near(right, my) {
        return Some(SelectionHandle::East);
    }
    if lx >= l && lx <= right && ly >= t && ly <= bottom {
        return Some(SelectionHandle::Move);
    }
    None
}

fn adjust_selection_rect(
    orig: PhysicalRect,
    handle: SelectionHandle,
    dx: i32,
    dy: i32,
    max_w: i32,
    max_h: i32,
) -> PhysicalRect {
    const MIN_SIDE: i32 = 8;
    let mut l = orig.x;
    let mut t = orig.y;
    let mut r = orig.x + orig.width;
    let mut b = orig.y + orig.height;

    match handle {
        SelectionHandle::Move => {
            let nx = (orig.x + dx).clamp(0, (max_w - orig.width).max(0));
            let ny = (orig.y + dy).clamp(0, (max_h - orig.height).max(0));
            return PhysicalRect::new(nx, ny, orig.width, orig.height);
        }
        SelectionHandle::NorthWest => {
            l = (l + dx).clamp(0, r - MIN_SIDE);
            t = (t + dy).clamp(0, b - MIN_SIDE);
        }
        SelectionHandle::North => {
            t = (t + dy).clamp(0, b - MIN_SIDE);
        }
        SelectionHandle::NorthEast => {
            r = (r + dx).clamp(l + MIN_SIDE, max_w);
            t = (t + dy).clamp(0, b - MIN_SIDE);
        }
        SelectionHandle::East => {
            r = (r + dx).clamp(l + MIN_SIDE, max_w);
        }
        SelectionHandle::SouthEast => {
            r = (r + dx).clamp(l + MIN_SIDE, max_w);
            b = (b + dy).clamp(t + MIN_SIDE, max_h);
        }
        SelectionHandle::South => {
            b = (b + dy).clamp(t + MIN_SIDE, max_h);
        }
        SelectionHandle::SouthWest => {
            l = (l + dx).clamp(0, r - MIN_SIDE);
            b = (b + dy).clamp(t + MIN_SIDE, max_h);
        }
        SelectionHandle::West => {
            l = (l + dx).clamp(0, r - MIN_SIDE);
        }
    }
    PhysicalRect::new(l, t, (r - l).max(MIN_SIDE), (b - t).max(MIN_SIDE))
}

#[derive(Debug, Clone)]
enum SelectionState {
    Hovering {
        cursor_x: i32,
        cursor_y: i32,
        hovered_window: Option<PhysicalRect>,
    },
    Dragging {
        start_x: i32,
        start_y: i32,
        current_x: i32,
        current_y: i32,
    },
    Selected {
        rect: PhysicalRect,
        is_window_capture: bool,
    },
}

#[derive(Default)]
struct OverlayShared {
    windows: Vec<AnyWindowHandle>,
    backdrops: Vec<isize>,
    closed: bool,
}

static ACTIVE_SESSION: OnceLock<Mutex<Option<Arc<Mutex<OverlayShared>>>>> = OnceLock::new();

fn active_session() -> &'static Mutex<Option<Arc<Mutex<OverlayShared>>>> {
    ACTIVE_SESSION.get_or_init(|| Mutex::new(None))
}

fn clear_active_session(shared: &Arc<Mutex<OverlayShared>>) {
    let mut slot = active_session().lock().expect("active session lock");
    if let Some(ref current) = *slot {
        if Arc::ptr_eq(current, shared) {
            *slot = None;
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

/// Runs configured ShareX-style After Capture Tasks on `img` and opens any target windows.
fn execute_after_capture_pipeline(
    mut img: image::RgbaImage,
    screen_rect: Option<PhysicalRect>,
    cfg: Config,
    cx: &mut App,
) -> Result<()> {
    let tasks = &cfg.after_capture;

    if tasks.auto_redact_secrets {
        if let Ok(out) = ocr::recognize_image(&img) {
            let secrets = ocr::detect_secret_boxes(&out.words);
            if !secrets.is_empty() {
                let anns: Vec<crate::annotate::Annotation> = secrets
                    .into_iter()
                    .map(|m| crate::annotate::Annotation::Blur {
                        x: m.x,
                        y: m.y,
                        w: m.w,
                        h: m.h,
                        block_size: 12,
                        label: Some(m.kind.to_owned()),
                    })
                    .collect();
                img = crate::annotate::apply_annotations(&img, &anns);
            }
        }
    }

    let mut copied_text = false;
    if tasks.auto_scan_qr {
        let codes = crate::qr::decode_qr_rgba(&img);
        if !codes.is_empty() {
            let joined = codes.join("\n");
            if copy_text_to_clipboard(&joined).is_ok() {
                copied_text = true;
            }
        }
    }
    if tasks.auto_ocr_copy && !copied_text {
        if let Ok(out) = ocr::recognize_image(&img) {
            if !out.full_text.trim().is_empty() && copy_text_to_clipboard(&out.full_text).is_ok() {
                copied_text = true;
            }
        }
    }

    if cfg.auto_copy && !copied_text {
        copy_image_to_clipboard(&img)?;
    }

    let saved_path = if tasks.auto_save {
        capture::save_image_with_ext_to_dir(&img, &cfg.save_dir, tasks.auto_save_format.ext()).ok()
    } else {
        None
    };

    if tasks.auto_open_studio {
        StudioWindow::open(img, StudioTool::Select, cfg, cx)?;
    } else if tasks.auto_pin {
        PinWindow::open(img, screen_rect, cfg, cx)?;
    } else if tasks.show_corner_stack {
        CornerStack::push(img, saved_path, cfg, cx)?;
    }
    Ok(())
}

/// Captures the monitor under the cursor immediately and runs the After Capture Tasks pipeline.
pub fn capture_full_screen_now(cfg: Config, cx: &mut App) -> Result<()> {
    let desktop = capture::freeze_all_monitors()?;
    let (cx_pos, cy_pos) = capture::cursor_screen_pos().unwrap_or((0, 0));
    let mon = desktop
        .monitors
        .iter()
        .find(|m| m.bounds.contains_point(cx_pos, cy_pos))
        .or_else(|| desktop.monitors.first())
        .ok_or_else(|| anyhow::anyhow!("no monitors available"))?;
    let img = capture::capture_screen_rect_rgba(mon.bounds)?;
    execute_after_capture_pipeline(img, Some(mon.bounds), cfg, cx)
}

/// Manages an active multi-monitor capture overlay session.
pub struct OverlaySession;

impl OverlaySession {
    /// Closes any currently active overlay session across all monitors.
    pub fn close_active(cx: &mut App) {
        win_window::unclip_cursor();
        win_window::release_mouse_capture();
        win_hooks::set_overlay_active(false);
        let Some(shared) = active_session().lock().expect("active session lock").take() else {
            return;
        };
        let (handles, backdrops) = {
            let mut lock = shared.lock().expect("shared lock");
            if lock.closed {
                return;
            }
            lock.closed = true;
            (
                std::mem::take(&mut lock.windows),
                std::mem::take(&mut lock.backdrops),
            )
        };
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
        }
        for b_hwnd in backdrops {
            win_window::destroy_backdrop_window(b_hwnd);
        }
        crate::system::trim_working_set();
    }

    /// Captures all monitors immediately, then opens one borderless GPUI overlay per monitor.
    pub fn open(mode: CaptureMode, config: Config, cx: &mut App) -> Result<()> {
        if win_hooks::is_overlay_active() {
            return Ok(());
        }
        Self::close_active(cx);

        let desktop = Arc::new(capture::freeze_all_monitors()?);
        let shared = Arc::new(Mutex::new(OverlayShared::default()));
        *active_session().lock().expect("active session lock") = Some(shared.clone());
        let palette = config.theme.palette();

        let (init_cursor_x, init_cursor_y) = capture::cursor_screen_pos().unwrap_or((0, 0));
        let displays = cx.displays();

        for (monitor_index, monitor) in desktop.monitors.iter().enumerate() {
            let local_x = (init_cursor_x - monitor.bounds.x).clamp(0, monitor.width as i32 - 1);
            let local_y = (init_cursor_y - monitor.bounds.y).clamp(0, monitor.height as i32 - 1);
            let hovered_window = if monitor.bounds.contains_point(init_cursor_x, init_cursor_y) {
                desktop
                    .window_at_point(init_cursor_x, init_cursor_y, monitor.bounds)
                    .map(|w| to_monitor_local(w, monitor.bounds))
            } else {
                None
            };

            let display_id = displays
                .iter()
                .find(|d| {
                    let b = d.bounds();
                    let dx = (f32::from(b.origin.x) * monitor.scale_factor).round() as i32;
                    let dy = (f32::from(b.origin.y) * monitor.scale_factor).round() as i32;
                    (dx - monitor.bounds.x).abs() <= 4 && (dy - monitor.bounds.y).abs() <= 4
                })
                .map(|d| d.id());

            let logical_w = physical_to_logical(monitor.bounds.width, monitor.scale_factor);
            let logical_h = physical_to_logical(monitor.bounds.height + 1, monitor.scale_factor);
            let logical_x = physical_to_logical(monitor.bounds.x, monitor.scale_factor);
            let logical_y = physical_to_logical(monitor.bounds.y, monitor.scale_factor);
            let activate =
                monitor.bounds.contains_point(init_cursor_x, init_cursor_y) || monitor_index == 0;

            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::new(px(logical_x), px(logical_y)),
                    size: size(px(logical_w), px(logical_h)),
                })),
                titlebar: None,
                focus: activate,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id,
                window_background: WindowBackgroundAppearance::Transparent,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            };

            let desktop_clone = desktop.clone();
            let shared_clone = shared.clone();
            let config_clone = config.clone();

            if let Some(backdrop_hwnd) = win_window::create_backdrop_window(
                monitor.bounds.x,
                monitor.bounds.y,
                monitor.bounds.width,
                monitor.bounds.height,
                &monitor.bgra,
            ) {
                shared.lock().expect("shared lock").backdrops.push(backdrop_hwnd);
            }

            let handle = match cx.open_window(opts, move |window, cx| {
                if let Ok(raw) = HasWindowHandle::window_handle(window) {
                    if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                        let hwnd = HWND(win32.hwnd.get() as *mut _);
                        let mb = desktop_clone.monitors[monitor_index].bounds;
                        let _ = win_window::style_overlay_window(
                            hwnd,
                            mb.x,
                            mb.y,
                            mb.width,
                            mb.height + 1,
                            activate,
                        );
                    }
                }

                let view = cx.new(|cx| {
                    OverlayView::new(
                        desktop_clone,
                        monitor_index,
                        mode,
                        config_clone,
                        palette,
                        shared_clone,
                        local_x,
                        local_y,
                        hovered_window,
                        cx,
                    )
                });
                let focus_handle = view.read(cx).focus_handle.clone();
                window.focus(&focus_handle);
                view
            }) {
                Ok(handle) => handle,
                Err(err) => {
                    Self::close_active(cx);
                    return Err(err);
                }
            };

            shared
                .lock()
                .expect("shared lock")
                .windows
                .push(handle.into());
        }

        win_hooks::set_overlay_active(true);
        Ok(())
    }
}

fn to_monitor_local(rect: PhysicalRect, monitor_bounds: PhysicalRect) -> PhysicalRect {
    PhysicalRect::new(
        rect.x - monitor_bounds.x,
        rect.y - monitor_bounds.y,
        rect.width,
        rect.height,
    )
}

struct OverlayView {
    desktop: Arc<FrozenDesktop>,
    monitor_index: usize,
    mode: CaptureMode,
    config: Config,
    palette: ThemePalette,
    shared: Arc<Mutex<OverlayShared>>,
    focus_handle: FocusHandle,
    state: SelectionState,
    drag_origin: Option<(i32, i32)>,
    adjust_drag: Option<(SelectionHandle, i32, i32, PhysicalRect)>,
    toast: Option<String>,
}

impl OverlayView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        desktop: Arc<FrozenDesktop>,
        monitor_index: usize,
        mode: CaptureMode,
        config: Config,
        palette: ThemePalette,
        shared: Arc<Mutex<OverlayShared>>,
        cursor_x: i32,
        cursor_y: i32,
        hovered_window: Option<PhysicalRect>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            desktop,
            monitor_index,
            mode,
            config,
            palette,
            shared,
            focus_handle: cx.focus_handle(),
            state: SelectionState::Hovering {
                cursor_x,
                cursor_y,
                hovered_window,
            },
            drag_origin: None,
            adjust_drag: None,
            toast: None,
        }
    }

    fn monitor(&self) -> &MonitorCapture {
        &self.desktop.monitors[self.monitor_index]
    }

    fn to_local_px(&self, pos: Point<Pixels>) -> (i32, i32) {
        let mon = self.monitor();
        let lx = logical_to_physical(f32::from(pos.x), mon.scale_factor)
            .clamp(0, mon.width as i32 - 1);
        let ly = logical_to_physical(f32::from(pos.y), mon.scale_factor)
            .clamp(0, mon.height as i32 - 1);
        (lx, ly)
    }

    fn close_session(&self, current_window: &mut Window, cx: &mut Context<Self>) {
        win_window::unclip_cursor();
        win_window::release_mouse_capture();
        win_hooks::set_overlay_active(false);
        clear_active_session(&self.shared);

        uninstall_guard(current_window);
        current_window.remove_window();

        let current_id = Window::window_handle(current_window).window_id();
        let (handles, backdrops) = {
            let mut lock = self.shared.lock().expect("shared lock");
            if lock.closed {
                return;
            }
            lock.closed = true;
            (
                std::mem::take(&mut lock.windows),
                std::mem::take(&mut lock.backdrops),
            )
        };

        for b_hwnd in backdrops {
            win_window::destroy_backdrop_window(b_hwnd);
        }

        let others: Vec<AnyWindowHandle> = handles
            .into_iter()
            .filter(|h| h.window_id() != current_id)
            .collect();

        if !others.is_empty() {
            App::defer(cx, move |cx| {
                for handle in others {
                    let _ = handle.update(cx, |_, window, _| {
                        uninstall_guard(window);
                        window.remove_window();
                    });
                }
            });
        }
        crate::system::trim_working_set();
    }

    fn active_rect_and_kind(&self) -> Option<(PhysicalRect, bool)> {
        match &self.state {
            SelectionState::Hovering { hovered_window, .. } => {
                hovered_window.map(|r| (r, true))
            }
            SelectionState::Dragging {
                start_x,
                start_y,
                current_x,
                current_y,
            } => {
                let r = PhysicalRect::from_points(*start_x, *start_y, *current_x, *current_y);
                if r.is_empty() { None } else { Some((r, false)) }
            }
            SelectionState::Selected {
                rect,
                is_window_capture,
            } => Some((*rect, *is_window_capture)),
        }
    }

    fn crop_active_selection(&self) -> Result<(image::RgbaImage, PhysicalRect)> {
        let (rect, is_window) = self
            .active_rect_and_kind()
            .ok_or_else(|| anyhow::anyhow!("no active selection"))?;
        let mon = self.monitor();
        let radius = if is_window {
            Some(8.0 * mon.scale_factor)
        } else {
            None
        };
        let img = capture::crop_region(mon, rect, radius)?;
        let screen_rect = PhysicalRect::new(
            mon.bounds.x + rect.x,
            mon.bounds.y + rect.y,
            rect.width,
            rect.height,
        );
        Ok((img, screen_rect))
    }

    fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, screen_rect)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    let _ = execute_after_capture_pipeline(img, Some(screen_rect), cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("Copy failed: {err}"));
                cx.notify();
            }
        }
    }

    fn qr_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, _)) => {
                let codes = crate::qr::decode_qr_rgba(&img);
                if codes.is_empty() {
                    self.toast = Some("No QR code detected in selection".into());
                    cx.notify();
                } else {
                    let joined = codes.join("\n");
                    match copy_text_to_clipboard(&joined) {
                        Ok(()) => self.close_session(window, cx),
                        Err(err) => {
                            self.toast = Some(format!("Clipboard failed: {err}"));
                            cx.notify();
                        }
                    }
                }
            }
            Err(err) => {
                self.toast = Some(format!("QR scan failed: {err}"));
                cx.notify();
            }
        }
    }

    fn save_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, _)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    cx.spawn(async move |cx| {
                        let save_dir = cfg.save_dir.clone();
                        let chosen = cx
                            .background_executor()
                            .spawn(async move { prompt_save_png_path_sta(save_dir) })
                            .await;
                        if let Some(chosen) = chosen {
                            if cfg.auto_copy {
                                let _ = copy_image_to_clipboard(&img);
                            }
                            if let Ok(saved_path) = save_image_to_path(&img, &chosen) {
                                let _ = cx.update(|cx| {
                                    let _ = CornerStack::push(img, Some(saved_path), cfg, cx);
                                });
                            }
                        }
                    })
                    .detach();
                });
            }
            Err(err) => {
                self.toast = Some(format!("Save failed: {err}"));
                cx.notify();
            }
        }
    }

    fn pin_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, screen_rect)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    let _ = PinWindow::open(img, Some(screen_rect), cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("Pin failed: {err}"));
                cx.notify();
            }
        }
    }

    fn open_studio(&mut self, tool: StudioTool, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, _)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    let _ = StudioWindow::open(img, tool, cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("Studio failed: {err}"));
                cx.notify();
            }
        }
    }

    fn ocr_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let res = self
            .crop_active_selection()
            .and_then(|(img, _)| ocr::recognize_image(&img));
        match res {
            Ok(out) if out.full_text.trim().is_empty() => {
                self.toast = Some("No text recognized in selection".into());
                cx.notify();
            }
            Ok(out) => match copy_text_to_clipboard(&out.full_text) {
                Ok(()) => self.close_session(window, cx),
                Err(err) => {
                    self.toast = Some(format!("Clipboard failed: {err}"));
                    cx.notify();
                }
            },
            Err(err) => {
                self.toast = Some(format!("Pull Text failed: {err}"));
                cx.notify();
            }
        }
    }

    fn start_scroll_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.crop_active_selection() {
            Ok((img, screen_rect)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    let _ = crate::scroll_capture::ScrollCaptureSession::start(
                        screen_rect,
                        img,
                        cfg,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.toast = Some(format!("Scroll capture failed: {err}"));
                cx.notify();
            }
        }
    }

    fn start_recording(
        &mut self,
        format: crate::recorder::RecordFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.crop_active_selection() {
            Ok((_, screen_rect)) => {
                let cfg = self.config.clone();
                self.close_session(window, cx);
                App::defer(cx, move |cx| {
                    let _ = crate::recorder::RecordingSession::start(screen_rect, format, cfg, cx);
                });
            }
            Err(err) => {
                self.toast = Some(format!("Recording failed: {err}"));
                cx.notify();
            }
        }
    }

    fn reset_to_hovering(&mut self, cx: &mut Context<Self>) {
        win_window::unclip_cursor();
        win_window::release_mouse_capture();
        self.drag_origin = None;
        self.adjust_drag = None;
        self.toast = None;
        let mon = self.monitor();
        let (cursor_x, cursor_y) = capture::cursor_screen_pos()
            .map(|(sx, sy)| {
                (
                    (sx - mon.bounds.x).clamp(0, mon.width as i32 - 1),
                    (sy - mon.bounds.y).clamp(0, mon.height as i32 - 1),
                )
            })
            .unwrap_or((0, 0));
        let hovered_window = self
            .desktop
            .window_at_point(mon.bounds.x + cursor_x, mon.bounds.y + cursor_y, mon.bounds)
            .map(|w| to_monitor_local(w, mon.bounds));
        self.state = SelectionState::Hovering {
            cursor_x,
            cursor_y,
            hovered_window,
        };
        cx.notify();
    }

    fn is_full_monitor_rect(&self, rect: PhysicalRect) -> bool {
        let mon = self.monitor();
        rect.x == 0
            && rect.y == 0
            && rect.width == mon.width as i32
            && rect.height == mon.height as i32
    }

    fn select_full_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let already_full = matches!(
            self.state,
            SelectionState::Selected { rect, .. } if self.is_full_monitor_rect(rect)
        );
        if already_full && matches!(self.mode, CaptureMode::Region | CaptureMode::Window) {
            self.reset_to_hovering(cx);
            return;
        }
        let mon = self.monitor();
        let rect = PhysicalRect::new(0, 0, mon.width as i32, mon.height as i32);
        self.drag_origin = None;
        self.adjust_drag = None;
        self.toast = None;
        self.state = SelectionState::Selected {
            rect,
            is_window_capture: false,
        };
        match self.mode {
            CaptureMode::Ocr => self.ocr_selection(window, cx),
            CaptureMode::Scroll => self.start_scroll_capture(window, cx),
            CaptureMode::RecordMp4 => {
                self.start_recording(crate::recorder::RecordFormat::Mp4, window, cx)
            }
            CaptureMode::RecordGif => {
                self.start_recording(crate::recorder::RecordFormat::Gif, window, cx)
            }
            CaptureMode::Region | CaptureMode::Window => {
                self.toast = Some(
                    "Full screen selected — click Region (or Full again) to re-select".into(),
                );
                cx.notify();
            }
        }
    }

    fn switch_mode(&mut self, target: CaptureMode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = target;
        self.toast = None;
        if matches!(self.state, SelectionState::Selected { .. }) {
            match target {
                CaptureMode::Ocr => {
                    self.ocr_selection(window, cx);
                    return;
                }
                CaptureMode::Scroll => {
                    self.start_scroll_capture(window, cx);
                    return;
                }
                CaptureMode::RecordMp4 => {
                    self.start_recording(crate::recorder::RecordFormat::Mp4, window, cx);
                    return;
                }
                CaptureMode::RecordGif => {
                    self.start_recording(crate::recorder::RecordFormat::Gif, window, cx);
                    return;
                }
                CaptureMode::Window | CaptureMode::Region => {
                    self.reset_to_hovering(cx);
                    return;
                }
            }
        }
        cx.notify();
    }

    fn copy_eyedropper_color(
        &mut self,
        as_rgb: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (lx, ly) = match self.state {
            SelectionState::Hovering {
                cursor_x, cursor_y, ..
            } => (cursor_x, cursor_y),
            SelectionState::Dragging {
                current_x,
                current_y,
                ..
            } => (current_x, current_y),
            SelectionState::Selected { rect, .. } => (rect.x, rect.y),
        };
        if let Some([r, g, b, _]) = self.monitor().pixel_rgba(lx, ly) {
            let text = if as_rgb {
                format!("rgb({r}, {g}, {b})")
            } else {
                format_hex_rgb(r, g, b)
            };
            if copy_text_to_clipboard(&text).is_ok() {
                self.close_session(window, cx);
            }
        }
    }

    fn finalize_pointer_release(
        &mut self,
        lx: i32,
        ly: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        win_window::unclip_cursor();
        win_window::release_mouse_capture();
        if self.adjust_drag.take().is_some() {
            cx.notify();
            return;
        }
        let Some((start_x, start_y)) = self.drag_origin.take() else {
            return;
        };
        let moved = (lx - start_x).abs() >= 4 || (ly - start_y).abs() >= 4;

        if moved && self.mode != CaptureMode::Window {
            let rect = PhysicalRect::from_points(start_x, start_y, lx, ly);
            if rect.width >= 4 && rect.height >= 4 {
                self.state = SelectionState::Selected {
                    rect,
                    is_window_capture: false,
                };
                if self.mode == CaptureMode::Ocr {
                    self.ocr_selection(window, cx);
                    return;
                }
                if self.mode == CaptureMode::Scroll {
                    self.start_scroll_capture(window, cx);
                    return;
                }
                if self.mode == CaptureMode::RecordMp4 {
                    self.start_recording(crate::recorder::RecordFormat::Mp4, window, cx);
                    return;
                }
                if self.mode == CaptureMode::RecordGif {
                    self.start_recording(crate::recorder::RecordFormat::Gif, window, cx);
                    return;
                }
                if self.mode == CaptureMode::Region && self.config.instant_copy_on_release {
                    self.copy_selection(window, cx);
                    return;
                }
                cx.notify();
                return;
            }
        }

        // Single-click window snap capture.
        let mon = self.monitor();
        let screen_x = mon.bounds.x + lx;
        let screen_y = mon.bounds.y + ly;
        if let Some(win_rect) = self
            .desktop
            .window_at_point(screen_x, screen_y, mon.bounds)
            .map(|w| to_monitor_local(w, mon.bounds))
        {
            self.state = SelectionState::Selected {
                rect: win_rect,
                is_window_capture: true,
            };
            if self.mode == CaptureMode::Ocr {
                self.ocr_selection(window, cx);
                return;
            }
            if self.mode == CaptureMode::Scroll {
                self.start_scroll_capture(window, cx);
                return;
            }
            if self.mode == CaptureMode::RecordMp4 {
                self.start_recording(crate::recorder::RecordFormat::Mp4, window, cx);
                return;
            }
            if self.mode == CaptureMode::RecordGif {
                self.start_recording(crate::recorder::RecordFormat::Gif, window, cx);
                return;
            }
            cx.notify();
            return;
        }

        // If no drag occurred and no window was hit, return to Hovering so snapping keeps working.
        if matches!(self.state, SelectionState::Dragging { .. }) {
            self.state = SelectionState::Hovering {
                cursor_x: lx,
                cursor_y: ly,
                hovered_window: None,
            };
            cx.notify();
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (lx, ly) = self.to_local_px(event.position);

        // Guard against missed/swallowed WM_LBUTTONUP (e.g. releasing over a toolbar,
        // focus change, or OS drop) so drags never stay stuck until pressing Print again.
        if (self.adjust_drag.is_some() || self.drag_origin.is_some())
            && !win_window::is_left_mouse_down()
        {
            self.finalize_pointer_release(lx, ly, window, cx);
            return;
        }

        if let Some((handle, sx, sy, orig)) = self.adjust_drag {
            let mon = self.monitor();
            let next = adjust_selection_rect(
                orig,
                handle,
                lx - sx,
                ly - sy,
                mon.width as i32,
                mon.height as i32,
            );
            if let SelectionState::Selected {
                rect: prev,
                is_window_capture: false,
            } = self.state
            {
                if prev == next {
                    return;
                }
            }
            self.state = SelectionState::Selected {
                rect: next,
                is_window_capture: false,
            };
            cx.notify();
            return;
        }

        if let Some((start_x, start_y)) = self.drag_origin {
            let dx = (lx - start_x).abs();
            let dy = (ly - start_y).abs();
            if self.mode != CaptureMode::Window && (dx >= 4 || dy >= 4) {
                if let SelectionState::Dragging {
                    current_x,
                    current_y,
                    ..
                } = self.state
                {
                    if current_x == lx && current_y == ly {
                        return;
                    }
                }
                self.state = SelectionState::Dragging {
                    start_x,
                    start_y,
                    current_x: lx,
                    current_y: ly,
                };
                cx.notify();
                return;
            }
        }

        if let SelectionState::Hovering {
            cursor_x,
            cursor_y,
            ..
        } = self.state
        {
            if cursor_x == lx && cursor_y == ly {
                return;
            }
            let mon = self.monitor();
            let screen_x = mon.bounds.x + lx;
            let screen_y = mon.bounds.y + ly;
            let hovered_window = self
                .desktop
                .window_at_point(screen_x, screen_y, mon.bounds)
                .map(|w| to_monitor_local(w, mon.bounds));
            self.state = SelectionState::Hovering {
                cursor_x: lx,
                cursor_y: ly,
                hovered_window,
            };
            cx.notify();
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle);
        }
        if event.button == MouseButton::Right {
            self.close_session(window, cx);
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        self.adjust_drag = None;
        self.drag_origin = None;
        let mb = self.monitor().bounds;
        win_window::clip_cursor_rect(mb.x, mb.y, mb.width, mb.height);
        if let Ok(raw) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                win_window::capture_mouse(HWND(win32.hwnd.get() as *mut _));
            }
        }

        if let SelectionState::Selected {
            rect,
            is_window_capture,
        } = self.state
        {
            let (lx, ly) = self.to_local_px(event.position);
            let mon = self.monitor();
            let is_full_monitor = self.is_full_monitor_rect(rect);
            if self.mode != CaptureMode::Window && !is_full_monitor && !is_window_capture {
                if let Some(handle) =
                    hit_test_selection_handle(lx, ly, rect, mon.scale_factor)
                {
                    self.adjust_drag = Some((handle, lx, ly, rect));
                    return;
                }
            }
            // Clicking outside quick bar & selection starts a fresh drag/hover unless in WindowOnly mode.
            self.drag_origin = Some((lx, ly));
            if self.mode != CaptureMode::Window {
                self.state = SelectionState::Dragging {
                    start_x: lx,
                    start_y: ly,
                    current_x: lx,
                    current_y: ly,
                };
            }
            cx.notify();
            return;
        }

        let (lx, ly) = self.to_local_px(event.position);
        self.drag_origin = Some((lx, ly));
    }

    fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        let (lx, ly) = self.to_local_px(event.position);
        self.finalize_pointer_release(lx, ly, window, cx);
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        if key == "escape" {
            self.close_session(window, cx);
            return;
        }

        if (key == "f" && !mods.control && !mods.alt) || (key == "a" && mods.control) {
            self.select_full_monitor(window, cx);
            return;
        }

        if key == "c" && !mods.control && !mods.alt {
            self.copy_eyedropper_color(mods.shift, window, cx);
            return;
        }

        if (key == "enter" || (key == "c" && mods.control))
            && matches!(self.state, SelectionState::Selected { .. })
        {
            self.copy_selection(window, cx);
            return;
        }

        if key == "s" && mods.control && matches!(self.state, SelectionState::Selected { .. }) {
            self.save_selection(window, cx);
        }
    }

    fn render_scrim_and_selection(
        &self,
        rect: PhysicalRect,
        is_window: bool,
        show_handles: bool,
    ) -> impl IntoElement {
        let mon = self.monitor();
        let scale = mon.scale_factor;
        let total_w = physical_to_logical(mon.width as i32, scale);
        let total_h = physical_to_logical(mon.height as i32, scale);

        let sel_l = physical_to_logical(rect.x, scale);
        let sel_t = physical_to_logical(rect.y, scale);
        let sel_w = physical_to_logical(rect.width, scale);
        let sel_h = physical_to_logical(rect.height, scale);
        let sel_r = sel_l + sel_w;
        let sel_b = sel_t + sel_h;

        let scrim = self.palette.scrim;
        let border_color = self.palette.accent;

        let badge_text = if is_window {
            format!("Window  {} × {}", rect.width, rect.height)
        } else {
            format!("{} × {}", rect.width, rect.height)
        };
        let badge_top = if sel_t > 32.0 {
            sel_t - 28.0
        } else {
            sel_t + 8.0
        };
        let badge_left = sel_l.clamp(8.0, (total_w - 160.0).max(8.0));

        div()
            .absolute()
            .inset_0()
            // Top scrim
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .w(px(total_w))
                    .h(px(sel_t.max(0.0)))
                    .bg(scrim),
            )
            // Bottom scrim
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(sel_b))
                    .w(px(total_w))
                    .h(px((total_h - sel_b).max(0.0)))
                    .bg(scrim),
            )
            // Left scrim
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(sel_t))
                    .w(px(sel_l.max(0.0)))
                    .h(px(sel_h.max(0.0)))
                    .bg(scrim),
            )
            // Right scrim
            .child(
                div()
                    .absolute()
                    .left(px(sel_r))
                    .top(px(sel_t))
                    .w(px((total_w - sel_r).max(0.0)))
                    .h(px(sel_h.max(0.0)))
                    .bg(scrim),
            )
            // Selection border
            .child(
                div()
                    .absolute()
                    .left(px(sel_l))
                    .top(px(sel_t))
                    .w(px(sel_w))
                    .h(px(sel_h))
                    .border_2()
                    .border_color(border_color)
                    .when(is_window, |d| d.rounded(px(8.0))),
            )
            // Dimensions pill
            .child(
                div()
                    .absolute()
                    .left(px(badge_left))
                    .top(px(badge_top))
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .text_xs()
                    .text_color(self.palette.text_primary)
                    .child(SharedString::from(badge_text)),
            )
            .when(show_handles, |d| {
                let hs = 8.0f32;
                let half = hs * 0.5;
                let mid_x = sel_l + sel_w * 0.5;
                let mid_y = sel_t + sel_h * 0.5;
                let pts = [
                    (sel_l - half, sel_t - half),
                    (mid_x - half, sel_t - half),
                    (sel_r - half, sel_t - half),
                    (sel_r - half, mid_y - half),
                    (sel_r - half, sel_b - half),
                    (mid_x - half, sel_b - half),
                    (sel_l - half, sel_b - half),
                    (sel_l - half, mid_y - half),
                ];
                pts.into_iter().fold(d, |acc, (hx, hy)| {
                    acc.child(
                        div()
                            .absolute()
                            .left(px(hx))
                            .top(px(hy))
                            .w(px(hs))
                            .h(px(hs))
                            .rounded(px(2.0))
                            .bg(gpui::white())
                            .border_1()
                            .border_color(border_color),
                    )
                })
            })
    }

    fn render_pixel_loupe(&self, cursor_x: i32, cursor_y: i32) -> impl IntoElement {
        const GRID: i32 = 11;
        const HALF: i32 = GRID / 2;
        const CELL_PX: f32 = 9.0;
        const LOUPE_W: f32 = 158.0;
        const LOUPE_H: f32 = 176.0;

        let mon = self.monitor();
        let scale = mon.scale_factor;
        let total_w = physical_to_logical(mon.width as i32, scale);
        let total_h = physical_to_logical(mon.height as i32, scale);
        let cx_logical = physical_to_logical(cursor_x, scale);
        let cy_logical = physical_to_logical(cursor_y, scale);

        let left = if cx_logical + 20.0 + LOUPE_W <= total_w {
            cx_logical + 20.0
        } else {
            (cx_logical - 20.0 - LOUPE_W).max(8.0)
        };
        let top = if cy_logical + 20.0 + LOUPE_H <= total_h {
            cy_logical + 20.0
        } else {
            (cy_logical - 20.0 - LOUPE_H).max(8.0)
        };

        let [cr, cg, cb, _] = mon.pixel_rgba(cursor_x, cursor_y).unwrap_or([0, 0, 0, 255]);
        let hex = format_hex_rgb(cr, cg, cb);
        let center_color = gpui::Rgba {
            r: cr as f32 / 255.0,
            g: cg as f32 / 255.0,
            b: cb as f32 / 255.0,
            a: 1.0,
        };

        let mut grid_rgb = [[12u8, 14, 18]; 121];
        for row in 0..GRID {
            let dy = row - HALF;
            for col in 0..GRID {
                let dx = col - HALF;
                let px_x = cursor_x + dx;
                let px_y = cursor_y + dy;
                let [r, g, b, _] = mon.pixel_rgba(px_x, px_y).unwrap_or([12, 14, 18, 255]);
                grid_rgb[(row as usize) * (GRID as usize) + (col as usize)] = [r, g, b];
            }
        }

        let loupe_grid_px = (GRID as f32) * CELL_PX;
        let screen_x = mon.bounds.x + cursor_x;
        let screen_y = mon.bounds.y + cursor_y;

        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(LOUPE_W))
            .p_2()
            .rounded(px(10.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .border_1()
                    .border_color(self.palette.border)
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                for row in 0..(GRID as usize) {
                                    let row_off = row * (GRID as usize);
                                    let mut col = 0usize;
                                    while col < GRID as usize {
                                        let color_rgb = grid_rgb[row_off + col];
                                        let start_col = col;
                                        col += 1;
                                        while col < GRID as usize && grid_rgb[row_off + col] == color_rgb {
                                            col += 1;
                                        }
                                        let [r, g, b] = color_rgb;
                                        let bg = gpui::Rgba {
                                            r: r as f32 / 255.0,
                                            g: g as f32 / 255.0,
                                            b: b as f32 / 255.0,
                                            a: 1.0,
                                        };
                                        let span_bounds = Bounds::new(
                                            Point::new(
                                                bounds.origin.x + px((start_col as f32) * CELL_PX),
                                                bounds.origin.y + px((row as f32) * CELL_PX),
                                            ),
                                            size(px(((col - start_col) as f32) * CELL_PX), px(CELL_PX)),
                                        );
                                        window.paint_quad(fill(span_bounds, bg));
                                    }
                                }
                                let center_bounds = Bounds::new(
                                    Point::new(
                                        bounds.origin.x + px((HALF as f32) * CELL_PX),
                                        bounds.origin.y + px((HALF as f32) * CELL_PX),
                                    ),
                                    size(px(CELL_PX), px(CELL_PX)),
                                );
                                window.paint_quad(outline(
                                    center_bounds,
                                    gpui::white(),
                                    BorderStyle::Solid,
                                ));
                            },
                        )
                        .w(px(loupe_grid_px))
                        .h(px(loupe_grid_px)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(self.palette.text_primary)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .w(px(10.0))
                                    .h(px(10.0))
                                    .rounded(px(3.0))
                                    .bg(center_color)
                                    .border_1()
                                    .border_color(self.palette.border),
                            )
                            .child(SharedString::from(hex)),
                    )
                    .child(
                        div()
                            .text_color(self.palette.text_muted)
                            .child(SharedString::from(format!("{screen_x},{screen_y}"))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(self.palette.text_muted)
                    .child(SharedString::from(format!("rgb({cr}, {cg}, {cb})"))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(self.palette.text_muted)
                    .child("C: HEX  •  Shift+C: RGB"),
            )
    }

    fn render_quick_bar(
        &self,
        rect: PhysicalRect,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mon = self.monitor();
        let scale = mon.scale_factor;
        let total_w = physical_to_logical(mon.width as i32, scale);
        let total_h = physical_to_logical(mon.height as i32, scale);

        let sel_l = physical_to_logical(rect.x, scale);
        let sel_t = physical_to_logical(rect.y, scale);
        let sel_w = physical_to_logical(rect.width, scale);
        let sel_h = physical_to_logical(rect.height, scale);

        let bar_w = 458.0f32;
        let bar_h = 40.0f32;
        let left = (sel_l + sel_w * 0.5 - bar_w * 0.5).clamp(8.0, (total_w - bar_w - 8.0).max(8.0));
        let top = if sel_t + sel_h + 10.0 + bar_h <= total_h {
            sel_t + sel_h + 10.0
        } else if sel_t - 10.0 - bar_h >= 8.0 {
            sel_t - 10.0 - bar_h
        } else {
            (total_h - bar_h - 72.0).max(80.0)
        };

        let make_btn = |id: &'static str, label: &'static str, primary: bool| {
            let bg = if primary {
                self.palette.accent
            } else {
                self.palette.surface_elevated
            };
            let hover_bg = if primary {
                self.palette.accent_hover
            } else {
                self.palette.surface_elevated
            };
            let fg = if primary {
                gpui::black()
            } else {
                self.palette.text_primary
            };
            div()
                .id(id)
                .px_2p5()
                .py_1()
                .rounded(px(6.0))
                .bg(bg)
                .hover(|s| s.bg(hover_bg))
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(fg)
                .cursor_pointer()
                .child(label)
        };

        div()
            .id("quick-bar")
            .absolute()
            .left(px(left))
            .top(px(top))
            .h(px(bar_h))
            .px_2()
            .rounded(px(10.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    if this.drag_origin.is_some() || this.adjust_drag.is_some() {
                        this.on_mouse_up(event, window, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                make_btn("btn-copy", "Copy", true).on_click(cx.listener(|this, _, window, cx| {
                    this.copy_selection(window, cx);
                })),
            )
            .child(
                make_btn("btn-save", "Save", false).on_click(cx.listener(|this, _, window, cx| {
                    this.save_selection(window, cx);
                })),
            )
            .child(
                make_btn("btn-pin", "Pin", false).on_click(cx.listener(|this, _, window, cx| {
                    this.pin_selection(window, cx);
                })),
            )
            .child(
                make_btn("btn-beautify", "Studio", false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.open_studio(StudioTool::Select, window, cx);
                    },
                )),
            )
            .child(
                make_btn("btn-ocr", "Pull Text", false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.ocr_selection(window, cx);
                    },
                )),
            )
            .child(
                make_btn("btn-scan-qr", "Scan QR", false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.qr_selection(window, cx);
                    },
                )),
            )
                .child(
                    div()
                        .id("btn-cancel")
                        .px_2()
                        .py_1()
                        .rounded(px(6.0))
                        .text_xs()
                        .text_color(self.palette.danger)
                        .cursor_pointer()
                        .child("Esc")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_session(window, cx);
                        })),
                )
    }

    fn render_top_mode_panel(
        &self,
        mode_label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mode_btn = |id: &'static str,
                        label: &'static str,
                        active: bool,
                        is_record: bool| {
            let bg = if active {
                if is_record {
                    self.palette.danger
                } else {
                    self.palette.accent
                }
            } else {
                self.palette.surface_elevated
            };
            let hover_bg = if active {
                if is_record {
                    self.palette.danger
                } else {
                    self.palette.accent_hover
                }
            } else {
                self.palette.border
            };
            let fg = if active {
                if is_record {
                    gpui::white()
                } else {
                    gpui::black()
                }
            } else {
                self.palette.text_primary
            };
            div()
                .id(id)
                .px_2p5()
                .py_1()
                .rounded(px(7.0))
                .bg(bg)
                .hover(|s| s.bg(hover_bg))
                .border_1()
                .border_color(if active { bg } else { self.palette.border })
                .text_xs()
                .text_color(fg)
                .cursor_pointer()
                .child(label)
        };

        let mon = self.monitor();
        let is_full_selected = matches!(
            self.state,
            SelectionState::Selected { rect, .. }
                if rect.x == 0
                    && rect.y == 0
                    && rect.width == mon.width as i32
                    && rect.height == mon.height as i32
        );

        let divider = || {
            div()
                .w(px(1.0))
                .h(px(18.0))
                .mx_0p5()
                .bg(self.palette.border)
        };

        div()
            .absolute()
            .top(px(14.0))
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .id("top-mode-panel")
                    .px_2()
                    .py_1p5()
                    .rounded(px(12.0))
                    .bg(self.palette.surface)
                    .border_1()
                    .border_color(self.palette.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseUpEvent, window, cx| {
                            if this.drag_origin.is_some() || this.adjust_drag.is_some() {
                                this.on_mouse_up(event, window, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        mode_btn(
                            "mode-region",
                            "Region",
                            self.mode == CaptureMode::Region && !is_full_selected,
                            false,
                        )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_mode(CaptureMode::Region, window, cx);
                            })),
                    )
                    .child(
                        mode_btn("mode-full", "Full", is_full_selected, false).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.select_full_monitor(window, cx);
                            }),
                        ),
                    )
                    .child(divider())
                    .child(
                        mode_btn("mode-scroll", "Scroll", self.mode == CaptureMode::Scroll, false)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_mode(CaptureMode::Scroll, window, cx);
                            })),
                    )
                    .child(
                        mode_btn("mode-ocr", "Pull Text", self.mode == CaptureMode::Ocr, false)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_mode(CaptureMode::Ocr, window, cx);
                            })),
                    )
                    .child(divider())
                    .child(
                        mode_btn(
                            "mode-mp4",
                            "● MP4",
                            self.mode == CaptureMode::RecordMp4,
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_mode(CaptureMode::RecordMp4, window, cx);
                        })),
                    )
                    .child(
                        mode_btn(
                            "mode-gif",
                            "● GIF",
                            self.mode == CaptureMode::RecordGif,
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_mode(CaptureMode::RecordGif, window, cx);
                        })),
                    )
                    .child(divider())
                    .child(
                        div()
                            .id("btn-top-cancel")
                            .px_2()
                            .py_1()
                            .rounded(px(7.0))
                            .bg(self.palette.surface_elevated)
                            .hover(|s| s.bg(self.palette.border))
                            .border_1()
                            .border_color(self.palette.border)
                            .text_xs()
                            .text_color(self.palette.danger)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_session(window, cx);
                            }))
                            .child("✕"),
                    ),
            )
            .child(
                div()
                    .px_2p5()
                    .py_0p5()
                    .rounded(px(999.0))
                    .bg(self.palette.surface)
                    .border_1()
                    .border_color(self.palette.border)
                    .text_xs()
                    .text_color(self.palette.text_muted)
                    .child(SharedString::from(
                        self.toast.clone().unwrap_or_else(|| mode_label.to_owned()),
                    )),
            )
    }
}

impl Render for OverlayView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode_label = match self.mode {
            CaptureMode::Region => "Drag region  •  Click window  •  F full screen  •  C color  •  Esc cancel",
            CaptureMode::Window => "Click any window to capture  •  C color  •  Esc cancel",
            CaptureMode::Scroll => "Select scrollable region  •  Esc cancel",
            CaptureMode::RecordMp4 => "Select region to record MP4  •  Esc cancel",
            CaptureMode::RecordGif => "Select region to record GIF  •  Esc cancel",
            CaptureMode::Ocr => "Select region to Pull Text  •  C color  •  Esc cancel",
        };

        let mut root = div()
            .id("lumen-overlay-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(gpui::rgba(0x00000001))
            .cursor(CursorStyle::Crosshair)
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down));

        match &self.state {
            SelectionState::Hovering {
                cursor_x,
                cursor_y,
                hovered_window,
            } => {
                if let Some(win_rect) = hovered_window {
                    root = root.child(self.render_scrim_and_selection(*win_rect, true, false));
                } else {
                    root = root.child(div().absolute().inset_0().bg(self.palette.scrim));
                }
                root = root.child(self.render_pixel_loupe(*cursor_x, *cursor_y));
            }
            SelectionState::Dragging {
                start_x,
                start_y,
                current_x,
                current_y,
            } => {
                let rect = PhysicalRect::from_points(*start_x, *start_y, *current_x, *current_y);
                if !rect.is_empty() {
                    root = root.child(self.render_scrim_and_selection(rect, false, false));
                } else {
                    root = root.child(div().absolute().inset_0().bg(self.palette.scrim));
                }
                root = root.child(self.render_pixel_loupe(*current_x, *current_y));
            }
            SelectionState::Selected {
                rect,
                is_window_capture,
            } => {
                let rect_copy = *rect;
                let is_win = *is_window_capture;
                let is_moving = matches!(self.adjust_drag, Some((_, _, _, orig)) if orig != rect_copy);
                root = root.child(self.render_scrim_and_selection(rect_copy, is_win, !is_win));
                if !is_moving {
                    root = root.child(self.render_quick_bar(rect_copy, cx));
                }
            }
        }

        // Top-center floating mode switcher panel + subtle hint banner
        root = root.child(self.render_top_mode_panel(mode_label, cx));

        root
    }
}
