use gpui::{px, rgb, App, Hsla, Window};
use gpui_component::{Theme, ThemeMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    DarkSlate,
    DarkNavy,
    DarkForest,
    DarkCrimson,
    DarkPurple,
    LightWhite,
    LightWarm,
    LightIce,
    LightSakura,
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub id: ThemePreset,
    pub name: &'static str,
    pub is_dark: bool,
    pub bg: u32,
    pub card_bg: u32,
    pub card_subtle: u32,
    pub border: u32,
    pub text: u32,
    pub text_muted: u32,
    pub accent: u32,
}

impl ThemePreset {
    pub const ALL: [ThemePreset; 9] = [
        Self::DarkSlate,
        Self::DarkNavy,
        Self::DarkForest,
        Self::DarkCrimson,
        Self::DarkPurple,
        Self::LightWhite,
        Self::LightWarm,
        Self::LightIce,
        Self::LightSakura,
    ];

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::DarkSlate => ThemePalette {
                id: self,
                name: "Cyberpunk Slate",
                is_dark: true,
                bg: 0x09090b,
                card_bg: 0x141417,
                card_subtle: 0x1c1c22,
                border: 0x27272a,
                text: 0xfafafa,
                text_muted: 0xa1a1aa,
                accent: 0x10b981,
            },
            Self::DarkNavy => ThemePalette {
                id: self,
                name: "Deep Navy",
                is_dark: true,
                bg: 0x060e1a,
                card_bg: 0x0c182b,
                card_subtle: 0x11223d,
                border: 0x1e3354,
                text: 0xf0f6fc,
                text_muted: 0x8b9db5,
                accent: 0x38bdf8,
            },
            Self::DarkForest => ThemePalette {
                id: self,
                name: "Emerald Forest",
                is_dark: true,
                bg: 0x041209,
                card_bg: 0x0a2113,
                card_subtle: 0x0f2e1b,
                border: 0x164024,
                text: 0xf0fdf4,
                text_muted: 0x86efac,
                accent: 0x22c55e,
            },
            Self::DarkCrimson => ThemePalette {
                id: self,
                name: "Crimson Dark",
                is_dark: true,
                bg: 0x14070a,
                card_bg: 0x220c12,
                card_subtle: 0x30111a,
                border: 0x4a1523,
                text: 0xfff1f2,
                text_muted: 0xfb7185,
                accent: 0xf43f5e,
            },
            Self::DarkPurple => ThemePalette {
                id: self,
                name: "Nebula Purple",
                is_dark: true,
                bg: 0x0d0716,
                card_bg: 0x180e28,
                card_subtle: 0x24143d,
                border: 0x3b1b61,
                text: 0xfaf5ff,
                text_muted: 0xd8b4fe,
                accent: 0xc084fc,
            },
            Self::LightWhite => ThemePalette {
                id: self,
                name: "Clean Slate",
                is_dark: false,
                bg: 0xf3f5f8,
                card_bg: 0xffffff,
                card_subtle: 0xe9eef5,
                border: 0xcbd5e1,
                text: 0x0f172a,
                text_muted: 0x475569,
                accent: 0x059669,
            },
            Self::LightWarm => ThemePalette {
                id: self,
                name: "Warm Sand",
                is_dark: false,
                bg: 0xf9f5ec,
                card_bg: 0xffffff,
                card_subtle: 0xf4ecdc,
                border: 0xded2bd,
                text: 0x292524,
                text_muted: 0x57534e,
                accent: 0xd97706,
            },
            Self::LightIce => ThemePalette {
                id: self,
                name: "Arctic Ice",
                is_dark: false,
                bg: 0xeaf1f8,
                card_bg: 0xffffff,
                card_subtle: 0xdbe7f3,
                border: 0xb8cde2,
                text: 0x1e293b,
                text_muted: 0x334155,
                accent: 0x0284c7,
            },
            Self::LightSakura => ThemePalette {
                id: self,
                name: "Sakura Light",
                is_dark: false,
                bg: 0xf9edf1,
                card_bg: 0xffffff,
                card_subtle: 0xf5dde4,
                border: 0xe4bfcc,
                text: 0x2b171d,
                text_muted: 0x5e3340,
                accent: 0xe11d48,
            },
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&p| p == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn as_id(self) -> &'static str {
        match self {
            Self::DarkSlate => "DarkSlate",
            Self::DarkNavy => "DarkNavy",
            Self::DarkForest => "DarkForest",
            Self::DarkCrimson => "DarkCrimson",
            Self::DarkPurple => "DarkPurple",
            Self::LightWhite => "LightWhite",
            Self::LightWarm => "LightWarm",
            Self::LightIce => "LightIce",
            Self::LightSakura => "LightSakura",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "DarkNavy" => Self::DarkNavy,
            "DarkForest" => Self::DarkForest,
            "DarkCrimson" => Self::DarkCrimson,
            "DarkPurple" => Self::DarkPurple,
            "LightWhite" => Self::LightWhite,
            "LightWarm" => Self::LightWarm,
            "LightIce" => Self::LightIce,
            "LightSakura" => Self::LightSakura,
            _ => Self::DarkSlate,
        }
    }
}

pub fn apply_theme_preset(preset: ThemePreset, window: Option<&mut Window>, cx: &mut App) {
    let p = preset.palette();
    let mode = if p.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);

    let bg: Hsla = rgb(p.bg).into();
    let card: Hsla = rgb(p.card_bg).into();
    let subtle: Hsla = rgb(p.card_subtle).into();
    let border: Hsla = rgb(p.border).into();
    let fg: Hsla = rgb(p.text).into();
    let muted_fg: Hsla = rgb(p.text_muted).into();
    let accent: Hsla = rgb(p.accent).into();
    let accent_fg: Hsla = if p.is_dark {
        rgb(0x09090b).into()
    } else {
        rgb(0xffffff).into()
    };

    let theme = Theme::global_mut(cx);
    theme.colors.background = bg;
    theme.colors.foreground = fg;
    theme.colors.border = border;
    theme.colors.muted = subtle;
    theme.colors.muted_foreground = muted_fg;
    theme.colors.secondary = card;
    theme.colors.secondary_hover = subtle;
    theme.colors.secondary_foreground = fg;
    theme.colors.primary = accent;
    theme.colors.primary_hover = accent.opacity(0.88);
    theme.colors.primary_foreground = accent_fg;
    theme.colors.accent = subtle;
    theme.colors.accent_foreground = fg;
    theme.colors.sidebar = card;
    theme.colors.sidebar_border = border;
    theme.colors.sidebar_foreground = fg;
    theme.colors.popover = card;
    theme.colors.popover_foreground = fg;
    theme.colors.list = card;
    theme.colors.list_hover = subtle;
    theme.colors.group_box = card;
    theme.colors.group_box_foreground = fg;
    theme.colors.ring = accent;
    theme.colors.input = border;
}

pub fn apply_font_size(size_px: u8, cx: &mut App) {
    let clamped = size_px.clamp(11, 18) as f32;
    let theme = Theme::global_mut(cx);
    theme.font_size = px(clamped);
    theme.mono_font_size = px((clamped - 1.0).max(10.0));
}
