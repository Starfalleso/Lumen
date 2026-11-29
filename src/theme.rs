use gpui::{Hsla, Rgba};
use serde::{Deserialize, Serialize};

/// Available UI color themes inspired by CleanShot X and modern dark editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeId {
    #[default]
    CarbonDark,
    TokyoNight,
    CatppuccinMocha,
    NocturneViolet,
}

/// Resolved color palette used across overlay controls, badges, and quick bars.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub surface: Hsla,
    pub surface_elevated: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub text_primary: Hsla,
    pub text_muted: Hsla,
    pub scrim: Hsla,
    pub danger: Hsla,
    #[allow(dead_code)]
    pub success: Hsla,
}

fn hex(rgba: u32) -> Hsla {
    Rgba {
        r: ((rgba >> 24) & 0xFF) as f32 / 255.0,
        g: ((rgba >> 16) & 0xFF) as f32 / 255.0,
        b: ((rgba >> 8) & 0xFF) as f32 / 255.0,
        a: (rgba & 0xFF) as f32 / 255.0,
    }
    .into()
}

impl ThemeId {
    pub fn palette(self) -> ThemePalette {
        match self {
            ThemeId::CarbonDark => ThemePalette {
                surface: hex(0x14161BF2),
                surface_elevated: hex(0x1E222AF7),
                border: hex(0xFFFFFF24),
                accent: hex(0x60A5FAFF),
                accent_hover: hex(0x93C5FDFF),
                text_primary: hex(0xF8FAFCFF),
                text_muted: hex(0x94A3B8FF),
                scrim: hex(0x090B0FA6),
                danger: hex(0xF87171FF),
                success: hex(0x34D399FF),
            },
            ThemeId::TokyoNight => ThemePalette {
                surface: hex(0x1A1B26F2),
                surface_elevated: hex(0x24283BF7),
                border: hex(0x7AA2F738),
                accent: hex(0x7AA2F7FF),
                accent_hover: hex(0x89B4FAFF),
                text_primary: hex(0xC0CAF5FF),
                text_muted: hex(0x787C99FF),
                scrim: hex(0x0D0E17A8),
                danger: hex(0xF7768EFF),
                success: hex(0x9ECE6AFF),
            },
            ThemeId::CatppuccinMocha => ThemePalette {
                surface: hex(0x1E1E2EF2),
                surface_elevated: hex(0x313244F7),
                border: hex(0xCDD6F429),
                accent: hex(0x89B4FAFF),
                accent_hover: hex(0xB4BEFEFF),
                text_primary: hex(0xCDD6F4FF),
                text_muted: hex(0xA6ADC8FF),
                scrim: hex(0x11111BA8),
                danger: hex(0xF38BA8FF),
                success: hex(0xA6E3A1FF),
            },
            ThemeId::NocturneViolet => ThemePalette {
                surface: hex(0x0D0B15F6),
                surface_elevated: hex(0x1D1633F7),
                border: hex(0xB79CED29),
                accent: hex(0xB79CEDFF),
                accent_hover: hex(0xD6C2FFFF),
                text_primary: hex(0xF0ECF7FF),
                text_muted: hex(0x9E96B3FF),
                scrim: hex(0x09080FB8),
                danger: hex(0xE07A6BFF),
                success: hex(0x58A89AFF),
            },
        }
    }
}
