use crate::typography::apply_typography_and_scale;
use gpui::{px, rgb, App, Hsla, Window, WindowAppearance};
use gpui_component::{Theme, ThemeConfig, ThemeMode};
use hil_desktop_core::{AppConfig, CustomThemeEntry};
use std::rc::Rc;

/// Theme-adaptive high-contrast semantic colors (WCAG AA >= 4.5:1 on both dark and light surfaces).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticColors {
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub info: Hsla,
    pub purple: Hsla,
    pub pink: Hsla,
}

impl SemanticColors {
    #[inline]
    pub fn for_theme(is_dark: bool) -> Self {
        if is_dark {
            Self {
                success: rgb(0x10b981).into(), // Emerald-500
                warning: rgb(0xf59e0b).into(), // Amber-500
                danger: rgb(0xf43f5e).into(),  // Rose-500
                info: rgb(0x38bdf8).into(),    // Sky-400
                purple: rgb(0xa855f7).into(),  // Purple-500
                pink: rgb(0xd946ef).into(),    // Fuchsia-500
            }
        } else {
            Self {
                success: rgb(0x047857).into(), // Emerald-700 (~5.5:1 on white)
                warning: rgb(0xb45309).into(), // Amber-700 (~5.0:1 on white)
                danger: rgb(0xbe123c).into(),  // Rose-700 (~6.4:1 on white)
                info: rgb(0x0369a1).into(),    // Sky-700 (~6.1:1 on white)
                purple: rgb(0x7e22ce).into(),  // Purple-700 (~6.9:1 on white)
                pink: rgb(0xa21caf).into(),    // Fuchsia-700 (~6.1:1 on white)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceMode {
    Dark,
    Light,
    Auto,
}

impl AppearanceMode {
    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "auto" | "system" => Self::Auto,
            _ => Self::Dark,
        }
    }

    pub fn as_id(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Auto => "Auto",
        }
    }

    pub fn resolve_is_dark(self, window: Option<&Window>, cx: &App) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::Auto => {
                let app_appear = window
                    .map(|w| w.appearance())
                    .unwrap_or_else(|| cx.window_appearance());
                matches!(
                    app_appear,
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                )
            }
        }
    }
}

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
                accent: 0xb45309,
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

    pub fn try_from_id(id: &str) -> Option<Self> {
        match id {
            "DarkSlate" => Some(Self::DarkSlate),
            "DarkNavy" => Some(Self::DarkNavy),
            "DarkForest" => Some(Self::DarkForest),
            "DarkCrimson" => Some(Self::DarkCrimson),
            "DarkPurple" => Some(Self::DarkPurple),
            "LightWhite" => Some(Self::LightWhite),
            "LightWarm" => Some(Self::LightWarm),
            "LightIce" => Some(Self::LightIce),
            "LightSakura" => Some(Self::LightSakura),
            _ => None,
        }
    }
}

/// Parse `#RRGGBB`, `0xRRGGBB`, or `RRGGBB` into `0x00RRGGBB`.
pub fn parse_hex_color_u32(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else if hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        // #RRGGBBAA -> take RGB
        u32::from_str_radix(&hex[..6], 16).ok()
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedPalette {
    pub is_dark: bool,
    pub bg: u32,
    pub card_bg: u32,
    pub card_subtle: u32,
    pub border: u32,
    pub text: u32,
    pub text_muted: u32,
    pub accent: u32,
}

impl From<ThemePalette> for ResolvedPalette {
    fn from(p: ThemePalette) -> Self {
        Self {
            is_dark: p.is_dark,
            bg: p.bg,
            card_bg: p.card_bg,
            card_subtle: p.card_subtle,
            border: p.border,
            text: p.text,
            text_muted: p.text_muted,
            accent: p.accent,
        }
    }
}

pub fn resolve_custom_theme_palette(entry: &CustomThemeEntry) -> ResolvedPalette {
    let base = if entry.is_dark {
        ThemePreset::DarkSlate.palette()
    } else {
        ThemePreset::LightWhite.palette()
    };
    let read_hex = |keys: &[&str], fallback: u32| -> u32 {
        for k in keys {
            if let Some(s) = entry.raw_json.get(*k).and_then(|v| v.as_str()) {
                if let Some(c) = parse_hex_color_u32(s) {
                    return c;
                }
            }
            if let Some(colors_obj) = entry.raw_json.get("colors").and_then(|v| v.as_object()) {
                if let Some(s) = colors_obj.get(*k).and_then(|v| v.as_str()) {
                    if let Some(c) = parse_hex_color_u32(s) {
                        return c;
                    }
                }
            }
        }
        fallback
    };

    ResolvedPalette {
        is_dark: entry.is_dark,
        bg: read_hex(&["bg", "background"], base.bg),
        card_bg: read_hex(&["card_bg", "secondary", "secondary.background"], base.card_bg),
        card_subtle: read_hex(
            &["card_subtle", "muted", "muted.background", "accent.background"],
            base.card_subtle,
        ),
        border: read_hex(&["border"], base.border),
        text: read_hex(&["text", "foreground"], base.text),
        text_muted: read_hex(&["text_muted", "muted_foreground", "muted.foreground"], base.text_muted),
        accent: read_hex(&["accent", "primary", "primary.background"], base.accent),
    }
}

fn apply_resolved_palette_slots(p: ResolvedPalette, cx: &mut App) {
    let sem = SemanticColors::for_theme(p.is_dark);
    let bg: Hsla = rgb(p.bg).into();
    let card: Hsla = rgb(p.card_bg).into();
    let subtle: Hsla = rgb(p.card_subtle).into();
    let border: Hsla = rgb(p.border).into();
    let fg: Hsla = rgb(p.text).into();
    let muted_fg: Hsla = rgb(p.text_muted).into();
    let accent: Hsla = rgb(p.accent).into();
    // Compute readable foreground on primary accent pill using relative luminance approximation
    let r = ((p.accent >> 16) & 0xFF) as f32 / 255.0;
    let g = ((p.accent >> 8) & 0xFF) as f32 / 255.0;
    let b = (p.accent & 0xFF) as f32 / 255.0;
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let accent_fg: Hsla = if lum > 0.56 {
        rgb(0x09090b).into()
    } else {
        rgb(0xffffff).into()
    };
    let solid_on_status: Hsla = rgb(0xffffff).into();

    let theme = Theme::global_mut(cx);
    // Core surfaces & typography
    theme.colors.background = bg;
    theme.colors.foreground = fg;
    theme.colors.border = border;
    theme.colors.window_border = border;
    theme.colors.overlay = Hsla::from(rgb(0x000000)).opacity(if p.is_dark { 0.68 } else { 0.45 });
    theme.colors.muted = subtle;
    theme.colors.muted_foreground = muted_fg;

    // Secondary / Cards / Panels
    theme.colors.secondary = card;
    theme.colors.secondary_hover = subtle;
    theme.colors.secondary_active = subtle.opacity(0.85);
    theme.colors.secondary_foreground = fg;

    // Primary / Brand Accent
    theme.colors.primary = accent;
    theme.colors.primary_hover = accent.opacity(0.88);
    theme.colors.primary_active = accent.opacity(0.76);
    theme.colors.primary_foreground = accent_fg;

    // Hover & subtle accent fills
    theme.colors.accent = subtle;
    theme.colors.accent_foreground = fg;

    // Sidebar / Navigation / Titlebar
    theme.colors.sidebar = card;
    theme.colors.sidebar_border = border;
    theme.colors.sidebar_foreground = fg;
    theme.colors.sidebar_accent = subtle;
    theme.colors.sidebar_accent_foreground = fg;
    theme.colors.sidebar_primary = accent;
    theme.colors.sidebar_primary_foreground = accent_fg;
    theme.colors.title_bar = card;
    theme.colors.title_bar_border = border;
    theme.colors.tiles = bg;

    // Popover / Dropdown / List / Table / Tabs
    theme.colors.popover = card;
    theme.colors.popover_foreground = fg;
    theme.colors.list = card;
    theme.colors.list_even = subtle.opacity(0.45);
    theme.colors.list_head = subtle;
    theme.colors.list_hover = subtle;
    theme.colors.list_active = accent.opacity(if p.is_dark { 0.20 } else { 0.14 });
    theme.colors.list_active_border = accent.opacity(0.65);

    theme.colors.table = card;
    theme.colors.table_even = subtle.opacity(0.40);
    theme.colors.table_head = subtle;
    theme.colors.table_head_foreground = muted_fg;
    theme.colors.table_hover = subtle;
    theme.colors.table_active = accent.opacity(if p.is_dark { 0.20 } else { 0.14 });
    theme.colors.table_active_border = accent.opacity(0.65);
    theme.colors.table_row_border = border;

    theme.colors.tab = subtle.opacity(0.5);
    theme.colors.tab_bar = card;
    theme.colors.tab_bar_segmented = subtle;
    theme.colors.tab_foreground = muted_fg;
    theme.colors.tab_active = bg;
    theme.colors.tab_active_foreground = fg;

    // Containers & Description Lists
    theme.colors.group_box = card;
    theme.colors.group_box_foreground = fg;
    theme.colors.accordion = card;
    theme.colors.accordion_hover = subtle;
    theme.colors.description_list_label = subtle;
    theme.colors.description_list_label_foreground = muted_fg;

    // Inputs, Selection, Scrollbars, Controls
    theme.colors.input = border;
    theme.colors.ring = accent;
    theme.colors.caret = accent;
    theme.colors.selection = accent.opacity(if p.is_dark { 0.30 } else { 0.22 });
    theme.colors.drag_border = accent.opacity(0.7);
    theme.colors.drop_target = accent.opacity(0.18);

    theme.colors.scrollbar = bg.opacity(0.3);
    theme.colors.scrollbar_thumb = muted_fg.opacity(0.38);
    theme.colors.scrollbar_thumb_hover = muted_fg.opacity(0.62);

    theme.colors.switch = subtle;
    theme.colors.switch_thumb = fg;
    theme.colors.slider_bar = accent;
    theme.colors.slider_thumb = accent_fg;
    theme.colors.progress_bar = accent;
    theme.colors.skeleton = subtle;

    // Semantic Status Slots & Links / Charts
    theme.colors.success = sem.success;
    theme.colors.success_hover = sem.success.opacity(0.88);
    theme.colors.success_active = sem.success.opacity(0.76);
    theme.colors.success_foreground = solid_on_status;

    theme.colors.warning = sem.warning;
    theme.colors.warning_hover = sem.warning.opacity(0.88);
    theme.colors.warning_active = sem.warning.opacity(0.76);
    theme.colors.warning_foreground = solid_on_status;

    theme.colors.danger = sem.danger;
    theme.colors.danger_hover = sem.danger.opacity(0.88);
    theme.colors.danger_active = sem.danger.opacity(0.76);
    theme.colors.danger_foreground = solid_on_status;

    theme.colors.info = sem.info;
    theme.colors.info_hover = sem.info.opacity(0.88);
    theme.colors.info_active = sem.info.opacity(0.76);
    theme.colors.info_foreground = solid_on_status;

    theme.colors.link = accent;
    theme.colors.link_hover = accent.opacity(0.82);
    theme.colors.link_active = accent.opacity(0.70);
    theme.colors.bullish = sem.success;
    theme.colors.bearish = sem.danger;
    theme.colors.chart_1 = accent;
    theme.colors.chart_2 = sem.info;
    theme.colors.chart_3 = sem.warning;
    theme.colors.chart_4 = sem.purple;
    theme.colors.chart_5 = sem.danger;
}

/// Preserve existing typography across `Theme::change` (which internally calls `Theme::apply_config`
/// and would otherwise reset `font_size` back to `16px` and clobber custom font families).
fn change_theme_mode_preserving_typography(
    mode: ThemeMode,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let saved_typo = if cx.has_global::<Theme>() {
        let t = Theme::global(cx);
        Some((
            t.font_size,
            t.mono_font_size,
            t.font_family.clone(),
            t.mono_font_family.clone(),
        ))
    } else {
        None
    };

    Theme::change(mode, window, cx);

    if let Some((fs, mfs, ff, mff)) = saved_typo {
        let t = Theme::global_mut(cx);
        t.font_size = fs;
        t.mono_font_size = mfs;
        t.font_family = ff;
        t.mono_font_family = mff;
    }
}

/// Apply a built-in `ThemePreset` while strictly preserving current UI zoom scale and font families.
pub fn apply_theme_preset(preset: ThemePreset, window: Option<&mut Window>, cx: &mut App) {
    let p: ResolvedPalette = preset.palette().into();
    let mode = if p.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    change_theme_mode_preserving_typography(mode, window, cx);
    apply_resolved_palette_slots(p, cx);
}

/// Full Option-A theme + skinning + typography pipeline:
/// 1. Resolves `AppearanceMode` (`Dark | Light | Auto` system appearance sync);
/// 2. Applies either a built-in `ThemePreset` or an external `themes/*.json` `CustomThemeEntry`
///    (supporting both `gpui_component::ThemeConfig` JSON and concise palette JSON);
/// 3. Applies optional `custom_accent_hex` override;
/// 4. Re-applies `apply_typography_and_scale(cfg, cx)` so theme changes NEVER reset UI zoom or fonts!
pub fn apply_full_theme_and_typography(
    cfg: &AppConfig,
    custom_themes: &[CustomThemeEntry],
    mut window: Option<&mut Window>,
    cx: &mut App,
) -> (ThemePreset, Option<String>) {
    let appearance = AppearanceMode::from_id(&cfg.appearance_mode);
    let want_dark = appearance.resolve_is_dark(window.as_deref(), cx);

    // Check if `cfg.theme_id` selects an external `themes/*.json` entry
    if let Some(custom) = custom_themes.iter().find(|e| e.id == cfg.theme_id) {
        let custom_matches_auto = appearance != AppearanceMode::Auto || custom.is_dark == want_dark;
        if custom_matches_auto {
            let mut pal = resolve_custom_theme_palette(custom);
            if let Some(acc) = cfg.custom_accent_hex {
                pal.accent = acc & 0x00FF_FFFF;
            }
            let mode = if pal.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            change_theme_mode_preserving_typography(mode, window.as_deref_mut(), cx);
            // If full `gpui_component::ThemeConfig` JSON is provided, apply it first, then layer slots
            if custom.raw_json.get("colors").is_some() {
                if let Ok(mut tc) = serde_json::from_value::<ThemeConfig>(custom.raw_json.clone()) {
                    tc.mode = mode;
                    Theme::global_mut(cx).apply_config(&Rc::new(tc));
                }
            }
            apply_resolved_palette_slots(pal, cx);
            apply_typography_and_scale(cfg, cx);
            if let Some(w) = window {
                w.refresh();
            }
            let fallback_preset = if pal.is_dark {
                ThemePreset::DarkSlate
            } else {
                ThemePreset::LightWhite
            };
            return (fallback_preset, Some(custom.id.clone()));
        }
    }

    let mut preset = ThemePreset::from_id(&cfg.theme_id);
    if appearance == AppearanceMode::Auto && preset.palette().is_dark != want_dark {
        preset = if want_dark {
            ThemePreset::DarkSlate
        } else {
            ThemePreset::LightWhite
        };
    }

    let mut pal: ResolvedPalette = preset.palette().into();
    if let Some(acc) = cfg.custom_accent_hex {
        pal.accent = acc & 0x00FF_FFFF;
    }
    let mode = if pal.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    change_theme_mode_preserving_typography(mode, window.as_deref_mut(), cx);
    apply_resolved_palette_slots(pal, cx);
    apply_typography_and_scale(cfg, cx);
    if let Some(w) = window {
        w.refresh();
    }
    (preset, None)
}

/// Curated preset colors for serial RX text rendering (shown in Advanced Settings & Serial Context Menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SerialRxColorPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub hex: Option<u32>,
}

pub const SERIAL_RX_COLOR_PRESETS: &[SerialRxColorPreset] = &[
    SerialRxColorPreset { id: "default", label: "跟随主题", hex: None },
    SerialRxColorPreset { id: "green", label: "经典终端绿", hex: Some(0x22C55E) },
    SerialRxColorPreset { id: "phosphor", label: "荧光绿", hex: Some(0x4ADE80) },
    SerialRxColorPreset { id: "cyan", label: "赛博青", hex: Some(0x06B6D4) },
    SerialRxColorPreset { id: "amber", label: "琥珀金", hex: Some(0xF59E0B) },
    SerialRxColorPreset { id: "sky", label: "冰川蓝", hex: Some(0x38BDF8) },
    SerialRxColorPreset { id: "orange", label: "珊瑚橙", hex: Some(0xFB923C) },
    SerialRxColorPreset { id: "violet", label: "极光紫", hex: Some(0xA78BFA) },
];

pub fn serial_rx_color_label(hex: Option<u32>) -> String {
    let norm = hex.map(|h| h & 0x00FF_FFFF);
    if let Some(p) = SERIAL_RX_COLOR_PRESETS.iter().find(|p| p.hex == norm) {
        return p.label.to_string();
    }
    match norm {
        Some(h) => format!("#{:06X}", h),
        None => "跟随主题".to_string(),
    }
}

/// Legacy compatibility helper; prefer `apply_typography_and_scale`.
pub fn apply_font_size(size_px: u8, cx: &mut App) {
    if !cx.has_global::<Theme>() {
        gpui_component::theme::init(cx);
    }
    let clamped = size_px.clamp(10, 24) as f32;
    let theme = Theme::global_mut(cx);
    theme.mono_font_size = px(clamped);
}
