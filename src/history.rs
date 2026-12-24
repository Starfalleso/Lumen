use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, FocusHandle, KeyDownEvent,
    ObjectFit, Point, Render, RenderImage, SharedString, Window, WindowBounds, WindowOptions, div,
    img, prelude::*, px, size,
};
use image::imageops::FilterType;
use image::{ImageFormat, RgbaImage};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::beautify::{StudioTool, StudioWindow};
use crate::capture::{copy_image_to_clipboard, rgba_to_render_image};
use crate::config::{self, Config};
use crate::pin::PinWindow;
use crate::theme::ThemePalette;
use crate::win_window;

static HIST_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_HISTORIES: OnceLock<Mutex<Vec<AnyWindowHandle>>> = OnceLock::new();

fn active_histories() -> &'static Mutex<Vec<AnyWindowHandle>> {
    ACTIVE_HISTORIES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Persists `img` into `%LOCALAPPDATA%\lumen\history\` and prunes older files beyond `limit`.
pub fn record_capture(img: &RgbaImage, limit: usize) -> Result<PathBuf> {
    let dir = config::history_dir();
    record_capture_to_dir(img, &dir, limit)
}

/// Persists `img` into `dir` and prunes older PNG entries beyond `limit`.
pub fn record_capture_to_dir(img: &RgbaImage, dir: &Path, limit: usize) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("creating history directory {}", dir.display()))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = HIST_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("lumen_hist_{ms:016}_{seq:04}.png"));
    img.save_with_format(&path, ImageFormat::Png)
        .with_context(|| format!("writing history PNG {}", path.display()))?;
    let _ = prune_history_dir(dir, limit.clamp(1, 200));
    Ok(path)
}

/// Removes the oldest `.png` files in `dir` when total count exceeds `limit`, returning deleted count.
pub fn prune_history_dir(dir: &Path, limit: usize) -> Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut files = sorted_png_paths(dir);
    let mut removed = 0usize;
    while files.len() > limit {
        if let Some(oldest) = files.pop() {
            if fs::remove_file(&oldest).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Returns `(file_count, total_bytes)` for saved `.png` history files in `dir`.
pub fn history_stats(dir: &Path) -> (usize, u64) {
    let files = sorted_png_paths(dir);
    let total_bytes: u64 = files
        .iter()
        .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    (files.len(), total_bytes)
}

/// Deletes all saved `.png` history files in `dir`, returning the number removed.
pub fn clear_history_dir(dir: &Path) -> Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let files = sorted_png_paths(dir);
    let mut removed = 0usize;
    for path in files {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

fn sorted_png_paths(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(SystemTime, String, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        })
        .map(|p| {
            let mtime = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_owned();
            (mtime, name, p)
        })
        .collect();

    // Newest first (mtime desc, then filename desc).
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    items.into_iter().map(|(_, _, p)| p).collect()
}

#[derive(Clone)]
struct HistoryEntry {
    path: PathBuf,
    label: String,
    dims: String,
    thumb: Arc<RenderImage>,
}

fn load_history_entries(dir: &Path, limit: usize) -> Vec<HistoryEntry> {
    let paths = sorted_png_paths(dir);
    let mut out = Vec::new();
    for path in paths.into_iter().take(limit.max(1)) {
        let Ok(dyn_img) = image::open(&path) else {
            continue;
        };
        let rgba = dyn_img.to_rgba8();
        let w = rgba.width();
        let h = rgba.height();
        let scale = (230.0 / w.max(1) as f32)
            .min(140.0 / h.max(1) as f32)
            .min(1.0);
        let thumb_rgba = if scale < 0.99 {
            let tw = (w as f32 * scale).round().max(1.0) as u32;
            let th = (h as f32 * scale).round().max(1.0) as u32;
            image::imageops::resize(&rgba, tw, th, FilterType::Triangle)
        } else {
            rgba
        };
        let label = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Capture")
            .to_owned();
        out.push(HistoryEntry {
            path,
            label,
            dims: format!("{w} x {h}"),
            thumb: rgba_to_render_image(&thumb_rgba),
        });
    }
    out
}

/// Manages the Capture History Gallery window.
pub struct HistoryWindow;

impl HistoryWindow {
    /// Opens (or focuses) the Capture History Gallery window.
    pub fn open(config: Config, cx: &mut App) -> Result<()> {
        Self::close_all(cx);

        let (work, _) = win_window::primary_work_area();
        let w = 880.0f32.min((work.width - 60).max(620) as f32);
        let h = 600.0f32.min((work.height - 60).max(460) as f32);
        let x = work.x as f32 + (work.width as f32 - w) * 0.5;
        let y = work.y as f32 + (work.height as f32 - h) * 0.5;

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(x), px(y)),
                size: size(px(w), px(h)),
            })),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(SharedString::from("Lumen Capture History")),
                appears_transparent: false,
                ..Default::default()
            }),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(620.0), px(440.0))),
            ..Default::default()
        };

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    win_window::install_settingchange_guard(HWND(win32.hwnd.get() as *mut _));
                }
            }
            let view = cx.new(|cx| HistoryView::new(config, cx));
            let fh = view.read(cx).focus_handle.clone();
            window.focus(&fh);
            view
        })?;

        active_histories()
            .lock()
            .expect("history lock")
            .push(handle.into());
        Ok(())
    }

    /// Closes all open History Gallery windows.
    pub fn close_all(cx: &mut App) {
        let handles = std::mem::take(&mut *active_histories().lock().expect("history lock"));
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

struct HistoryView {
    config: Config,
    palette: ThemePalette,
    entries: Vec<HistoryEntry>,
    focus_handle: FocusHandle,
    toast: Option<String>,
}

impl HistoryView {
    fn new(config: Config, cx: &mut Context<Self>) -> Self {
        let palette = config.theme.palette();
        let entries = load_history_entries(&config::history_dir(), config.history_limit);
        Self {
            config,
            palette,
            entries,
            focus_handle: cx.focus_handle(),
            toast: None,
        }
    }

    fn reload_entries(&mut self, window: &mut Window) {
        let old = std::mem::take(&mut self.entries);
        for e in old {
            let _ = window.drop_image(e.thumb);
        }
        self.entries = load_history_entries(&config::history_dir(), self.config.history_limit);
    }

    fn close_self(&mut self, window: &mut Window) {
        let old = std::mem::take(&mut self.entries);
        for e in old {
            let _ = window.drop_image(e.thumb);
        }
        let wid = Window::window_handle(window).window_id();
        active_histories()
            .lock()
            .expect("history lock")
            .retain(|h| h.window_id() != wid);
        uninstall_guard(window);
        window.remove_window();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, _cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if key == "escape" || (mods.control && key == "w") {
            self.close_self(window);
        }
    }
}

impl Render for HistoryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let btn = |id: SharedString, label: SharedString, danger: bool| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .bg(self.palette.surface)
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(if danger {
                    self.palette.danger
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        let header = div()
            .h(px(52.0))
            .w_full()
            .px_4()
            .bg(self.palette.surface)
            .border_b_1()
            .border_color(self.palette.border)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(self.palette.text_primary)
                            .child(SharedString::from(format!(
                                "Recent Captures ({})",
                                self.entries.len()
                            ))),
                    )
                    .when_some(self.toast.clone(), |d, msg| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(self.palette.accent)
                                .child(SharedString::from(msg)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        btn("hist-refresh".into(), "Refresh".into(), false).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.reload_entries(window);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        btn("hist-open-dir".into(), "Open Folder".into(), false).on_click(
                            cx.listener(|this, _, _, _| {
                                let dir = config::history_dir();
                                let _ = fs::create_dir_all(&dir);
                                let _ = Command::new("explorer.exe").arg(&dir).spawn();
                                this.toast = None;
                            }),
                        ),
                    )
                    .child(
                        btn("hist-clear".into(), "Clear All".into(), true).on_click(cx.listener(
                            |this, _, window, cx| {
                                let dir = config::history_dir();
                                for p in sorted_png_paths(&dir) {
                                    let _ = fs::remove_file(p);
                                }
                                this.reload_entries(window);
                                this.toast = Some("Cleared capture history".into());
                                cx.notify();
                            },
                        )),
                    ),
            );

        let body = if self.entries.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(self.palette.text_muted)
                .child("No captures recorded yet. Take a screenshot and it will appear here.")
                .into_any_element()
        } else {
            div()
                .id("history-grid-scroll")
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_y_scroll()
                .p_4()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap_3()
                        .children(self.entries.iter().enumerate().map(|(idx, entry)| {
                            let path_copy = entry.path.clone();
                            let path_pin = entry.path.clone();
                            let path_studio = entry.path.clone();
                            let path_reveal = entry.path.clone();
                            let path_del = entry.path.clone();
                            let cfg_pin = self.config.clone();
                            let cfg_studio = self.config.clone();

                            div()
                                .w(px(262.0))
                                .p_2p5()
                                .rounded(px(10.0))
                                .bg(self.palette.surface_elevated)
                                .border_1()
                                .border_color(self.palette.border)
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(136.0))
                                        .rounded(px(6.0))
                                        .overflow_hidden()
                                        .bg(self.palette.surface)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            img(entry.thumb.clone())
                                                .w_full()
                                                .h_full()
                                                .object_fit(ObjectFit::Contain),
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
                                        .child(SharedString::from(entry.dims.clone()))
                                        .child(SharedString::from(
                                            entry.label.chars().take(18).collect::<String>(),
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap_1()
                                        .child(
                                            btn(
                                                SharedString::from(format!("hcopy-{idx}")),
                                                "Copy".into(),
                                                false,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, _, cx| {
                                                    match image::open(&path_copy)
                                                        .map(|d| d.to_rgba8())
                                                    {
                                                        Ok(rgba) => {
                                                            if copy_image_to_clipboard(&rgba)
                                                                .is_ok()
                                                            {
                                                                this.toast =
                                                                    Some("Copied to clipboard".into());
                                                            }
                                                        }
                                                        Err(err) => {
                                                            this.toast =
                                                                Some(format!("Load failed: {err}"));
                                                        }
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                        )
                                        .child(
                                            btn(
                                                SharedString::from(format!("hpin-{idx}")),
                                                "Pin".into(),
                                                false,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, _, cx| {
                                                    if let Ok(rgba) =
                                                        image::open(&path_pin).map(|d| d.to_rgba8())
                                                    {
                                                        let cfg = cfg_pin.clone();
                                                        App::defer(cx, move |cx| {
                                                            let _ = PinWindow::open(
                                                                rgba, None, cfg, cx,
                                                            );
                                                        });
                                                        this.toast = Some("Pinned".into());
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                        )
                                        .child(
                                            btn(
                                                SharedString::from(format!("hstudio-{idx}")),
                                                "Edit".into(),
                                                false,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    if let Ok(rgba) = image::open(&path_studio)
                                                        .map(|d| d.to_rgba8())
                                                    {
                                                        let cfg = cfg_studio.clone();
                                                        this.close_self(window);
                                                        App::defer(cx, move |cx| {
                                                            let _ = StudioWindow::open(
                                                                rgba,
                                                                StudioTool::Select,
                                                                cfg,
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                },
                                            )),
                                        )
                                        .child(
                                            btn(
                                                SharedString::from(format!("hrev-{idx}")),
                                                "File".into(),
                                                false,
                                            )
                                            .on_click(cx.listener(
                                                move |_, _, _, _| {
                                                    let arg =
                                                        format!("/select,{}", path_reveal.display());
                                                    let _ =
                                                        Command::new("explorer.exe").arg(arg).spawn();
                                                },
                                            )),
                                        )
                                        .child(
                                            btn(
                                                SharedString::from(format!("hdel-{idx}")),
                                                "✕".into(),
                                                true,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    let _ = fs::remove_file(&path_del);
                                                    this.reload_entries(window);
                                                    cx.notify();
                                                },
                                            )),
                                        ),
                                )
                        })),
                )
                .into_any_element()
        };

        div()
            .id("lumen-history-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::Arrow)
            .bg(self.palette.surface)
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn history_save_list_and_prune_respects_limit() {
        let dir = env_temp_test_dir("hist_prune");
        let _ = fs::remove_dir_all(&dir);

        let img = RgbaImage::from_pixel(32, 24, Rgba([80, 140, 220, 255]));
        for _ in 0..5 {
            record_capture_to_dir(&img, &dir, 3).expect("record");
        }

        let files = sorted_png_paths(&dir);
        assert_eq!(files.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    fn env_temp_test_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lumen_test_{tag}_{}", std::process::id()))
    }
}
