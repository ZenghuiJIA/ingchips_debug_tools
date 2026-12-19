use gpui::{
    point, px, rems, size, App, Bounds, DisplayId, Pixels, Rems, SharedString, TitlebarOptions,
    Window, WindowBounds, WindowOptions,
};
use gpui_component::Theme;
use hil_desktop_core::AppConfig;
use std::borrow::Cow;
use std::collections::HashSet;

pub const BASE_REM_PX: f32 = 16.0;
pub const MIN_WINDOW_WIDTH: f32 = 960.0;
pub const MIN_WINDOW_HEIGHT: f32 = 640.0;
pub const UI_SCALE_PRESETS: [u16; 8] = [80, 90, 100, 110, 125, 150, 175, 200];

static JETBRAINS_MONO_REGULAR_TTF: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
static JETBRAINS_MONO_BOLD_TTF: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf");

pub const RECOMMENDED_UI_FONTS: &[&str] = &[
    ".SystemUIFont",
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "微软雅黑",
    "Segoe UI",
    "Inter",
    "Noto Sans SC",
    "Noto Sans CJK SC",
    "PingFang SC",
    "Ubuntu",
    "DejaVu Sans",
];

pub const RECOMMENDED_MONO_FONTS: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "Fira Code",
    "Sarasa Mono SC",
    "更纱黑体 Mono SC",
    "Source Code Pro",
    "DejaVu Sans Mono",
    "Menlo",
    "Monaco",
];

/// Convert a 100%-scale logical pixel design measurement into `Rems` (`1rem = 16px` at 100% zoom).
/// Any UI dimension or text size wrapped in `rem_px(N)` scales proportionally with `ui_scale_percent`.
#[inline]
pub fn rem_px(px_at_100: f32) -> Rems {
    rems(px_at_100 / BASE_REM_PX)
}

/// Return the currently active independent monospace font size (`10.0..=24.0` px) for terminal,
/// Hex dump, register tables, and code/log views.
#[inline]
pub fn mono_font_size(cx: &App) -> Pixels {
    if cx.has_global::<Theme>() {
        Theme::global(cx).mono_font_size
    } else {
        px(13.0)
    }
}

/// Register bundled open-source OFL `JetBrains Mono` (Regular & Bold) into GPUI's `TextSystem`
/// so clean aligned monospace rendering works out-of-the-box on bare Windows/Linux installations.
pub fn register_bundled_fonts(cx: &App) {
    let _ = cx.text_system().add_fonts(vec![
        Cow::Borrowed(JETBRAINS_MONO_REGULAR_TTF),
        Cow::Borrowed(JETBRAINS_MONO_BOLD_TTF),
    ]);
}

/// Apply dual-track UI zoom (`80%..=200%` over standard `16.0px` rem base), UI font family,
/// independent monospace font family, and independent monospace font size (`10.0..=24.0px`).
///
/// Note: `gpui_component::Root::render` sets `window.set_rem_size(cx.theme().font_size)` on every frame,
/// so updating `theme.font_size` cleanly scales the entire `rem`-based UI hierarchy.
pub fn apply_typography_and_scale(cfg: &AppConfig, cx: &mut App) {
    if !cx.has_global::<Theme>() {
        gpui_component::theme::init(cx);
    }
    let scale_pct = cfg.clamped_ui_scale_percent() as f32;
    let rem_base = BASE_REM_PX * (scale_pct / 100.0);
    let mono_px = cfg.clamped_mono_font_size_px();

    let ui_family = {
        let trimmed = cfg.ui_font_family.trim();
        if trimmed.is_empty() {
            ".SystemUIFont"
        } else {
            trimmed
        }
    };
    let mono_family = {
        let trimmed = cfg.mono_font_family.trim();
        if trimmed.is_empty() {
            "JetBrains Mono"
        } else {
            trimmed
        }
    };

    let theme = Theme::global_mut(cx);
    theme.font_size = px(rem_base);
    theme.mono_font_size = px(mono_px);
    theme.font_family = SharedString::from(ui_family.to_string());
    theme.mono_font_family = SharedString::from(mono_family.to_string());
}

#[inline]
pub fn step_ui_scale(current: u16, delta: i16) -> u16 {
    let next = (current as i32 + delta as i32).clamp(80, 200) as u16;
    // Snap to 5% / 10% friendly steps when stepping from 125% / 175%
    ((next + 2) / 5 * 5).clamp(80, 200)
}

/// Discovered system + bundled font catalog for searchable UI & monospace font selectors.
#[derive(Debug, Clone)]
pub struct FontCatalog {
    pub ui_fonts: Vec<SharedString>,
    pub mono_fonts: Vec<SharedString>,
}

impl FontCatalog {
    pub fn discover(cx: &App, active_ui: &str, active_mono: &str) -> Self {
        let raw_names = cx.text_system().all_font_names();
        let mut installed_clean: Vec<String> = Vec::with_capacity(raw_names.len() + 4);
        let mut seen_lower: HashSet<String> = HashSet::with_capacity(raw_names.len() + 4);

        for raw in raw_names {
            let trimmed = raw.trim();
            // Filter out empty names and Windows GDI/DirectWrite '@' vertical CJK aliases
            if trimmed.is_empty() || trimmed.starts_with('@') {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen_lower.insert(key) {
                installed_clean.push(trimmed.to_string());
            }
        }
        installed_clean.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));

        let installed_lookup: HashSet<String> = installed_clean
            .iter()
            .map(|s| s.to_lowercase())
            .collect();

        let build_ordered = |recommended: &[&str],
                             always_available: &[&str],
                             current: &str|
         -> Vec<SharedString> {
            let mut out: Vec<SharedString> = Vec::with_capacity(installed_clean.len() + 8);
            let mut added: HashSet<String> = HashSet::with_capacity(installed_clean.len() + 8);

            let mut push_unique = |name: &str| {
                let t = name.trim();
                if t.is_empty() {
                    return;
                }
                let low = t.to_lowercase();
                if added.insert(low) {
                    out.push(SharedString::from(t.to_string()));
                }
            };

            for &always in always_available {
                push_unique(always);
            }
            for &rec in recommended {
                if installed_lookup.contains(&rec.to_lowercase()) {
                    push_unique(rec);
                }
            }
            if !current.trim().is_empty() {
                push_unique(current.trim());
            }
            for name in &installed_clean {
                push_unique(name);
            }
            out
        };

        let ui_fonts = build_ordered(RECOMMENDED_UI_FONTS, &[".SystemUIFont"], active_ui);
        let mono_fonts = build_ordered(
            RECOMMENDED_MONO_FONTS,
            &["JetBrains Mono", "Consolas"],
            active_mono,
        );

        Self {
            ui_fonts,
            mono_fonts,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayGeometry {
    pub id: Option<DisplayId>,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl DisplayGeometry {
    pub fn right(self) -> f32 {
        self.left + self.width
    }

    pub fn bottom(self) -> f32 {
        self.top + self.height
    }

    pub fn contains_point(self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.right() && y >= self.top && y < self.bottom()
    }

    pub fn intersection_area(self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
        let ix0 = self.left.max(x);
        let iy0 = self.top.max(y);
        let ix1 = self.right().min(x + w);
        let iy1 = self.bottom().min(y + h);
        ((ix1 - ix0).max(0.0), (iy1 - iy0).max(0.0))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayDescriptor {
    pub uuid: Option<String>,
    pub geom: DisplayGeometry,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedPlacement {
    pub display_id: Option<DisplayId>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub used_fallback_center: bool,
}

/// Pure multi-monitor placement solver with off-screen safety clamp, 4K/Ultrawide support,
/// titlebar visibility enforcement, and unplugged-monitor primary centered fallback.
pub fn resolve_window_placement(
    cfg: &AppConfig,
    displays: &[DisplayDescriptor],
) -> ResolvedPlacement {
    let req_w = if cfg.window_width.is_finite() && cfg.window_width > 0.0 {
        cfg.window_width.max(MIN_WINDOW_WIDTH)
    } else {
        1440.0
    };
    let req_h = if cfg.window_height.is_finite() && cfg.window_height > 0.0 {
        cfg.window_height.max(MIN_WINDOW_HEIGHT)
    } else {
        900.0
    };

    if displays.is_empty() {
        return ResolvedPlacement {
            display_id: None,
            x: 100.0,
            y: 80.0,
            width: req_w.clamp(MIN_WINDOW_WIDTH, 3840.0),
            height: req_h.clamp(MIN_WINDOW_HEIGHT, 2160.0),
            used_fallback_center: true,
        };
    }

    let primary_idx = displays
        .iter()
        .position(|d| d.is_primary)
        .unwrap_or(0);

    let clamp_size_to_display = |g: DisplayGeometry| -> (f32, f32) {
        let max_w = g.width.max(MIN_WINDOW_WIDTH);
        let max_h = g.height.max(MIN_WINDOW_HEIGHT);
        let min_w = MIN_WINDOW_WIDTH.min(max_w);
        let min_h = MIN_WINDOW_HEIGHT.min(max_h);
        (req_w.clamp(min_w, max_w), req_h.clamp(min_h, max_h))
    };

    if let (Some(sx), Some(sy)) = (cfg.window_x, cfg.window_y) {
        if sx.is_finite() && sy.is_finite() {
            let cx_pt = sx + req_w * 0.5;
            let cy_pt = sy + req_h * 0.5;

            // Find best online display with at least 120x80 visible overlap
            let mut best_idx: Option<usize> = None;
            let mut best_score: f32 = -1.0;

            for (idx, disp) in displays.iter().enumerate() {
                let (iw, ih) = disp.geom.intersection_area(sx, sy, req_w, req_h);
                if iw >= 120.0 && ih >= 80.0 {
                    let mut score = iw * ih;
                    if disp.geom.contains_point(cx_pt, cy_pt) {
                        score += 10_000_000.0;
                    }
                    if let (Some(saved_uuid), Some(cur_uuid)) =
                        (cfg.window_display_uuid.as_deref(), disp.uuid.as_deref())
                    {
                        if !saved_uuid.is_empty() && saved_uuid == cur_uuid {
                            score += 5_000_000.0;
                        }
                    }
                    if score > best_score {
                        best_score = score;
                        best_idx = Some(idx);
                    }
                }
            }

            if let Some(hit_idx) = best_idx {
                let g = displays[hit_idx].geom;
                let (w, h) = clamp_size_to_display(g);
                // Clamp inside target monitor so titlebar is always reachable AND center stays
                // inside target monitor (required by GPUI Windows `check_given_bounds`).
                let max_x = (g.right() - w).max(g.left);
                let max_y = (g.bottom() - h).max(g.top);
                let x = sx.clamp(g.left, max_x);
                let y = sy.clamp(g.top, max_y);
                return ResolvedPlacement {
                    display_id: g.id,
                    x,
                    y,
                    width: w,
                    height: h,
                    used_fallback_center: false,
                };
            }
        }
    }

    // Fallback: center cleanly on primary display
    let g = displays[primary_idx].geom;
    let (w, h) = clamp_size_to_display(g);
    let x = g.left + ((g.width - w) * 0.5).max(0.0);
    let y = g.top + ((g.height - h) * 0.5).max(0.0);
    ResolvedPlacement {
        display_id: g.id,
        x,
        y,
        width: w,
        height: h,
        used_fallback_center: true,
    }
}

/// Build `gpui::WindowOptions` restoring exact multi-monitor coordinates, `display_id`
/// (preventing GPUI Windows from resetting secondary-monitor coordinates back to primary),
/// `Windowed / Maximized / Fullscreen` state, and `960x640` minimum size constraint.
pub fn build_startup_window_options(cfg: &AppConfig, cx: &App) -> WindowOptions {
    let primary_id = cx.primary_display().map(|d| d.id());
    let descriptors: Vec<DisplayDescriptor> = cx
        .displays()
        .into_iter()
        .map(|d| {
            let b = d.bounds();
            let id = d.id();
            DisplayDescriptor {
                uuid: d.uuid().ok().map(|u| u.to_string()),
                geom: DisplayGeometry {
                    id: Some(id),
                    left: f32::from(b.origin.x),
                    top: f32::from(b.origin.y),
                    width: f32::from(b.size.width),
                    height: f32::from(b.size.height),
                },
                is_primary: Some(id) == primary_id,
            }
        })
        .collect();

    let resolved = resolve_window_placement(cfg, &descriptors);
    let normal_bounds = Bounds::new(
        point(px(resolved.x), px(resolved.y)),
        size(px(resolved.width), px(resolved.height)),
    );
    let window_bounds = match cfg.window_state.trim() {
        "Maximized" => WindowBounds::Maximized(normal_bounds),
        "Fullscreen" => WindowBounds::Fullscreen(normal_bounds),
        _ => WindowBounds::Windowed(normal_bounds),
    };

    WindowOptions {
        window_bounds: Some(window_bounds),
        display_id: resolved.display_id,
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
        titlebar: Some(TitlebarOptions {
            title: Some("AI-HIL Debugger — 嵌入式硬件在环调试系统".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Snapshot the current window's normal (restored) bounds, `Windowed/Maximized/Fullscreen` state,
/// and active monitor UUID into `AppConfig`.
pub fn snapshot_window_into_config(window: &Window, cx: &App, cfg: &mut AppConfig) {
    let wb = window.window_bounds();
    let (b, state_str) = match wb {
        WindowBounds::Windowed(b) => (b, "Windowed"),
        WindowBounds::Maximized(b) => (b, "Maximized"),
        WindowBounds::Fullscreen(b) => (b, "Fullscreen"),
    };
    let w = f32::from(b.size.width);
    let h = f32::from(b.size.height);
    let x = f32::from(b.origin.x);
    let y = f32::from(b.origin.y);

    cfg.window_state = state_str.to_string();
    if x.is_finite() && y.is_finite() {
        cfg.window_x = Some(x);
        cfg.window_y = Some(y);
    }
    if w.is_finite() && h.is_finite() && w >= MIN_WINDOW_WIDTH && h >= MIN_WINDOW_HEIGHT {
        cfg.window_width = w;
        cfg.window_height = h;
    }
    if let Some(disp) = window.display(cx) {
        if let Ok(uuid) = disp.uuid() {
            cfg.window_display_uuid = Some(uuid.to_string());
        }
    }
}
