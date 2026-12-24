use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, FocusHandle,
    KeyDownEvent, Point, Render, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::audio::{self, AudioDeviceInfo};
use crate::capture;
use crate::config::{self, AutoSaveFormat, Config, StackCorner};
use crate::history;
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
        let w = 840.0f32.min((work.width - 40).max(680) as f32);
        let h = 620.0f32.min((work.height - 40).max(480) as f32);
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
            window_min_size: Some(size(px(680.0), px(480.0))),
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

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    General,
    Capture,
    Automation,
    Hotkeys,
    Recording,
    Storage,
    About,
}

impl SettingsPage {
    const ALL: [SettingsPage; 7] = [
        SettingsPage::General,
        SettingsPage::Capture,
        SettingsPage::Automation,
        SettingsPage::Hotkeys,
        SettingsPage::Recording,
        SettingsPage::Storage,
        SettingsPage::About,
    ];

    fn id(self) -> &'static str {
        match self {
            SettingsPage::General => "general",
            SettingsPage::Capture => "capture",
            SettingsPage::Automation => "automation",
            SettingsPage::Hotkeys => "hotkeys",
            SettingsPage::Recording => "recording",
            SettingsPage::Storage => "storage",
            SettingsPage::About => "about",
        }
    }

    fn label(self) -> &'static str {
        match self {
            SettingsPage::General => "General",
            SettingsPage::Capture => "Capture & Stack",
            SettingsPage::Automation => "Automation",
            SettingsPage::Hotkeys => "Hotkeys",
            SettingsPage::Recording => "Recording",
            SettingsPage::Storage => "Storage & History",
            SettingsPage::About => "About",
        }
    }

    fn title(self) -> &'static str {
        match self {
            SettingsPage::General => "General",
            SettingsPage::Capture => "Capture & Corner Stack",
            SettingsPage::Automation => "Automate Tasks (After Capture)",
            SettingsPage::Hotkeys => "Global Hotkeys & Shortcuts",
            SettingsPage::Recording => "Screen Recording & Audio",
            SettingsPage::Storage => "Storage & Capture History",
            SettingsPage::About => "About Lumen",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            SettingsPage::General => "Appearance, startup behavior, and configuration access.",
            SettingsPage::Capture => "Clipboard behavior and floating thumbnail stack preferences.",
            SettingsPage::Automation => {
                "Choose what runs automatically whenever a screenshot is taken."
            }
            SettingsPage::Hotkeys => "Click a shortcut to rebind it, Backspace to clear, Esc to cancel.",
            SettingsPage::Recording => "Frame rates, GIF sizing, recording cues, and audio devices.",
            SettingsPage::Storage => "Default save location, history retention, and disk cleanup.",
            SettingsPage::About => "Version details, saved presets, paths, and maintenance.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HotkeySlot {
    Fallback,
    Fullscreen,
    Ocr,
    RecordMp4,
    RecordGif,
    Scroll,
}

impl HotkeySlot {
    const ALL: [(HotkeySlot, &'static str, &'static str, &'static str); 6] = [
        (
            HotkeySlot::Fallback,
            "Region Capture (Fallback)",
            "Backup shortcut when Print Screen replacement is off or blocked.",
            "hk-fallback",
        ),
        (
            HotkeySlot::Fullscreen,
            "Full Screen Capture",
            "Captures the monitor under the cursor immediately.",
            "hk-fullscreen",
        ),
        (
            HotkeySlot::Ocr,
            "Pull Text (OCR)",
            "Starts region capture directly in offline OCR mode.",
            "hk-ocr",
        ),
        (
            HotkeySlot::RecordMp4,
            "Record MP4 Video",
            "Opens recording selection for H.264 MP4 capture.",
            "hk-mp4",
        ),
        (
            HotkeySlot::RecordGif,
            "Record Animated GIF",
            "Opens recording selection for GIF capture.",
            "hk-gif",
        ),
        (
            HotkeySlot::Scroll,
            "Scrolling Capture",
            "Captures and stitches a tall scrolling region.",
            "hk-scroll",
        ),
    ];
}

struct SettingsView {
    config: Config,
    palette: ThemePalette,
    tx: Sender<CaptureCommand>,
    focus_handle: FocusHandle,
    active_page: SettingsPage,
    capturing_hotkey: Option<HotkeySlot>,
    output_devices: Vec<AudioDeviceInfo>,
    input_devices: Vec<AudioDeviceInfo>,
    history_count: usize,
    history_bytes: u64,
    confirm_clear_history: bool,
    confirm_reset_defaults: bool,
    toast: Option<(String, bool)>,
}

impl SettingsView {
    fn new(config: Config, tx: Sender<CaptureCommand>, cx: &mut Context<Self>) -> Self {
        let palette = config.theme.palette();
        let (history_count, history_bytes) = history::history_stats(&config::history_dir());
        Self {
            config,
            palette,
            tx,
            focus_handle: cx.focus_handle(),
            active_page: SettingsPage::General,
            capturing_hotkey: None,
            output_devices: audio::list_audio_devices(true),
            input_devices: audio::list_audio_devices(false),
            history_count,
            history_bytes,
            confirm_clear_history: false,
            confirm_reset_defaults: false,
            toast: None,
        }
    }

    fn refresh_history_stats(&mut self) {
        let (count, bytes) = history::history_stats(&config::history_dir());
        self.history_count = count;
        self.history_bytes = bytes;
    }

    fn hotkey_value(&self, slot: HotkeySlot) -> &str {
        match slot {
            HotkeySlot::Fallback => &self.config.fallback_hotkey,
            HotkeySlot::Fullscreen => &self.config.hotkey_fullscreen,
            HotkeySlot::Ocr => &self.config.hotkey_ocr,
            HotkeySlot::RecordMp4 => &self.config.hotkey_record_mp4,
            HotkeySlot::RecordGif => &self.config.hotkey_record_gif,
            HotkeySlot::Scroll => &self.config.hotkey_scroll,
        }
    }

    fn set_hotkey_value(&mut self, slot: HotkeySlot, value: String) {
        match slot {
            HotkeySlot::Fallback => self.config.fallback_hotkey = value,
            HotkeySlot::Fullscreen => self.config.hotkey_fullscreen = value,
            HotkeySlot::Ocr => self.config.hotkey_ocr = value,
            HotkeySlot::RecordMp4 => self.config.hotkey_record_mp4 = value,
            HotkeySlot::RecordGif => self.config.hotkey_record_gif = value,
            HotkeySlot::Scroll => self.config.hotkey_scroll = value,
        }
    }

    fn conflicting_hotkeys(&self) -> Vec<HotkeySlot> {
        let mut seen: HashMap<String, Vec<HotkeySlot>> = HashMap::new();
        for (slot, _, _, _) in HotkeySlot::ALL {
            let val = self.hotkey_value(slot).trim().to_ascii_lowercase();
            if !val.is_empty() {
                seen.entry(val).or_default().push(slot);
            }
        }
        let mut dupes = Vec::new();
        for slots in seen.into_values() {
            if slots.len() > 1 {
                dupes.extend(slots);
            }
        }
        dupes
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error));
    }

    fn persist(&mut self, msg: &str) {
        self.palette = self.config.theme.palette();
        match self.config.save() {
            Ok(()) => {
                self.set_toast(msg, false);
                let _ = self.tx.send(CaptureCommand::ReloadConfig);
            }
            Err(err) => {
                self.set_toast(format!("Save failed: {err}"), true);
            }
        }
    }

    fn switch_page(&mut self, page: SettingsPage) {
        self.active_page = page;
        self.capturing_hotkey = None;
        self.confirm_clear_history = false;
        self.confirm_reset_defaults = false;
        if page == SettingsPage::Storage {
            self.refresh_history_stats();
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
                self.set_toast("Include Ctrl, Alt, or Shift in global hotkey", true);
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
            let combo = format!("{}+{normalized}", parts.join("+"));
            self.set_hotkey_value(slot, combo);
            self.capturing_hotkey = None;
            self.persist("Global hotkey updated");
            cx.notify();
            return;
        }

        if mods.control {
            let idx = match key {
                "1" => Some(0),
                "2" => Some(1),
                "3" => Some(2),
                "4" => Some(3),
                "5" => Some(4),
                "6" => Some(5),
                "7" => Some(6),
                _ => None,
            };
            if let Some(i) = idx {
                self.switch_page(SettingsPage::ALL[i]);
                cx.notify();
                return;
            }
        }

        if key == "escape" || (mods.control && key == "w") {
            self.close_self(window);
        }
    }

    fn chip(&self, id: SharedString, label: SharedString, active: bool) -> gpui::Stateful<gpui::Div> {
        let p = self.palette;
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded(px(6.0))
            .bg(if active { p.accent } else { p.surface })
            .border_1()
            .border_color(if active { p.accent } else { p.border })
            .text_xs()
            .text_color(if active { gpui::black() } else { p.text_primary })
            .cursor_pointer()
            .child(label)
    }

    fn danger_chip(&self, id: SharedString, label: SharedString, armed: bool) -> gpui::Stateful<gpui::Div> {
        let p = self.palette;
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded(px(6.0))
            .bg(if armed { p.danger } else { p.surface })
            .border_1()
            .border_color(p.danger)
            .text_xs()
            .text_color(if armed { gpui::black() } else { p.danger })
            .cursor_pointer()
            .child(label)
    }

    fn toggle_switch(&self, id: SharedString, on: bool) -> gpui::Stateful<gpui::Div> {
        let p = self.palette;
        div()
            .id(id)
            .w(px(36.0))
            .h(px(20.0))
            .rounded(px(10.0))
            .bg(if on { p.accent } else { p.surface })
            .border_1()
            .border_color(if on { p.accent } else { p.border })
            .flex()
            .flex_row()
            .items_center()
            .px(px(2.0))
            .justify_end()
            .when(!on, |d| d.justify_start())
            .cursor_pointer()
            .child(
                div()
                    .w(px(14.0))
                    .h(px(14.0))
                    .rounded(px(7.0))
                    .bg(if on { gpui::black() } else { p.text_muted }),
            )
    }

    fn section_card(&self, title: &str, children: Vec<AnyElement>) -> gpui::Div {
        let p = self.palette;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(px(10.0))
            .bg(p.surface_elevated)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(SharedString::from(title.to_uppercase())),
            )
            .children(children)
    }

    fn setting_row(&self, title: &str, desc: &str, control: AnyElement) -> gpui::Div {
        let p = self.palette;
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_primary)
                            .child(SharedString::from(title.to_owned())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(SharedString::from(desc.to_owned())),
                    ),
            )
            .child(control)
    }

    fn divider(&self) -> gpui::Div {
        div().h(px(1.0)).w_full().bg(self.palette.border)
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = self.palette;
        div()
            .w(px(208.0))
            .h_full()
            .flex_shrink_0()
            .bg(p.surface_elevated)
            .border_r_1()
            .border_color(p.border)
            .p_3()
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .px_2()
                            .pt_1()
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
                                            .w(px(10.0))
                                            .h(px(10.0))
                                            .rounded(px(5.0))
                                            .bg(p.accent),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(p.text_primary)
                                            .child("Lumen"),
                                    ),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.surface)
                                    .border_1()
                                    .border_color(p.border)
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(SharedString::from(format!(
                                        "v{}",
                                        env!("CARGO_PKG_VERSION")
                                    ))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(SettingsPage::ALL.into_iter().enumerate().map(
                                |(idx, page)| {
                                    let active = self.active_page == page;
                                    div()
                                        .id(SharedString::from(format!("nav-{}", page.id())))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .px_2()
                                        .py_2()
                                        .rounded(px(7.0))
                                        .bg(if active {
                                            p.surface
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .border_1()
                                        .border_color(if active {
                                            p.border
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.switch_page(page);
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .w(px(3.0))
                                                .h(px(14.0))
                                                .rounded(px(2.0))
                                                .bg(if active {
                                                    p.accent
                                                } else {
                                                    gpui::transparent_black()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_xs()
                                                .text_color(if active {
                                                    p.text_primary
                                                } else {
                                                    p.text_muted
                                                })
                                                .child(page.label()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .child(SharedString::from(format!(
                                                    "{}",
                                                    idx + 1
                                                ))),
                                        )
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("sidebar-open-config")
                            .px_2()
                            .py_1p5()
                            .rounded(px(6.0))
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .text_xs()
                            .text_color(p.text_primary)
                            .cursor_pointer()
                            .child("Open config.toml")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let path = config::config_path();
                                if !path.exists() {
                                    let _ = this.config.save();
                                }
                                let _ = Command::new("notepad.exe").arg(&path).spawn();
                                this.set_toast("Opened config.toml", false);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Ctrl+1..7 to switch tabs"),
                    ),
            )
    }

    fn render_general(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;
        let themes = [
            (ThemeId::CarbonDark, "Carbon Dark"),
            (ThemeId::TokyoNight, "Tokyo Night"),
            (ThemeId::CatppuccinMocha, "Catppuccin Mocha"),
            (ThemeId::NocturneViolet, "Nocturne Violet"),
        ];

        let theme_grid = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .children(themes.into_iter().map(|(id, label)| {
                let tp = id.palette();
                let active = self.config.theme == id;
                div()
                    .id(SharedString::from(format!("set-theme-{label}")))
                    .w(px(268.0))
                    .p_2p5()
                    .rounded(px(8.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(if active { p.accent } else { p.border })
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.theme = id;
                        this.persist("Theme updated");
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .w(px(12.0))
                                            .h(px(12.0))
                                            .rounded(px(3.0))
                                            .bg(tp.surface)
                                            .border_1()
                                            .border_color(tp.border),
                                    )
                                    .child(
                                        div()
                                            .w(px(12.0))
                                            .h(px(12.0))
                                            .rounded(px(3.0))
                                            .bg(tp.accent),
                                    )
                                    .child(
                                        div()
                                            .w(px(12.0))
                                            .h(px(12.0))
                                            .rounded(px(3.0))
                                            .bg(tp.danger),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_primary)
                                    .child(SharedString::from(label)),
                            ),
                    )
                    .when(active, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(p.accent)
                                .child("Active"),
                        )
                    })
            }))
            .into_any_element();

        let msix = system::is_packaged_msix();
        let startup_control = if msix {
            self.chip("set-startup".into(), "Store Managed".into(), false)
                .into_any_element()
        } else {
            self.toggle_switch("set-startup".into(), self.config.start_with_windows)
                .on_click(cx.listener(|this, _, _, cx| {
                    let next = !this.config.start_with_windows;
                    if let Err(err) = system::set_startup_enabled(next) {
                        this.set_toast(format!("Startup toggle failed: {err}"), true);
                    } else {
                        this.config.start_with_windows = next;
                        this.persist("Startup preference saved");
                    }
                    cx.notify();
                }))
                .into_any_element()
        };

        let prtsc_control = self
            .toggle_switch("set-prtsc".into(), self.config.replace_print_screen)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.replace_print_screen = !this.config.replace_print_screen;
                this.persist("Print Screen shortcut updated");
                cx.notify();
            }))
            .into_any_element();

        let fallback_hint = if self.config.fallback_hotkey.is_empty() {
            "Not set".to_owned()
        } else {
            self.config.fallback_hotkey.clone()
        };

        let config_dir_btn = self
            .chip("set-open-cfg-dir".into(), "Open Config Folder".into(), false)
            .on_click(cx.listener(|this, _, _, cx| {
                let path = config::config_path();
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                    let _ = Command::new("explorer.exe").arg(parent).spawn();
                    this.set_toast("Opened config folder", false);
                    cx.notify();
                }
            }))
            .into_any_element();

        vec![
            self.section_card("Appearance", vec![theme_grid]).into_any_element(),
            self.section_card(
                "System Integration",
                vec![
                    self.setting_row(
                        "Replace Print Screen Key",
                        &format!(
                            "Intercept PrtSc to open Lumen. Fallback shortcut: {fallback_hint}."
                        ),
                        prtsc_control,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        if msix {
                            "Start with Windows (Windows Store)"
                        } else {
                            "Start with Windows"
                        },
                        if msix {
                            "Startup behavior is managed in Windows Settings > Apps > Startup."
                        } else {
                            "Launch Lumen quietly in the system tray when you sign in."
                        },
                        startup_control,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Configuration File",
                vec![self
                    .setting_row(
                        "config.toml",
                        &config::config_path().display().to_string(),
                        config_dir_btn,
                    )
                    .into_any_element()],
            )
            .into_any_element(),
        ]
    }

    fn render_capture(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;

        let auto_copy = self
            .toggle_switch("set-autocopy".into(), self.config.auto_copy)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.auto_copy = !this.config.auto_copy;
                this.persist("Auto-copy preference saved");
                cx.notify();
            }))
            .into_any_element();

        let instant_copy = self
            .toggle_switch(
                "set-instant-copy".into(),
                self.config.instant_copy_on_release,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.instant_copy_on_release = !this.config.instant_copy_on_release;
                this.persist("Instant copy preference saved");
                cx.notify();
            }))
            .into_any_element();

        let show_stack = self
            .toggle_switch(
                "set-cap-show-stack".into(),
                self.config.after_capture.show_corner_stack,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.after_capture.show_corner_stack =
                    !this.config.after_capture.show_corner_stack;
                this.persist("Corner stack preference saved");
                cx.notify();
            }))
            .into_any_element();

        let corner_cell = |corner: StackCorner, label: &'static str, id: &'static str| {
            let active = self.config.stack_corner == corner;
            div()
                .id(id)
                .flex_1()
                .h(px(40.0))
                .rounded(px(6.0))
                .bg(if active { p.accent } else { p.surface_elevated })
                .border_1()
                .border_color(if active { p.accent } else { p.border })
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(if active { gpui::black() } else { p.text_muted })
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.stack_corner = corner;
                    this.persist("Stack corner updated");
                    cx.notify();
                }))
        };

        let monitor_diagram = div()
            .w(px(260.0))
            .p_2()
            .rounded(px(8.0))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1p5()
                    .child(corner_cell(StackCorner::TopLeft, "Top Left", "set-corner-tl"))
                    .child(corner_cell(StackCorner::TopRight, "Top Right", "set-corner-tr")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1p5()
                    .child(corner_cell(StackCorner::BottomLeft, "Bottom Left", "set-corner-bl"))
                    .child(corner_cell(
                        StackCorner::BottomRight,
                        "Bottom Right",
                        "set-corner-br",
                    )),
            )
            .into_any_element();

        let timeout_label = if self.config.stack_timeout_secs == 0 {
            "Never (stays until dismissed)".to_owned()
        } else {
            format!("{} seconds (pauses on hover)", self.config.stack_timeout_secs)
        };

        let timeout_controls = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_1()
            .child(
                self.chip(
                    "set-tout-never".into(),
                    "Never".into(),
                    self.config.stack_timeout_secs == 0,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.config.stack_timeout_secs = if this.config.stack_timeout_secs == 0 {
                        6
                    } else {
                        0
                    };
                    this.persist("Stack timeout updated");
                    cx.notify();
                })),
            )
            .children([3u64, 6u64, 10u64, 15u64].into_iter().map(|s| {
                self.chip(
                    SharedString::from(format!("set-tout-{s}")),
                    SharedString::from(format!("{s}s")),
                    self.config.stack_timeout_secs == s,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.stack_timeout_secs = s;
                    this.persist("Stack timeout updated");
                    cx.notify();
                }))
            }))
            .child(
                self.chip("set-tout-dec".into(), "- 1s".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config.stack_timeout_secs = if this.config.stack_timeout_secs == 0 {
                            0
                        } else {
                            (this.config.stack_timeout_secs - 1).max(1)
                        };
                        this.persist("Stack timeout updated");
                        cx.notify();
                    })),
            )
            .child(
                self.chip("set-tout-inc".into(), "+ 1s".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config.stack_timeout_secs = if this.config.stack_timeout_secs == 0 {
                            2
                        } else {
                            (this.config.stack_timeout_secs + 1).min(60)
                        };
                        this.persist("Stack timeout updated");
                        cx.notify();
                    })),
            )
            .into_any_element();

        vec![
            self.section_card(
                "Clipboard Behavior",
                vec![
                    self.setting_row(
                        "Auto-Copy to Clipboard When Saving",
                        "Copy the screenshot image automatically alongside saving (unless OCR/QR copied text).",
                        auto_copy,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Instant Copy on Mouse Release",
                        "Skip the quick action bar when dragging a region and copy right away.",
                        instant_copy,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Corner Stack Thumbnail",
                vec![
                    self.setting_row(
                        "Show Corner Stack Thumbnail",
                        "Display a floating preview card after capture with quick actions.",
                        show_stack,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Screen Corner",
                        "Choose where new thumbnail cards appear on your primary display.",
                        monitor_diagram,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row("Auto-Dismiss Timer", &timeout_label, timeout_controls)
                        .into_any_element(),
                ],
            )
            .into_any_element(),
        ]
    }

    fn render_automation(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;
        let t = &self.config.after_capture;

        let mut steps: Vec<(&str, bool)> = Vec::new();
        if t.auto_redact_secrets {
            steps.push(("Redact Secrets", true));
        }
        if t.auto_scan_qr {
            steps.push(("Scan QR", true));
        }
        if t.auto_ocr_copy {
            steps.push(("OCR Copy", true));
        }
        if self.config.auto_copy {
            steps.push(("Copy Image", !t.auto_scan_qr && !t.auto_ocr_copy));
        }
        if t.auto_save {
            steps.push(("Auto-Save", true));
        }
        if t.auto_open_studio {
            steps.push(("Open Studio", true));
        } else if t.auto_pin {
            steps.push(("Pin", true));
        } else if t.show_corner_stack {
            steps.push(("Corner Stack", true));
        }

        let pipeline_preview = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .when(steps.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No automated steps enabled."),
                )
            })
            .children(steps.into_iter().enumerate().flat_map(|(i, (label, primary))| {
                let mut items: Vec<AnyElement> = Vec::new();
                if i > 0 {
                    items.push(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("->")
                            .into_any_element(),
                    );
                }
                items.push(
                    div()
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(p.surface)
                        .border_1()
                        .border_color(if primary { p.accent } else { p.border })
                        .text_xs()
                        .text_color(if primary { p.accent } else { p.text_muted })
                        .child(SharedString::from(label))
                        .into_any_element(),
                );
                items
            }))
            .into_any_element();

        let auto_save_ctrl = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_1p5()
            .children(
                [
                    AutoSaveFormat::Png,
                    AutoSaveFormat::Jpg,
                    AutoSaveFormat::WebP,
                ]
                .into_iter()
                .map(|fmt| {
                    self.chip(
                        SharedString::from(format!("set-autosave-fmt-{}", fmt.ext())),
                        SharedString::from(fmt.label()),
                        self.config.after_capture.auto_save_format == fmt,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.after_capture.auto_save_format = fmt;
                        this.persist("Auto-save format updated");
                        cx.notify();
                    }))
                }),
            )
            .child(
                self.toggle_switch("set-task-autosave".into(), t.auto_save)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config.after_capture.auto_save = !this.config.after_capture.auto_save;
                        this.persist("After-capture tasks updated");
                        cx.notify();
                    })),
            )
            .into_any_element();

        let auto_redact = self
            .toggle_switch("set-task-autoredact".into(), t.auto_redact_secrets)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.after_capture.auto_redact_secrets =
                    !this.config.after_capture.auto_redact_secrets;
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        let auto_ocr = self
            .toggle_switch("set-task-autoocr".into(), t.auto_ocr_copy)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.after_capture.auto_ocr_copy = !this.config.after_capture.auto_ocr_copy;
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        let auto_qr = self
            .toggle_switch("set-task-autoqr".into(), t.auto_scan_qr)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.after_capture.auto_scan_qr = !this.config.after_capture.auto_scan_qr;
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        let auto_studio = self
            .toggle_switch("set-task-autostudio".into(), t.auto_open_studio)
            .on_click(cx.listener(|this, _, _, cx| {
                let next = !this.config.after_capture.auto_open_studio;
                this.config.after_capture.auto_open_studio = next;
                if next {
                    this.config.after_capture.auto_pin = false;
                }
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        let auto_pin = self
            .toggle_switch("set-task-autopin".into(), t.auto_pin)
            .on_click(cx.listener(|this, _, _, cx| {
                let next = !this.config.after_capture.auto_pin;
                this.config.after_capture.auto_pin = next;
                if next {
                    this.config.after_capture.auto_open_studio = false;
                }
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        let show_stack = self
            .toggle_switch("set-task-stack".into(), t.show_corner_stack)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.after_capture.show_corner_stack =
                    !this.config.after_capture.show_corner_stack;
                this.persist("After-capture tasks updated");
                cx.notify();
            }))
            .into_any_element();

        vec![
            self.section_card("Execution Order", vec![pipeline_preview])
                .into_any_element(),
            self.section_card(
                "Processing & Output",
                vec![
                    self.setting_row(
                        "Auto-Redact Secrets",
                        "Run offline OCR and blur detected keys, emails, or tokens before saving or copying.",
                        auto_redact,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Auto-Scan QR Code to Clipboard",
                        "Decode any QR code in the capture and copy its text instead of the image.",
                        auto_qr,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Auto-Copy Text (OCR)",
                        "Extract text offline and copy it to the clipboard (skipped if a QR code was copied).",
                        auto_ocr,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Auto-Save to Folder",
                        &format!("Save automatically to {}.", self.config.save_dir.display()),
                        auto_save_ctrl,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Destination (After Capture)",
                vec![
                    self.setting_row(
                        "Auto-Open in Studio",
                        "Open captures directly in Studio for annotation and framing (disables Auto-Pin).",
                        auto_studio,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Auto-Pin on Screen",
                        "Float captures on top of other windows immediately (disables Auto-Open Studio).",
                        auto_pin,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Show Corner Stack Thumbnail",
                        "Show a corner preview card when neither Studio nor Pin is set to auto-open.",
                        show_stack,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        ]
    }

    fn render_hotkeys(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;
        let conflicts = self.conflicting_hotkeys();

        let mut rows: Vec<AnyElement> = Vec::new();
        for (idx, (slot, label, desc, id)) in HotkeySlot::ALL.into_iter().enumerate() {
            if idx > 0 {
                rows.push(self.divider().into_any_element());
            }
            let is_cap = self.capturing_hotkey == Some(slot);
            let is_conflict = conflicts.contains(&slot);
            let val = self.hotkey_value(slot);
            let btn_label = if is_cap {
                "Press keys...".to_owned()
            } else if val.is_empty() {
                "Not Set".to_owned()
            } else {
                val.to_owned()
            };

            let btn = if is_conflict && !is_cap {
                self.danger_chip(id.into(), SharedString::from(btn_label), false)
            } else {
                self.chip(id.into(), SharedString::from(btn_label), is_cap)
            }
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus_handle);
                this.capturing_hotkey = if this.capturing_hotkey == Some(slot) {
                    None
                } else {
                    Some(slot)
                };
                cx.notify();
            }))
            .into_any_element();

            rows.push(self.setting_row(label, desc, btn).into_any_element());
        }

        let clear_btn = self
            .chip("hk-clear-all".into(), "Clear Optional".into(), false)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.hotkey_fullscreen.clear();
                this.config.hotkey_ocr.clear();
                this.config.hotkey_record_mp4.clear();
                this.config.hotkey_record_gif.clear();
                this.config.hotkey_scroll.clear();
                this.capturing_hotkey = None;
                this.persist("Optional hotkeys cleared");
                cx.notify();
            }))
            .into_any_element();

        let ref_row = |keys: &str, desc: &str| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(SharedString::from(desc.to_owned())),
                )
                .child(
                    div()
                        .px_2()
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .text_color(p.text_primary)
                        .child(SharedString::from(keys.to_owned())),
                )
                .into_any_element()
        };

        let mut out = Vec::new();
        if !conflicts.is_empty() {
            out.push(
                div()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.danger)
                    .text_xs()
                    .text_color(p.danger)
                    .child("Duplicate hotkey detected. Two actions share the same shortcut.")
                    .into_any_element(),
            );
        }

        out.push(self.section_card("Global Hotkeys", rows).into_any_element());
        out.push(
            self.section_card(
                "Reset Optional Shortcuts",
                vec![self
                    .setting_row(
                        "Clear Optional Global Hotkeys",
                        "Removes Full Screen, OCR, MP4, GIF, and Scroll hotkeys while keeping Fallback Region.",
                        clear_btn,
                    )
                    .into_any_element()],
            )
            .into_any_element(),
        );
        out.push(
            self.section_card(
                "Overlay & Studio Reference",
                vec![
                    ref_row("Esc", "Cancel overlay or stop scrolling capture"),
                    ref_row("Space + Drag", "Pan around canvas in Studio"),
                    ref_row("Ctrl + Z / Ctrl + Y", "Undo / Redo annotation in Studio"),
                    ref_row("Ctrl + C / Ctrl + S", "Copy / Save in Studio"),
                    ref_row("Ctrl + V", "Paste image stamp in Studio"),
                    ref_row("Shift + Drag", "Constrain shapes and resize proportions"),
                ],
            )
            .into_any_element(),
        );
        out
    }

    fn render_recording(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mp4_fps = div()
            .flex()
            .flex_row()
            .gap_1()
            .children([30u32, 60u32].into_iter().map(|fps| {
                self.chip(
                    SharedString::from(format!("set-mp4-fps-{fps}")),
                    SharedString::from(format!("{fps} FPS")),
                    self.config.mp4_fps == fps,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.mp4_fps = fps;
                    this.persist("MP4 frame rate updated");
                    cx.notify();
                }))
            }))
            .into_any_element();

        let gif_fps = div()
            .flex()
            .flex_row()
            .gap_1()
            .children([10u32, 15u32, 24u32].into_iter().map(|fps| {
                self.chip(
                    SharedString::from(format!("set-gif-fps-{fps}")),
                    SharedString::from(format!("{fps} FPS")),
                    self.config.gif_fps == fps,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.gif_fps = fps;
                    this.persist("GIF frame rate updated");
                    cx.notify();
                }))
            }))
            .into_any_element();

        let gif_width = div()
            .flex()
            .flex_row()
            .gap_1()
            .children(
                [(0u32, "Original"), (960u32, "960px"), (720u32, "720px")]
                    .into_iter()
                    .map(|(max_w, label)| {
                        self.chip(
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
            )
            .into_any_element();

        let countdown = div()
            .flex()
            .flex_row()
            .gap_1()
            .children([(0u64, "Off"), (3u64, "3s"), (5u64, "5s")].into_iter().map(
                |(secs, label)| {
                    self.chip(
                        SharedString::from(format!("set-rec-cd-{secs}")),
                        SharedString::from(label),
                        self.config.record_countdown_secs == secs,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.record_countdown_secs = secs;
                        this.persist("Recording countdown updated");
                        cx.notify();
                    }))
                },
            ))
            .into_any_element();

        let click_ripples = self
            .toggle_switch("set-rec-ripples".into(), self.config.record_click_ripples)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.record_click_ripples = !this.config.record_click_ripples;
                this.persist("Click ripples preference saved");
                cx.notify();
            }))
            .into_any_element();

        let gif_trim = self
            .toggle_switch("set-gif-trim".into(), self.config.gif_trim_after_record)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.gif_trim_after_record = !this.config.gif_trim_after_record;
                this.persist("GIF trim preference saved");
                cx.notify();
            }))
            .into_any_element();

        let sys_audio_toggle = self
            .toggle_switch("set-rec-sys".into(), self.config.record_system_audio)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.record_system_audio = !this.config.record_system_audio;
                this.persist("System audio default updated");
                cx.notify();
            }))
            .into_any_element();

        let mic_toggle = self
            .toggle_switch("set-rec-mic".into(), self.config.record_microphone)
            .on_click(cx.listener(|this, _, _, cx| {
                this.config.record_microphone = !this.config.record_microphone;
                this.persist("Microphone default updated");
                cx.notify();
            }))
            .into_any_element();

        let out_name = self
            .config
            .audio_output_device
            .as_deref()
            .and_then(|id| {
                self.output_devices
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.name.clone())
            })
            .unwrap_or_else(|| "System Default".to_owned());
        let out_label: String = out_name.chars().take(30).collect();

        let out_dev_btn = self
            .chip(
                "set-audio-out-dev".into(),
                SharedString::from(out_label),
                self.config.audio_output_device.is_some(),
            )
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
            .into_any_element();

        let in_name = self
            .config
            .audio_input_device
            .as_deref()
            .and_then(|id| {
                self.input_devices
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.name.clone())
            })
            .unwrap_or_else(|| "System Default".to_owned());
        let in_label: String = in_name.chars().take(30).collect();

        let in_dev_btn = self
            .chip(
                "set-audio-in-dev".into(),
                SharedString::from(in_label),
                self.config.audio_input_device.is_some(),
            )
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
            .into_any_element();

        let refresh_btn = self
            .chip("set-audio-refresh".into(), "Refresh Devices".into(), false)
            .on_click(cx.listener(|this, _, _, cx| {
                this.output_devices = audio::list_audio_devices(true);
                this.input_devices = audio::list_audio_devices(false);
                this.set_toast(
                    format!(
                        "Found {} output, {} input devices",
                        this.output_devices.len(),
                        this.input_devices.len()
                    ),
                    false,
                );
                cx.notify();
            }))
            .into_any_element();

        vec![
            self.section_card(
                "Video & GIF",
                vec![
                    self.setting_row(
                        "MP4 Frame Rate",
                        "Higher FPS gives smoother motion with larger output files.",
                        mp4_fps,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Animated GIF Frame Rate",
                        "15 FPS balances smoothness and file size.",
                        gif_fps,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "GIF Max Width",
                        "Downscales wide captures automatically to keep GIFs compact.",
                        gif_width,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Auto-Open GIF Trimmer",
                        "Open the frame trimmer immediately after stopping a GIF recording.",
                        gif_trim,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Recording Cues",
                vec![
                    self.setting_row(
                        "Recording Countdown",
                        "Delay before capture starts so you can switch windows or focus.",
                        countdown,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Click Ripples",
                        "Highlight left clicks with subtle visual ripples during recording.",
                        click_ripples,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Audio Capture",
                vec![
                    self.setting_row(
                        "Record System Audio by Default",
                        "Include loopback desktop audio when recording MP4 video.",
                        sys_audio_toggle,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "System Audio Device",
                        "Click to cycle available playback loopback endpoints.",
                        out_dev_btn,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Record Microphone by Default",
                        "Include voice input alongside MP4 recordings.",
                        mic_toggle,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Microphone Device",
                        "Click to cycle available capture devices.",
                        in_dev_btn,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Audio Endpoints",
                        &format!(
                            "{} output, {} input detected.",
                            self.output_devices.len(),
                            self.input_devices.len()
                        ),
                        refresh_btn,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        ]
    }

    fn render_storage(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;
        let pics_lumen = config::default_save_dir();
        let desktop_dir = user_subdir("Desktop");
        let downloads_dir = user_subdir("Downloads");
        let hist_dir = config::history_dir();

        let path_box = div()
            .p_2p5()
            .rounded(px(6.0))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .text_xs()
            .text_color(p.text_primary)
            .child(SharedString::from(self.config.save_dir.display().to_string()))
            .into_any_element();

        let dir_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_1p5()
            .child(
                self.chip("set-dir-browse".into(), "Browse...".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let initial = this.config.save_dir.clone();
                        if let Some(chosen) = capture::prompt_pick_folder_sta(initial) {
                            this.config.save_dir = chosen;
                            this.persist("Save folder updated");
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.chip(
                    "set-dir-lumen".into(),
                    "Pictures\\Lumen".into(),
                    self.config.save_dir == pics_lumen,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.config.save_dir = config::default_save_dir();
                    this.persist("Save folder updated");
                    cx.notify();
                })),
            )
            .child(
                self.chip(
                    "set-dir-desktop".into(),
                    "Desktop".into(),
                    self.config.save_dir == desktop_dir,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.config.save_dir = user_subdir("Desktop");
                    this.persist("Save folder updated");
                    cx.notify();
                })),
            )
            .child(
                self.chip(
                    "set-dir-dl".into(),
                    "Downloads".into(),
                    self.config.save_dir == downloads_dir,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.config.save_dir = user_subdir("Downloads");
                    this.persist("Save folder updated");
                    cx.notify();
                })),
            )
            .child(
                self.chip("set-dir-open".into(), "Open Folder".into(), false)
                    .on_click(cx.listener(|this, _, _, _| {
                        let _ = fs::create_dir_all(&this.config.save_dir);
                        let _ = Command::new("explorer.exe")
                            .arg(&this.config.save_dir)
                            .spawn();
                    })),
            )
            .into_any_element();

        let limit_controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(
                self.chip("set-hist-dec".into(), "- 10".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config.history_limit =
                            this.config.history_limit.saturating_sub(10).max(10);
                        let _ = history::prune_history_dir(
                            &config::history_dir(),
                            this.config.history_limit,
                        );
                        this.refresh_history_stats();
                        this.persist("History limit updated");
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(p.text_primary)
                    .child(SharedString::from(format!("{}", self.config.history_limit))),
            )
            .child(
                self.chip("set-hist-inc".into(), "+ 10".into(), false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config.history_limit = (this.config.history_limit + 10).min(200);
                        this.persist("History limit updated");
                        cx.notify();
                    })),
            )
            .into_any_element();

        let hist_actions = div()
            .flex()
            .flex_row()
            .gap_1p5()
            .child(
                self.chip("set-hist-open".into(), "Open Folder".into(), false)
                    .on_click(cx.listener(|_, _, _, _| {
                        let dir = config::history_dir();
                        let _ = fs::create_dir_all(&dir);
                        let _ = Command::new("explorer.exe").arg(&dir).spawn();
                    })),
            )
            .child(
                self.danger_chip(
                    "set-hist-clear".into(),
                    if self.confirm_clear_history {
                        "Confirm Clear"
                    } else {
                        "Clear History"
                    }
                    .into(),
                    self.confirm_clear_history,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.confirm_clear_history {
                        this.confirm_clear_history = true;
                        this.set_toast("Click again to delete saved history", true);
                    } else {
                        this.confirm_clear_history = false;
                        match history::clear_history_dir(&config::history_dir()) {
                            Ok(n) => {
                                this.refresh_history_stats();
                                this.set_toast(format!("Removed {n} history capture(s)"), false);
                            }
                            Err(err) => {
                                this.set_toast(format!("Clear failed: {err}"), true);
                            }
                        }
                    }
                    cx.notify();
                })),
            )
            .into_any_element();

        vec![
            self.section_card("Default Save Folder", vec![path_box, dir_actions])
                .into_any_element(),
            self.section_card(
                "Capture History",
                vec![
                    self.setting_row(
                        "History Retention Limit",
                        "Maximum number of recent captures kept locally (10-200).",
                        limit_controls,
                    )
                    .into_any_element(),
                    self.divider().into_any_element(),
                    self.setting_row(
                        "Local History Usage",
                        &format!(
                            "{} capture(s) · {} at {}",
                            self.history_count,
                            format_bytes(self.history_bytes),
                            hist_dir.display()
                        ),
                        hist_actions,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        ]
    }

    fn render_about(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette;

        let path_row = |label: &str, path: PathBuf| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(SharedString::from(label.to_owned())),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_primary)
                        .child(SharedString::from(path.display().to_string())),
                )
                .into_any_element()
        };

        let mut preset_rows: Vec<AnyElement> = Vec::new();
        if self.config.custom_beautify_presets.is_empty() {
            preset_rows.push(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No custom Studio presets saved yet.")
                    .into_any_element(),
            );
        } else {
            for (idx, preset) in self.config.custom_beautify_presets.iter().enumerate() {
                if idx > 0 {
                    preset_rows.push(self.divider().into_any_element());
                }
                let del_btn = self
                    .danger_chip(
                        SharedString::from(format!("del-preset-{idx}")),
                        "Remove".into(),
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if idx < this.config.custom_beautify_presets.len() {
                            this.config.custom_beautify_presets.remove(idx);
                            this.persist("Removed Studio preset");
                            cx.notify();
                        }
                    }))
                    .into_any_element();
                preset_rows.push(
                    self.setting_row(
                        &preset.name,
                        &format!(
                            "Gradient: {} · Padding: {}px · Radius: {}px",
                            preset.gradient, preset.padding, preset.corner_radius
                        ),
                        del_btn,
                    )
                    .into_any_element(),
                );
            }
        }

        let reset_btn = self
            .danger_chip(
                "set-reset-defaults".into(),
                if self.confirm_reset_defaults {
                    "Confirm Reset"
                } else {
                    "Reset All Settings"
                }
                .into(),
                self.confirm_reset_defaults,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.confirm_reset_defaults {
                    this.confirm_reset_defaults = true;
                    this.set_toast("Click again to restore default settings", true);
                } else {
                    this.confirm_reset_defaults = false;
                    let presets = std::mem::take(&mut this.config.custom_beautify_presets);
                    this.config = Config::default();
                    this.config.custom_beautify_presets = presets;
                    this.persist("Restored default settings");
                }
                cx.notify();
            }))
            .into_any_element();

        vec![
            self.section_card(
                "Lumen",
                vec![
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_base()
                                        .text_color(p.text_primary)
                                        .child(SharedString::from(format!(
                                            "Lumen v{}",
                                            env!("CARGO_PKG_VERSION")
                                        ))),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child("Fast, lightweight native Windows screenshot, pin, OCR, QR, recording, and Studio utility."),
                                ),
                        )
                        .into_any_element(),
                ],
            )
            .into_any_element(),
            self.section_card(
                "Locations",
                vec![
                    path_row("Config", config::config_path()),
                    path_row("History", config::history_dir()),
                    path_row("Save Folder", self.config.save_dir.clone()),
                ],
            )
            .into_any_element(),
            self.section_card("Saved Studio Presets", preset_rows)
                .into_any_element(),
            self.section_card(
                "Maintenance",
                vec![self
                    .setting_row(
                        "Reset Preferences",
                        "Restores all options to defaults while keeping saved Studio presets.",
                        reset_btn,
                    )
                    .into_any_element()],
            )
            .into_any_element(),
        ]
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let page_content = match self.active_page {
            SettingsPage::General => self.render_general(cx),
            SettingsPage::Capture => self.render_capture(cx),
            SettingsPage::Automation => self.render_automation(cx),
            SettingsPage::Hotkeys => self.render_hotkeys(cx),
            SettingsPage::Recording => self.render_recording(cx),
            SettingsPage::Storage => self.render_storage(cx),
            SettingsPage::About => self.render_about(cx),
        };

        div()
            .id("lumen-settings-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::Arrow)
            .bg(p.surface)
            .flex()
            .flex_row()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    // Content header
                    .child(
                        div()
                            .px_6()
                            .py_4()
                            .border_b_1()
                            .border_color(p.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_base()
                                            .text_color(p.text_primary)
                                            .child(self.active_page.title()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(self.active_page.subtitle()),
                                    ),
                            )
                            .when_some(self.toast.clone(), |d, (msg, is_err)| {
                                d.child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .rounded(px(6.0))
                                        .bg(p.surface_elevated)
                                        .border_1()
                                        .border_color(if is_err { p.danger } else { p.accent })
                                        .text_xs()
                                        .text_color(if is_err { p.danger } else { p.accent })
                                        .child(SharedString::from(msg)),
                                )
                            }),
                    )
                    // Scrollable page body
                    .child(
                        div()
                            .id("lumen-settings-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_6()
                            .py_5()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .children(page_content),
                    )
                    // Footer hint bar
                    .child(
                        div()
                            .px_6()
                            .py_2()
                            .border_t_1()
                            .border_color(p.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Changes save automatically to config.toml"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child("Esc to close"),
                            ),
                    ),
            )
    }
}
