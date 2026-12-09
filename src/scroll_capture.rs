use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Point, Render, SharedString, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions, div,
    prelude::*, px, size,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_RBUTTON};

use crate::beautify::{StudioTool, StudioWindow};
use crate::capture::{self, PhysicalRect};
use crate::config::Config;
use crate::history;
use crate::theme::ThemePalette;
use crate::win_hooks;
use crate::win_window;

/// Outcome of attempting to vertically stitch `bottom` below `top`.
#[derive(Debug, Clone, PartialEq)]
pub enum StitchOutcome {
    Stitched(RgbaImage),
    Identical,
    NoMatch,
}

fn region_mean_sad(
    a: &RgbaImage,
    a_y0: u32,
    b: &RgbaImage,
    b_y0: u32,
    rows: u32,
) -> f32 {
    let raw_w = a.width().min(b.width());
    // Exclude rightmost 18px when wide enough so a moving scrollbar thumb does not skew the score.
    let w = if raw_w > 80 { raw_w - 18 } else { raw_w };
    if w == 0 || rows == 0 {
        return f32::MAX;
    }
    let step_x = (w / 120).max(1);
    let step_y = (rows / 48).max(1);
    let mut diff = 0u64;
    let mut samples = 0u64;

    let mut row = 0;
    while row < rows {
        let ay = a_y0 + row;
        let by = b_y0 + row;
        let mut x = 0;
        while x < w {
            let pa = a.get_pixel(x, ay).0;
            let pb = b.get_pixel(x, by).0;
            diff += pa[0].abs_diff(pb[0]) as u64
                + pa[1].abs_diff(pb[1]) as u64
                + pa[2].abs_diff(pb[2]) as u64;
            samples += 3;
            x += step_x;
        }
        row += step_y;
    }

    if samples == 0 {
        f32::MAX
    } else {
        diff as f32 / samples as f32
    }
}

/// Searches for the vertical overlap between the bottom of `top` and top of `bottom`,
/// returning a merged image when a reliable scroll seam is found.
pub fn stitch_vertical_frames(top: &RgbaImage, bottom: &RgbaImage) -> StitchOutcome {
    let w = top.width();
    let bh = bottom.height();
    let th = top.height();
    if w == 0 || bh < 16 || th < bh || bottom.width() != w {
        return StitchOutcome::NoMatch;
    }

    // Detect reaching the bottom of the scroll container (unchanged viewport).
    let tail_sad = region_mean_sad(top, th - bh, bottom, 0, bh);
    if tail_sad < 1.2 {
        return StitchOutcome::Identical;
    }

    let min_overlap = (bh / 8).clamp(12, 48);
    let max_overlap = bh.saturating_sub(8).max(min_overlap + 1);
    let mut best_overlap = 0u32;
    let mut best_sad = f32::MAX;

    // Step by 2px initially for speed, then refine +-2px around best candidate.
    let mut overlap = min_overlap;
    while overlap <= max_overlap {
        let sad = region_mean_sad(top, th - overlap, bottom, 0, overlap);
        if sad < best_sad {
            best_sad = sad;
            best_overlap = overlap;
        }
        overlap += 2;
    }

    let refine_lo = best_overlap.saturating_sub(2).max(min_overlap);
    let refine_hi = (best_overlap + 2).min(max_overlap);
    for cand in refine_lo..=refine_hi {
        let sad = region_mean_sad(top, th - cand, bottom, 0, cand);
        if sad < best_sad {
            best_sad = sad;
            best_overlap = cand;
        }
    }

    // Fallback for apps/webpages with a sticky header or footer inside the captured region:
    // compare only the interior band of the overlap if full-overlap match failed.
    if best_sad > 26.0 && bh > 160 {
        let margin_top = (bh / 6).min(72);
        let margin_bot = (bh / 8).min(56);
        let min_interior_ov = (margin_top + margin_bot + 24).max(min_overlap);
        if min_interior_ov < max_overlap {
            let mut int_best_ov = 0u32;
            let mut int_best_sad = f32::MAX;
            let mut ov = min_interior_ov;
            while ov <= max_overlap {
                let cmp_rows = ov - margin_top - margin_bot;
                let sad = region_mean_sad(
                    top,
                    th - ov + margin_top,
                    bottom,
                    margin_top,
                    cmp_rows,
                );
                if sad < int_best_sad {
                    int_best_sad = sad;
                    int_best_ov = ov;
                }
                ov += 2;
            }
            let r_lo = int_best_ov.saturating_sub(2).max(min_interior_ov);
            let r_hi = (int_best_ov + 2).min(max_overlap);
            for cand in r_lo..=r_hi {
                let cmp_rows = cand - margin_top - margin_bot;
                let sad = region_mean_sad(top, th - cand + margin_top, bottom, margin_top, cmp_rows);
                if sad < int_best_sad {
                    int_best_sad = sad;
                    int_best_ov = cand;
                }
            }
            if int_best_sad < best_sad {
                best_sad = int_best_sad;
                best_overlap = int_best_ov;
            }
        }
    }

    let new_rows = bh.saturating_sub(best_overlap);
    if best_sad > 26.0 || new_rows < 6 {
        return StitchOutcome::NoMatch;
    }

    let top_bytes = (w as usize) * (th as usize) * 4;
    let row_bytes = (w as usize) * 4;
    let bot_offset = (best_overlap as usize) * row_bytes;
    let new_bytes = (new_rows as usize) * row_bytes;
    let mut buf = Vec::with_capacity(top_bytes + new_bytes);
    buf.extend_from_slice(&top.as_raw()[..top_bytes]);
    buf.extend_from_slice(&bottom.as_raw()[bot_offset..bot_offset + new_bytes]);
    let merged = RgbaImage::from_raw(w, th + new_rows, buf)
        .expect("merged scroll capture buffer dimensions");
    StitchOutcome::Stitched(merged)
}

struct ScrollState {
    handle: AnyWindowHandle,
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

static ACTIVE_SCROLL: OnceLock<Mutex<Option<ScrollState>>> = OnceLock::new();

fn active_scroll() -> &'static Mutex<Option<ScrollState>> {
    ACTIVE_SCROLL.get_or_init(|| Mutex::new(None))
}

/// Manages an interactive auto-scrolling capture session.
pub struct ScrollCaptureSession;

impl ScrollCaptureSession {
    /// Starts auto-scrolling within `screen_rect` starting from `initial` and opens Studio on completion.
    pub fn start(
        screen_rect: PhysicalRect,
        initial: RgbaImage,
        config: Config,
        cx: &mut App,
    ) -> Result<()> {
        Self::close_active(cx);

        let (work, _) = win_window::primary_work_area();
        let w = 396i32;
        let h = 54i32;
        let x = work.x + (work.width - w) / 2;
        let y = work.y + 18;

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(x as f32), px(y as f32)),
                size: size(px(w as f32), px(h as f32)),
            })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };

        let stop_requested = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop_view = stop_requested.clone();
        let cancel_view = cancelled.clone();
        let palette = config.theme.palette();
        let init_height = initial.height();

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    let _ = win_window::style_overlay_window(hwnd, x, y, w, h, false);
                    win_window::exclude_from_capture(hwnd);
                }
            }
            cx.new(|_| ScrollHudView {
                frames: 1,
                total_height: init_height,
                palette,
                stop_requested: stop_view,
                cancelled: cancel_view,
            })
        })?;

        let any_handle: AnyWindowHandle = handle.into();
        *active_scroll().lock().expect("scroll lock") = Some(ScrollState {
            handle: any_handle,
            stop_requested: stop_requested.clone(),
            cancelled: cancelled.clone(),
        });
        win_hooks::set_scroll_hooks(true, Some(stop_requested.clone()), Some(cancelled.clone()));

        cx.spawn(async move |cx| {
            let mut stitched = initial;
            let mut frames = 1u32;
            let center_x = screen_rect.x + screen_rect.width / 2;
            let center_y = screen_rect.y + screen_rect.height / 2;

            // Brief settle after overlay closes so the target window receives wheel input cleanly.
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;

            // Keep scrolling and stitching until the user stops (Esc / Space / Right-click / HUD).
            // Safety cap at 500 frames (~32k px) to prevent unbounded memory growth.
            for _ in 0..500 {
                if stop_requested.load(Ordering::SeqCst) || cancelled.load(Ordering::SeqCst) {
                    break;
                }

                // Do not yank the cursor away if the user is hovering the HUD Done/Cancel buttons.
                let over_hud = capture::cursor_screen_pos().is_some_and(|(cx_pos, cy_pos)| {
                    cx_pos >= x && cx_pos <= x + w && cy_pos >= y && cy_pos <= y + h
                });
                if !over_hud {
                    // Move cursor first, let Windows route hover/focus, then send 1.5 wheel notches.
                    capture::send_scroll_wheel_at(center_x, center_y, 0);
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                    capture::send_scroll_wheel_at(center_x, center_y, -180);
                }

                for _ in 0..10 {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                    if stop_requested.load(Ordering::SeqCst) || cancelled.load(Ordering::SeqCst) {
                        break;
                    }
                    if unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) } < 0 {
                        stop_requested.store(true, Ordering::SeqCst);
                        break;
                    }
                }

                if stop_requested.load(Ordering::SeqCst) || cancelled.load(Ordering::SeqCst) {
                    break;
                }

                let Ok(next_frame) = capture::capture_screen_rect_rgba(screen_rect) else {
                    continue;
                };

                if let StitchOutcome::Stitched(merged) =
                    stitch_vertical_frames(&stitched, &next_frame)
                {
                    stitched = merged;
                    frames += 1;
                    let h_now = stitched.height();
                    let _ = handle.update(cx, |view, _, cx| {
                        view.frames = frames;
                        view.total_height = h_now;
                        cx.notify();
                    });
                }
            }

            win_hooks::set_scroll_hooks(false, None, None);
            let was_cancelled = cancelled.load(Ordering::SeqCst);
            let _ = handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
            clear_if_matches(any_handle);

            if !was_cancelled {
                let cfg_for_hist = config.clone();
                let _ = history::record_capture(&stitched, cfg_for_hist.history_limit);
                let _ = cx.update(|cx| {
                    let _ = StudioWindow::open(stitched, StudioTool::Select, config, cx);
                });
            }
        })
        .detach();

        Ok(())
    }

    /// Cancels and closes any active scrolling capture session.
    pub fn close_active(cx: &mut App) {
        win_hooks::set_scroll_hooks(false, None, None);
        let Some(state) = active_scroll().lock().expect("scroll lock").take() else {
            return;
        };
        state.cancelled.store(true, Ordering::SeqCst);
        state.stop_requested.store(true, Ordering::SeqCst);
        let _ = state.handle.update(cx, |_, window, _| {
            uninstall_guard(window);
            window.remove_window();
        });
    }
}

fn clear_if_matches(handle: AnyWindowHandle) {
    let mut slot = active_scroll().lock().expect("scroll lock");
    if let Some(ref current) = *slot {
        if current.handle.window_id() == handle.window_id() {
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

struct ScrollHudView {
    frames: u32,
    total_height: u32,
    palette: ThemePalette,
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl Render for ScrollHudView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chip = |id: SharedString, label: SharedString, accent: bool, danger: bool| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .bg(if accent {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(if accent {
                    gpui::black()
                } else if danger {
                    self.palette.danger
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        div()
            .id("lumen-scroll-hud")
            .size_full()
            .px_3()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.accent)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(self.palette.text_primary)
                    .child(SharedString::from(format!(
                        "Scrolling • {}f ({}px)",
                        self.frames, self.total_height
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        chip("scroll-finish".into(), "Done & Stitch".into(), true, false).on_click(
                            cx.listener(|this, _, _, _| {
                                this.stop_requested.store(true, Ordering::SeqCst);
                            }),
                        ),
                    )
                    .child(
                        chip("scroll-cancel".into(), "Cancel".into(), false, true).on_click(
                            cx.listener(|this, _, window, _| {
                                this.cancelled.store(true, Ordering::SeqCst);
                                this.stop_requested.store(true, Ordering::SeqCst);
                                clear_if_matches(Window::window_handle(window));
                                uninstall_guard(window);
                                window.remove_window();
                            }),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn synthetic_document(total_h: u32) -> RgbaImage {
        let w = 120u32;
        let mut img = RgbaImage::new(w, total_h);
        for y in 0..total_h {
            for x in 0..w {
                let band = (y / 8) as u8;
                let r = ((x * 3 + y * 5) % 251) as u8;
                let g = ((band.wrapping_mul(37)).wrapping_add((x % 19) as u8)) % 255;
                let b = ((y * 11 + x * 7) % 247) as u8;
                img.put_pixel(x, y, Rgba([r, g, b, 255]));
            }
        }
        img
    }

    #[test]
    fn stitch_vertical_frames_merges_overlapping_scroll_and_detects_end() {
        let doc = synthetic_document(260);
        let frame1 = image::imageops::crop_imm(&doc, 0, 0, 120, 120).to_image();
        let frame2 = image::imageops::crop_imm(&doc, 0, 70, 120, 120).to_image();
        let frame3 = image::imageops::crop_imm(&doc, 0, 140, 120, 120).to_image();

        let StitchOutcome::Stitched(merged12) = stitch_vertical_frames(&frame1, &frame2) else {
            panic!("expected stitched 1+2");
        };
        assert_eq!(merged12.height(), 190);

        let StitchOutcome::Stitched(merged123) = stitch_vertical_frames(&merged12, &frame3) else {
            panic!("expected stitched 12+3");
        };
        assert_eq!(merged123.height(), 260);
        assert_eq!(merged123.get_pixel(45, 255), doc.get_pixel(45, 255));

        assert_eq!(stitch_vertical_frames(&merged123, &frame3), StitchOutcome::Identical);
    }

    #[test]
    fn stitch_vertical_frames_handles_sticky_header() {
        let doc = synthetic_document(500);
        let mut frame1 = image::imageops::crop_imm(&doc, 0, 0, 120, 240).to_image();
        let mut frame2 = image::imageops::crop_imm(&doc, 0, 80, 120, 240).to_image();
        // Paint a 32px fixed header at the top of both frames.
        for frame in [&mut frame1, &mut frame2] {
            for y in 0..32 {
                for x in 0..120 {
                    frame.put_pixel(x, y, Rgba([25, 30, 45, 255]));
                }
            }
        }
        let StitchOutcome::Stitched(merged) = stitch_vertical_frames(&frame1, &frame2) else {
            panic!("expected sticky-header frames to stitch");
        };
        assert_eq!(merged.height(), 320);
    }
}
