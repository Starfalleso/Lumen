use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::theme::ThemeId;

/// Screen corner where floating thumbnail stack cards appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StackCorner {
    #[default]
    BottomRight,
    BottomLeft,
    TopRight,
    TopLeft,
}

/// File format used by automated saving after capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoSaveFormat {
    #[default]
    Png,
    Jpg,
    WebP,
}

impl AutoSaveFormat {
    pub fn label(self) -> &'static str {
        match self {
            AutoSaveFormat::Png => "PNG",
            AutoSaveFormat::Jpg => "JPG",
            AutoSaveFormat::WebP => "WebP",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            AutoSaveFormat::Png => "png",
            AutoSaveFormat::Jpg => "jpg",
            AutoSaveFormat::WebP => "webp",
        }
    }
}

/// ShareX-style automated actions executed after capturing a screenshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AfterCaptureTasks {
    pub auto_save: bool,
    pub auto_save_format: AutoSaveFormat,
    pub auto_redact_secrets: bool,
    pub auto_ocr_copy: bool,
    pub auto_scan_qr: bool,
    pub auto_open_studio: bool,
    pub auto_pin: bool,
    pub show_corner_stack: bool,
}

impl Default for AfterCaptureTasks {
    fn default() -> Self {
        Self {
            auto_save: false,
            auto_save_format: AutoSaveFormat::Png,
            auto_redact_secrets: false,
            auto_ocr_copy: false,
            auto_scan_qr: false,
            auto_open_studio: false,
            auto_pin: false,
            show_corner_stack: true,
        }
    }
}

/// User-saved Beautify Studio preset stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomBeautifyPreset {
    pub name: String,
    pub gradient: String,
    pub aspect: String,
    pub padding: u32,
    pub corner_radius: u32,
    pub shadow_enabled: bool,
    pub shadow_intensity_pct: u32,
    pub inner_border: bool,
    pub window_frame: bool,
}

impl Default for CustomBeautifyPreset {
    fn default() -> Self {
        Self {
            name: "Custom".to_owned(),
            gradient: "carbon-dark".to_owned(),
            aspect: "auto".to_owned(),
            padding: 48,
            corner_radius: 14,
            shadow_enabled: true,
            shadow_intensity_pct: 55,
            inner_border: true,
            window_frame: false,
        }
    }
}

/// Persistent Lumen configuration stored in `%APPDATA%\lumen\config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: ThemeId,
    pub replace_print_screen: bool,
    pub start_with_windows: bool,
    pub fallback_hotkey: String,
    pub hotkey_fullscreen: String,
    pub hotkey_ocr: String,
    pub hotkey_record_mp4: String,
    pub hotkey_record_gif: String,
    pub hotkey_scroll: String,
    pub save_dir: PathBuf,
    pub auto_copy: bool,
    pub instant_copy_on_release: bool,
    pub stack_corner: StackCorner,
    pub stack_timeout_secs: u64,
    pub history_limit: usize,
    pub mp4_fps: u32,
    pub gif_fps: u32,
    pub gif_max_width: u32,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub record_countdown_secs: u64,
    pub record_click_ripples: bool,
    pub audio_output_device: Option<String>,
    pub audio_input_device: Option<String>,
    pub gif_trim_after_record: bool,
    pub after_capture: AfterCaptureTasks,
    pub custom_beautify_presets: Vec<CustomBeautifyPreset>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: ThemeId::CarbonDark,
            replace_print_screen: true,
            start_with_windows: false,
            fallback_hotkey: "Alt+Shift+S".to_owned(),
            hotkey_fullscreen: String::new(),
            hotkey_ocr: String::new(),
            hotkey_record_mp4: String::new(),
            hotkey_record_gif: String::new(),
            hotkey_scroll: String::new(),
            save_dir: default_save_dir(),
            auto_copy: true,
            instant_copy_on_release: false,
            stack_corner: StackCorner::BottomRight,
            stack_timeout_secs: 6,
            history_limit: 30,
            mp4_fps: 30,
            gif_fps: 15,
            gif_max_width: 960,
            record_system_audio: true,
            record_microphone: false,
            record_countdown_secs: 0,
            record_click_ripples: false,
            audio_output_device: None,
            audio_input_device: None,
            gif_trim_after_record: true,
            after_capture: AfterCaptureTasks::default(),
            custom_beautify_presets: Vec::new(),
        }
    }
}

/// Returns the last-modified timestamp of `%APPDATA%\lumen\config.toml`, if it exists.
pub fn config_modified_time() -> Option<SystemTime> {
    fs::metadata(config_path()).and_then(|m| m.modified()).ok()
}

/// Returns the local capture history folder (`%LOCALAPPDATA%\lumen\history`).
pub fn history_dir() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .or_else(|| env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("lumen").join("history")
}

/// Returns the default screenshot output folder (`%USERPROFILE%\Pictures\Lumen`).
pub fn default_save_dir() -> PathBuf {
    let base = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Pictures").join("Lumen")
}

/// Returns `%APPDATA%\lumen\config.toml`.
pub fn config_path() -> PathBuf {
    let appdata = env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    appdata.join("lumen").join("config.toml")
}

impl Config {
    /// Loads configuration from `%APPDATA%\lumen\config.toml`, falling back to defaults if missing.
    pub fn load_or_default() -> Self {
        let path = config_path();
        Self::load_from_path(&path).unwrap_or_default()
    }

    /// Parses configuration from a specific path.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("reading config from {}", path.display()))?;
        let parsed: Self = toml::from_str(&raw)
            .with_context(|| format!("parsing TOML config in {}", path.display()))?;
        Ok(parsed)
    }

    /// Saves configuration to `%APPDATA%\lumen\config.toml`.
    pub fn save(&self) -> Result<()> {
        self.save_to_path(&config_path())
    }

    /// Saves configuration to a specific path, creating parent directories if needed.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating config dir {}", parent.display()))?;
        }
        let serialized = toml::to_string_pretty(self).context("serializing config to TOML")?;
        fs::write(path, serialized)
            .with_context(|| format!("writing config to {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_spec() {
        let cfg = Config::default();
        assert_eq!(cfg.theme, ThemeId::CarbonDark);
        assert!(cfg.replace_print_screen);
        assert!(!cfg.start_with_windows);
        assert_eq!(cfg.fallback_hotkey, "Alt+Shift+S");
        assert!(cfg.auto_copy);
        assert!(cfg.save_dir.ends_with("Lumen"));
        assert_eq!(cfg.stack_corner, StackCorner::BottomRight);
        assert_eq!(cfg.stack_timeout_secs, 6);
        assert_eq!(cfg.history_limit, 30);
        assert_eq!(cfg.mp4_fps, 30);
        assert_eq!(cfg.gif_fps, 15);
        assert_eq!(cfg.gif_max_width, 960);
        assert!(cfg.record_system_audio);
        assert!(!cfg.record_microphone);
        assert_eq!(cfg.record_countdown_secs, 0);
        assert!(!cfg.after_capture.auto_save);
        assert_eq!(cfg.after_capture.auto_save_format, AutoSaveFormat::Png);
        assert!(!cfg.after_capture.auto_redact_secrets);
        assert!(cfg.after_capture.show_corner_stack);
    }

    #[test]
    fn config_toml_roundtrip() {
        let cfg = Config {
            theme: ThemeId::TokyoNight,
            replace_print_screen: false,
            start_with_windows: true,
            fallback_hotkey: "Alt+Shift+S".to_owned(),
            save_dir: PathBuf::from(r"C:\Temp\Shots"),
            auto_copy: false,
            stack_corner: StackCorner::TopLeft,
            stack_timeout_secs: 10,
            history_limit: 50,
            mp4_fps: 60,
            gif_fps: 24,
            gif_max_width: 720,
            record_system_audio: false,
            record_microphone: true,
            record_countdown_secs: 3,
            ..Config::default()
        };
        let toml_str = toml::to_string_pretty(&cfg).expect("serialize");
        let parsed: Config = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn config_partial_toml_uses_defaults() {
        let partial = r#"theme = "nocturne-violet""#;
        let parsed: Config = toml::from_str(partial).expect("deserialize partial");
        assert_eq!(parsed.theme, ThemeId::NocturneViolet);
        assert!(parsed.replace_print_screen);
        assert!(parsed.auto_copy);
        assert_eq!(parsed.stack_corner, StackCorner::BottomRight);
        assert_eq!(parsed.stack_timeout_secs, 6);
    }
}
