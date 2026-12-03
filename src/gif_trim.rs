use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, KeyDownEvent, ObjectFit, Point, Render,
    RenderImage, SharedString, Window, WindowBounds, WindowOptions, div, img, prelude::*, px, size,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::capture::{self, rgba_to_render_image};
use crate::config::Config;
use crate::gif_encode;
use crate::recorder::{self, RecordFormat};
use crate::theme::ThemePalette;
use crate::win_window;

/// Captured GIF frames ready for interactive start/end trimming before encoding.
pub struct RecordedGifClip {
    pub path: PathBuf,
    pub width: u16,
    pub height: u16,
    pub delay_cs: u16,
    pub frames: Vec<RgbaImage>,
}

/// Lightweight post-recording GIF preview and trim window.
pub struct GifTrimWindow;

impl GifTrimWindow {
    pub fn open(clip: RecordedGifClip, config: Config, cx: &mut App) -> Result<()> {
        if clip.frames.is_empty() {
            let _ = fs::remove_file(&clip.path);
            return Ok(());
        }

        let (work, _) = win_window::primary_work_area();
        let w = 620.0f32.min((work.width - 40).max(420) as f32);
        let h = 500.0f32.min((work.height - 40).max(380) as f32);
        let x = work.x + ((work.width as f32 - w) * 0.5).round() as i32;
        let y = work.y + ((work.height as f32 - h) * 0.5).round() as i32;

        let palette = config.theme.palette();
        let previews: Vec<Arc<RenderImage>> = clip
            .frames
            .iter()
            .map(rgba_to_render_image)
            .collect();
        if previews.is_empty() {
            let _ = fs::remove_file(&clip.path);
            return Ok(());
        }

        let delay_ms = (clip.delay_cs as u64 * 10).max(30);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(x as f32), px(y as f32)),
                size: size(px(w), px(h)),
            })),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Lumen — Trim GIF".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            ..Default::default()
        };

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    win_window::install_settingchange_guard(hwnd);
                }
            }
            let total = clip.frames.len();
            cx.new(|cx| GifTrimView {
                clip,
                previews,
                config,
                palette,
                focus_handle: cx.focus_handle(),
                start_idx: 0,
                end_idx: total.saturating_sub(1),
                playhead: 0,
                playing: true,
                saving: false,
            })
        })?;

        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                let keep_going = handle
                    .update(cx, |view, _, cx| {
                        if view.playing && !view.saving {
                            if view.playhead >= view.end_idx || view.playhead < view.start_idx {
                                view.playhead = view.start_idx;
                            } else {
                                view.playhead += 1;
                            }
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        Ok(())
    }
}

struct GifTrimView {
    clip: RecordedGifClip,
    previews: Vec<Arc<RenderImage>>,
    config: Config,
    palette: ThemePalette,
    focus_handle: FocusHandle,
    start_idx: usize,
    end_idx: usize,
    playhead: usize,
    playing: bool,
    saving: bool,
}

impl GifTrimView {
    fn save_and_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.playing = false;
        cx.notify();

        let start = self.start_idx.min(self.clip.frames.len().saturating_sub(1));
        let end = self
            .end_idx
            .max(start)
            .min(self.clip.frames.len().saturating_sub(1));
        let path = self.clip.path.clone();
        let width = self.clip.width;
        let height = self.clip.height;
        let delay_cs = self.clip.delay_cs;
        let frames = self.clip.frames[start..=end].to_vec();
        let cfg = self.config.clone();

        window.remove_window();

        App::defer(cx, move |cx| {
            cx.spawn(async move |cx| {
                let path_bg = path.clone();
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        gif_encode::encode_gif_frames(&path_bg, width, height, delay_cs, &frames)
                    })
                    .await;
                if res.is_ok() && path.exists() {
                    let _ = capture::copy_file_to_clipboard(&path);
                    let _ = cx.update(|cx| {
                        let _ = recorder::open_done_card(path, RecordFormat::Gif, cfg, cx);
                    });
                }
            })
            .detach();
        });
    }

    fn discard(&mut self, window: &mut Window) {
        let _ = fs::remove_file(&self.clip.path);
        window.remove_window();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.discard(window);
        } else if key == "space" {
            self.playing = !self.playing;
            cx.notify();
        } else if key == "enter" {
            self.save_and_copy(window, cx);
        }
    }
}

impl Render for GifTrimView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.previews.len().max(1);
        let idx = self.playhead.min(total - 1);
        let preview = self.previews[idx].clone();
        let start_pct = (self.start_idx as f32 / (total - 1).max(1) as f32) * 100.0;
        let end_pct = (self.end_idx as f32 / (total - 1).max(1) as f32) * 100.0;
        let play_pct = (idx as f32 / (total - 1).max(1) as f32) * 100.0;
        let trimmed_count = self.end_idx.saturating_sub(self.start_idx) + 1;
        let secs = (trimmed_count as f32 * self.clip.delay_cs as f32) / 100.0;

        let btn = |id: &'static str, label: &'static str, primary: bool, danger: bool| {
            div()
                .id(id)
                .px_2p5()
                .py_1()
                .rounded(px(6.0))
                .bg(if primary {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(if primary {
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
            .id("lumen-gif-trim-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .p_3()
            .bg(self.palette.surface)
            .flex()
            .flex_col()
            .gap_3()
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
                            .child("GIF Preview & Trim"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child(SharedString::from(format!(
                                "{} / {} frames ({:.1}s)",
                                trimmed_count, total, secs
                            ))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(180.0))
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(
                        img(preview)
                            .max_w_full()
                            .max_h_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(14.0))
                    .rounded(px(7.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .absolute()
                            .top(px(1.0))
                            .bottom(px(1.0))
                            .left(gpui::relative(start_pct / 100.0))
                            .w(gpui::relative(((end_pct - start_pct).max(2.0)) / 100.0))
                            .rounded(px(5.0))
                            .bg(self.palette.accent),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .left(gpui::relative(play_pct / 100.0))
                            .w(px(3.0))
                            .bg(gpui::white()),
                    ),
            )
            .child(
                div()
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
                            .gap_1p5()
                            .child(
                                btn(
                                    "gif-play-pause",
                                    if self.playing { "Pause" } else { "Play" },
                                    false,
                                    false,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.playing = !this.playing;
                                    cx.notify();
                                })),
                            )
                            .child(
                                btn("gif-start-minus", "Start -", false, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.start_idx = this.start_idx.saturating_sub(1);
                                        this.playhead = this.start_idx;
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                btn("gif-start-plus", "Start +", false, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if this.start_idx < this.end_idx {
                                            this.start_idx += 1;
                                            this.playhead = this.start_idx;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            )
                            .child(
                                btn("gif-end-minus", "End -", false, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if this.end_idx > this.start_idx {
                                            this.end_idx -= 1;
                                            this.playhead = this.end_idx;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            )
                            .child(
                                btn("gif-end-plus", "End +", false, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if this.end_idx + 1 < this.previews.len() {
                                            this.end_idx += 1;
                                            this.playhead = this.end_idx;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                btn("gif-discard", "Discard", false, true).on_click(
                                    cx.listener(|this, _, window, _| {
                                        this.discard(window);
                                    }),
                                ),
                            )
                            .child(
                                btn("gif-save-copy", "Save & Copy", true, false).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.save_and_copy(window, cx);
                                    }),
                                ),
                            ),
                    ),
            )
    }
}
