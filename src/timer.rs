use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, MouseButton, Point, Render, SharedString,
    Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
    div, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::config::Config;
use crate::theme::ThemePalette;
use crate::win_hooks::CaptureCommand;
use crate::win_window;

struct TimerState {
    handle: AnyWindowHandle,
    cancelled: Arc<AtomicBool>,
}

static ACTIVE_TIMER: OnceLock<Mutex<Option<TimerState>>> = OnceLock::new();

fn active_timer() -> &'static Mutex<Option<TimerState>> {
    ACTIVE_TIMER.get_or_init(|| Mutex::new(None))
}

/// Manages a floating, non-capturable countdown pill for delayed captures.
pub struct TimerOverlay;

impl TimerOverlay {
    /// Starts a `seconds` countdown pill that triggers `CaptureCommand::Region` when it finishes.
    pub fn start(
        seconds: u64,
        config: Config,
        tx: Sender<CaptureCommand>,
        cx: &mut App,
    ) -> Result<()> {
        Self::close_active(cx);

        let secs = seconds.max(1);
        let (work, _) = win_window::primary_work_area();
        let w = 236i32;
        let h = 52i32;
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

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_view = cancelled.clone();
        let palette = config.theme.palette();

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    let _ = win_window::style_overlay_window(hwnd, x, y, w, h, false);
                    win_window::exclude_from_capture(hwnd);
                }
            }
            cx.new(|_| TimerPillView {
                remaining: secs,
                palette,
                cancelled: cancel_view,
            })
        })?;

        let any_handle: AnyWindowHandle = handle.into();
        *active_timer().lock().expect("timer lock") = Some(TimerState {
            handle: any_handle,
            cancelled: cancelled.clone(),
        });

        cx.spawn(async move |cx| {
            for rem in (1..=secs).rev() {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                let updated = handle.update(cx, |view, _, cx| {
                    view.remaining = rem;
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
            }

            if cancelled.load(Ordering::SeqCst) {
                return;
            }

            let _ = handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
            clear_if_matches(any_handle);

            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            if !cancelled.load(Ordering::SeqCst) {
                let _ = tx.send(CaptureCommand::Region);
            }
        })
        .detach();

        Ok(())
    }

    /// Cancels and closes any active countdown timer pill.
    pub fn close_active(cx: &mut App) {
        let Some(state) = active_timer().lock().expect("timer lock").take() else {
            return;
        };
        state.cancelled.store(true, Ordering::SeqCst);
        let _ = state.handle.update(cx, |_, window, _| {
            uninstall_guard(window);
            window.remove_window();
        });
    }
}

fn clear_if_matches(handle: AnyWindowHandle) {
    let mut slot = active_timer().lock().expect("timer lock");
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

struct TimerPillView {
    remaining: u64,
    palette: ThemePalette,
    cancelled: Arc<AtomicBool>,
}

impl Render for TimerPillView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("lumen-timer-pill")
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
                    .text_sm()
                    .text_color(self.palette.text_primary)
                    .child(SharedString::from(format!(
                        "Capturing in {}s...",
                        self.remaining
                    ))),
            )
            .child(
                div()
                    .id("timer-cancel-btn")
                    .px_2()
                    .py_1()
                    .rounded(px(6.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .text_xs()
                    .text_color(self.palette.danger)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, _| {
                        this.cancelled.store(true, Ordering::SeqCst);
                        let wid = Window::window_handle(window);
                        clear_if_matches(wid);
                        uninstall_guard(window);
                        window.remove_window();
                    }))
                    .child("✕ Cancel"),
            )
    }
}
