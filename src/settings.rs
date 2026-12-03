use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, FocusHandle, KeyDownEvent,
    Point, Render, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::audio::{self, AudioDeviceInfo};
use crate::config::{self, Config, StackCorner};
use crate::system;
use crate::theme::{ThemeId, ThemePalette};
use crate::win_hooks::CaptureCommand;
use crate::win_window;

static ACTIVE_SETTINGS: OnceLock<Mutex<Vec<AnyWindowHandle>>> = OnceLock::new();

fn active_settings() -> &'static Mutex<Vec<AnyWindowHandle>> {
    ACTIVE_SETTINGS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Manages the native GPUI Preferences / Settings window.
pub struct SettingsWindow;

impl SettingsWindow {
    /// Opens the Lumen Preferences window bound to `%APPDATA%\lumen\config.toml`.
    pub fn open(config: Config, tx: Sender<CaptureCommand>, cx: &mut App) -> Result<()> {
        Self::close_all(cx);

        let (work, _) = win_window::primary_work_area();
        let w = 640.0f32.min((work.width - 40).max(520) as f32);
        let h = 660.0f32.min((work.height - 40).max(440) as f32);
        let x = work.x as f32 + (work.width as f32 - w) * 0.5;
        let y = work.y as f32 + (work.height as f32 - h) * 0.5;

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(x), px(y)),
                size: size(px(w), px(h)),
            })),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(SharedString::from("Lumen Settings")),
                appears_transparent: false,
                ..Default::default()
            }),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(520.0), px(440.0))),
            ..Default::default()
        };

        let handle = cx.open_window(opts, move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    win_window::install_settingchange_guard(HWND(win32.hwnd.get() as *mut _));
                }
            }
            let view = cx.new(|cx| SettingsView::new(config, tx, cx));
            let fh = view.read(cx).focus_handle.clone();
            window.focus(&fh);
            view
        })?;

        active_settings()
            .lock()
            .expect("settings lock")
            .push(handle.into());
        Ok(())
    }

    /// Closes all open Settings windows cleanly.
    pub fn close_all(cx: &mut App) {
        let handles = std::mem::take(&mut *active_settings().lock().expect("settings lock"));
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

fn user_subdir(folder: &str) -> PathBuf {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(folder)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    Fullscreen,
    Ocr,
    RecordMp4,
    RecordGif,
    Scroll,
}

struct SettingsView {
    config: Config,
    palette: ThemePalette,
    tx: Sender<CaptureCommand>,
    focus_handle: FocusHandle,
    capturing_hotkey: Option<HotkeySlot>,
    output_devices: Vec<AudioDeviceInfo>,
    input_devices: Vec<AudioDeviceInfo>,
    toast: Option<String>,
}

impl SettingsView {
    fn new(config: Config, tx: Sender<CaptureCommand>, cx: &mut Context<Self>) -> Self {
        let palette = config.theme.palette();
        Self {
            config,
            palette,
            tx,
            focus_handle: cx.focus_handle(),
            capturing_hotkey: None,
            output_devices: audio::list_audio_devices(true),
            input_devices: audio::list_audio_devices(false),
            toast: None,
        }
    }

    fn hotkey_value(&self, slot: HotkeySlot) -> &str {
        match slot {
            HotkeySlot::Fullscreen => &self.config.hotkey_fullscreen,
            HotkeySlot::Ocr => &self.config.hotkey_ocr,
            HotkeySlot::RecordMp4 => &self.config.hotkey_record_mp4,
            HotkeySlot::RecordGif => &self.config.hotkey_record_gif,
            HotkeySlot::Scroll => &self.config.hotkey_scroll,
        }
    }

    fn set_hotkey_value(&mut self, slot: HotkeySlot, value: String) {
        match slot {
            HotkeySlot::Fullscreen => self.config.hotkey_fullscreen = value,
            HotkeySlot::Ocr => self.config.hotkey_ocr = value,
            HotkeySlot::RecordMp4 => self.config.hotkey_record_mp4 = value,
            HotkeySlot::RecordGif => self.config.hotkey_record_gif = value,
            HotkeySlot::Scroll => self.config.hotkey_scroll = value,
        }
    }

    fn persist(&mut self, msg: &str) {
        self.palette = self.config.theme.palette();
        match self.config.save() {
            Ok(()) => {
                self.toast = Some(msg.to_owned());
                let _ = self.tx.send(CaptureCommand::ReloadConfig);
            }
            Err(err) => {
                self.toast = Some(format!("Save failed: {err}"));
            }
        }
    }

    fn close_self(&self, window: &mut Window) {
        let wid = Window::window_handle(window).window_id();
        active_settings()
            .lock()
            .expect("settings lock")
            .retain(|h| h.window_id() != wid);
        uninstall_guard(window);
        window.remove_window();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        if let Some(slot) = self.capturing_hotkey {
            if key == "escape" {
                self.capturing_hotkey = None;
                cx.notify();
                return;
            }
            if key == "backspace" || key == "delete" {
                self.set_hotkey_value(slot, String::new());
                self.capturing_hotkey = None;
                self.persist("Hotkey cleared");
                cx.notify();
                return;
            }
            let normalized = match key.to_ascii_lowercase().as_str() {
                "control" | "shift" | "alt" | "platform" | "function" => return,
                "space" => "Space".to_owned(),
                other if other.len() == 1 && other.as_bytes()[0].is_ascii_alphanumeric() => {
                    other.to_ascii_uppercase()
                }
                other if other.starts_with('f') && other[1..].parse::<u8>().is_ok() => {
                    other.to_ascii_uppercase()
                }
                _ => return,
            };
            if !mods.control && !mods.alt && !mods.shift {
                self.toast = Some("Include Ctrl, Alt, or Shift in global hotkey".to_owned());
                cx.notify();
                return;
            }
            let mut parts = Vec::new();
            if mods.control {
                parts.push("Ctrl");
            }
            if mods.alt {
                parts.push("Alt");
            }
            if mods.shift {
                parts.push("Shift");
            }
            let combo = if parts.is_empty() {
                normalized
            } else {
                format!("{}+{}", parts.join("+"), normalized)
            };
            self.set_hotkey_value(slot, combo);
            self.capturing_hotkey = None;
            self.persist("Global hotkey updated");
            cx.notify();
            return;
        }

        if key == "escape" || (mods.control && key == "w") {
            self.close_self(window);
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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

        let themes = [
            (ThemeId::CarbonDark, "Carbon Dark"),
            (ThemeId::TokyoNight, "Tokyo Night"),
            (ThemeId::CatppuccinMocha, "Catppuccin Mocha"),
            (ThemeId::NocturneViolet, "Nocturne Violet"),
        ];

        let corners = [
            (StackCorner::BottomRight, "Bottom Right"),
            (StackCorner::BottomLeft, "Bottom Left"),
            (StackCorner::TopRight, "Top Right"),
            (StackCorner::TopLeft, "Top Left"),
        ];

        let pics_lumen = config::default_save_dir();
        let desktop_dir = user_subdir("Desktop");
        let downloads_dir = user_subdir("Downloads");

        div()
            .id("lumen-settings-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::Arrow)
            .bg(self.palette.surface)
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pb_2()
                    .border_b_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .text_base()
                            .text_color(self.palette.text_primary)
                            .child("Lumen Preferences"),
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
            // Theme picker
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Theme Palette"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1p5()
                            .children(themes.into_iter().map(|(id, label)| {
                                chip(
                                    SharedString::from(format!("set-theme-{label}")),
                                    SharedString::from(label),
                                    self.config.theme == id,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.theme = id;
                                    this.persist("Theme updated");
                                    cx.notify();
                                }))
                            })),
                    ),
            )
            // Capture behavior toggles
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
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
                                    .child("Replace Print Screen Key (fallback: Alt+Shift+S)"),
                            )
                            .child(
                                chip(
                                    "set-prtsc".into(),
                                    if self.config.replace_print_screen {
                                        "On"
                                    } else {
                                        "Off"
                                    }
                                    .into(),
                                    self.config.replace_print_screen,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.config.replace_print_screen =
                                        !this.config.replace_print_screen;
                                    this.persist("Print Screen shortcut updated");
                                    cx.notify();
                                })),
                            ),
                    )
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
                                    .child("Auto-Copy to Clipboard When Saving"),
                            )
                            .child(
                                chip(
                                    "set-autocopy".into(),
                                    if self.config.auto_copy { "On" } else { "Off" }.into(),
                                    self.config.auto_copy,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.config.auto_copy = !this.config.auto_copy;
                                    this.persist("Auto-copy preference saved");
                                    cx.notify();
                                })),
                            ),
                    )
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
                                    .child("Instant Copy on Mouse Release"),
                            )
                            .child(
                                chip(
                                    "set-instant-copy".into(),
                                    if self.config.instant_copy_on_release {
                                        "On"
                                    } else {
                                        "Off"
                                    }
                                    .into(),
                                    self.config.instant_copy_on_release,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.config.instant_copy_on_release =
                                        !this.config.instant_copy_on_release;
                                    this.persist("Instant copy preference saved");
                                    cx.notify();
                                })),
                            ),
                    )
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
                                    .child(if system::is_packaged_msix() {
                                        "Start with Windows (Managed by Windows Store)"
                                    } else {
                                        "Start with Windows"
                                    }),
                            )
                            .child(
                                chip(
                                    "set-startup".into(),
                                    if system::is_packaged_msix() {
                                        "Store".into()
                                    } else if self.config.start_with_windows {
                                        "On".into()
                                    } else {
                                        "Off".into()
                                    },
                                    self.config.start_with_windows && !system::is_packaged_msix(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if system::is_packaged_msix() {
                                        return;
                                    }
                                    let next = !this.config.start_with_windows;
                                    if let Err(err) = system::set_startup_enabled(next) {
                                        this.toast = Some(format!("Startup toggle failed: {err}"));
                                    } else {
                                        this.config.start_with_windows = next;
                                        this.persist("Startup preference saved");
                                    }
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            // Custom Global Hotkeys
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Custom Global Hotkeys (Click to set, Backspace to clear)"),
                    )
                    .children(
                        [
                            (HotkeySlot::Fullscreen, "Full Screen", "hk-fullscreen"),
                            (HotkeySlot::Ocr, "Pull Text (OCR)", "hk-ocr"),
                            (HotkeySlot::RecordMp4, "Record MP4", "hk-mp4"),
                            (HotkeySlot::RecordGif, "Record GIF", "hk-gif"),
                            (HotkeySlot::Scroll, "Scrolling Capture", "hk-scroll"),
                        ]
                        .into_iter()
                        .map(|(slot, label, id)| {
                            let is_cap = self.capturing_hotkey == Some(slot);
                            let val = self.hotkey_value(slot);
                            let btn_label = if is_cap {
                                "Press keys...".to_owned()
                            } else if val.is_empty() {
                                "Not Set".to_owned()
                            } else {
                                val.to_owned()
                            };
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(self.palette.text_primary)
                                        .child(label),
                                )
                                .child(
                                    chip(id.into(), SharedString::from(btn_label), is_cap).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.capturing_hotkey = if this.capturing_hotkey == Some(slot) {
                                                None
                                            } else {
                                                Some(slot)
                                            };
                                            cx.notify();
                                        }),
                                    ),
                                )
                        }),
                    ),
            )
            // Corner Stack placement & timeout
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Corner Stack Position"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1p5()
                            .children(corners.into_iter().map(|(corner, label)| {
                                chip(
                                    SharedString::from(format!("set-corner-{label}")),
                                    SharedString::from(label),
                                    self.config.stack_corner == corner,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.stack_corner = corner;
                                    this.persist("Stack corner updated");
                                    cx.notify();
                                }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .pt_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .child(SharedString::from(format!(
                                        "Stack Auto-Dismiss: {}s",
                                        self.config.stack_timeout_secs
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .child(chip("set-tout-dec".into(), "- 1s".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.config.stack_timeout_secs =
                                                (this.config.stack_timeout_secs.saturating_sub(1))
                                                    .max(2);
                                            this.persist("Stack timeout updated");
                                            cx.notify();
                                        }),
                                    ))
                                    .child(chip("set-tout-inc".into(), "+ 1s".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.config.stack_timeout_secs =
                                                (this.config.stack_timeout_secs + 1).min(30);
                                            this.persist("Stack timeout updated");
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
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
                                    .child(SharedString::from(format!(
                                        "History Retention Limit: {} captures",
                                        self.config.history_limit
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .child(chip("set-hist-dec".into(), "- 10".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.config.history_limit =
                                                (this.config.history_limit.saturating_sub(10))
                                                    .max(10);
                                            this.persist("History limit updated");
                                            cx.notify();
                                        }),
                                    ))
                                    .child(chip("set-hist-inc".into(), "+ 10".into(), false).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.config.history_limit =
                                                (this.config.history_limit + 10).min(100);
                                            this.persist("History limit updated");
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    ),
            )
            // Save Folder presets
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Default Save Folder"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_primary)
                            .child(SharedString::from(self.config.save_dir.display().to_string())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_1p5()
                            .child(
                                chip(
                                    "set-dir-lumen".into(),
                                    "Pictures\\Lumen".into(),
                                    self.config.save_dir == pics_lumen,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.save_dir = config::default_save_dir();
                                    this.persist("Save folder updated");
                                    cx.notify();
                                })),
                            )
                            .child(
                                chip(
                                    "set-dir-desktop".into(),
                                    "Desktop".into(),
                                    self.config.save_dir == desktop_dir,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.save_dir = user_subdir("Desktop");
                                    this.persist("Save folder updated");
                                    cx.notify();
                                })),
                            )
                            .child(
                                chip(
                                    "set-dir-dl".into(),
                                    "Downloads".into(),
                                    self.config.save_dir == downloads_dir,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.config.save_dir = user_subdir("Downloads");
                                    this.persist("Save folder updated");
                                    cx.notify();
                                })),
                            )
                            .child(
                                chip("set-dir-open".into(), "Open Folder".into(), false).on_click(
                                    cx.listener(|this, _, _, _| {
                                        let _ = fs::create_dir_all(&this.config.save_dir);
                                        let _ = Command::new("explorer.exe")
                                            .arg(&this.config.save_dir)
                                            .spawn();
                                    }),
                                ),
                            ),
                    ),
            )
            // Screen Recording & GIF preferences
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(self.palette.surface_elevated)
                    .border_1()
                    .border_color(self.palette.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .child("Screen Recording & GIF"),
                    )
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
                                    .child("MP4 Frame Rate"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .children([30u32, 60u32].into_iter().map(|fps| {
                                        chip(
                                            SharedString::from(format!("set-mp4-fps-{fps}")),
                                            SharedString::from(format!("{fps} FPS")),
                                            self.config.mp4_fps == fps,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.config.mp4_fps = fps;
                                            this.persist("MP4 frame rate updated");
                                            cx.notify();
                                        }))
                                    })),
                            ),
                    )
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
                                    .child("Animated GIF Frame Rate"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .children([10u32, 15u32, 24u32].into_iter().map(|fps| {
                                        chip(
                                            SharedString::from(format!("set-gif-fps-{fps}")),
                                            SharedString::from(format!("{fps} FPS")),
                                            self.config.gif_fps == fps,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.config.gif_fps = fps;
                                            this.persist("GIF frame rate updated");
                                            cx.notify();
                                        }))
                                    })),
                            ),
                    )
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
                                    .child("GIF Max Width"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .children(
                                        [(0u32, "Original"), (960u32, "960px"), (720u32, "720px")]
                                            .into_iter()
                                            .map(|(max_w, label)| {
                                                chip(
                                                    SharedString::from(format!("set-gif-w-{max_w}")),
                                                    SharedString::from(label),
                                                    self.config.gif_max_width == max_w,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.gif_max_width = max_w;
                                                    this.persist("GIF max width updated");
                                                    cx.notify();
                                                }))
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
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_primary)
                                    .child("MP4 Audio Capture Defaults"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .child(
                                        chip(
                                            "set-rec-sys".into(),
                                            if self.config.record_system_audio {
                                                "System: On"
                                            } else {
                                                "System: Off"
                                            }
                                            .into(),
                                            self.config.record_system_audio,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.record_system_audio =
                                                !this.config.record_system_audio;
                                            this.persist("System audio default updated");
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        chip(
                                            "set-rec-ripples".into(),
                                            if self.config.record_click_ripples {
                                                "Click Ripples: On"
                                            } else {
                                                "Click Ripples: Off"
                                            }
                                            .into(),
                                            self.config.record_click_ripples,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.record_click_ripples =
                                                !this.config.record_click_ripples;
                                            this.persist("Click ripples preference saved");
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        chip(
                                            "set-gif-trim".into(),
                                            if self.config.gif_trim_after_record {
                                                "GIF Trim: On"
                                            } else {
                                                "GIF Trim: Off"
                                            }
                                            .into(),
                                            self.config.gif_trim_after_record,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.gif_trim_after_record =
                                                !this.config.gif_trim_after_record;
                                            this.persist("GIF trim preference saved");
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        chip(
                                            "set-rec-mic".into(),
                                            if self.config.record_microphone {
                                                "Mic: On"
                                            } else {
                                                "Mic: Off"
                                            }
                                            .into(),
                                            self.config.record_microphone,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.record_microphone =
                                                !this.config.record_microphone;
                                            this.persist("Microphone default updated");
                                            cx.notify();
                                        })),
                                    ),
                            ),
                    )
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
                                    .child("System Audio Device"),
                            )
                            .child({
                                let cur_name = self
                                    .config
                                    .audio_output_device
                                    .as_deref()
                                    .and_then(|id| {
                                        self.output_devices.iter().find(|d| d.id == id).map(|d| d.name.clone())
                                    })
                                    .unwrap_or_else(|| "System Default".to_owned());
                                let label: String = cur_name.chars().take(28).collect();
                                chip("set-audio-out-dev".into(), SharedString::from(label), self.config.audio_output_device.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.output_devices.is_empty() {
                                            this.config.audio_output_device = None;
                                        } else {
                                            let next = match this.config.audio_output_device.as_deref() {
                                                None => Some(this.output_devices[0].id.clone()),
                                                Some(cur) => {
                                                    let pos = this.output_devices.iter().position(|d| d.id == cur);
                                                    pos.and_then(|i| this.output_devices.get(i + 1).map(|d| d.id.clone()))
                                                }
                                            };
                                            this.config.audio_output_device = next;
                                        }
                                        this.persist("System audio device updated");
                                        cx.notify();
                                    }))
                            }),
                    )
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
                                    .child("Microphone Device"),
                            )
                            .child({
                                let cur_name = self
                                    .config
                                    .audio_input_device
                                    .as_deref()
                                    .and_then(|id| {
                                        self.input_devices.iter().find(|d| d.id == id).map(|d| d.name.clone())
                                    })
                                    .unwrap_or_else(|| "System Default".to_owned());
                                let label: String = cur_name.chars().take(28).collect();
                                chip("set-audio-in-dev".into(), SharedString::from(label), self.config.audio_input_device.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.input_devices.is_empty() {
                                            this.config.audio_input_device = None;
                                        } else {
                                            let next = match this.config.audio_input_device.as_deref() {
                                                None => Some(this.input_devices[0].id.clone()),
                                                Some(cur) => {
                                                    let pos = this.input_devices.iter().position(|d| d.id == cur);
                                                    pos.and_then(|i| this.input_devices.get(i + 1).map(|d| d.id.clone()))
                                                }
                                            };
                                            this.config.audio_input_device = next;
                                        }
                                        this.persist("Microphone device updated");
                                        cx.notify();
                                    }))
                            }),
                    )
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
                                    .child("Recording Countdown"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .children(
                                        [(0u64, "Off"), (3u64, "3s"), (5u64, "5s")]
                                            .into_iter()
                                            .map(|(secs, label)| {
                                                chip(
                                                    SharedString::from(format!(
                                                        "set-rec-cd-{secs}"
                                                    )),
                                                    SharedString::from(label),
                                                    self.config.record_countdown_secs == secs,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.record_countdown_secs = secs;
                                                    this.persist("Recording countdown updated");
                                                    cx.notify();
                                                }))
                                            }),
                                    ),
                            ),
                    ),
            )
    }
}
