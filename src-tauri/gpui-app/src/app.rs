use crate::{
    i18n::{loc_text, set_current_locale, tr, Locale},
    tabs::{AppTab, TabCategory},
    theme::{
        apply_full_theme_and_typography, parse_hex_color_u32, resolve_custom_theme_palette,
        serial_rx_color_label, AppearanceMode, SemanticColors, ThemePreset,
        SERIAL_RX_COLOR_PRESETS,
    },
    typography::{
        apply_typography_and_scale, register_bundled_fonts, rem_px, snapshot_window_into_config,
        step_ui_scale, FontCatalog, UI_SCALE_PRESETS,
    },
    views::{
        AiCopilotView, BleRfHciConsoleView, FirmwareMergerView, FirmwareResourceAnalyzerView,
        HardFaultInspectorView, HilTestSequencerView, LcdScreenMirrorView, McuProfilerView,
        MemoryInspectorView, PyocdFlasherView, RTOSTracerView, RadixCalculatorView,
        SerialTerminalView, SvdRegisterInspectorView, WaveformPlotterView,
    },
};
use gpui::{
    actions, div, img, prelude::*, px, relative, rgb, App, Context, Entity, ExternalPaths,
    FocusHandle, Focusable, Global, Hsla, KeyBinding, KeyDownEvent, MouseButton, MouseMoveEvent,
    MouseUpEvent, SharedString, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{SearchableVec, Select, SelectEvent, SelectState},
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _,
    StyledExt as _,
};
use hil_desktop_core::{
    AppConfig, BackendEvent, CustomThemeEntry, DebugBackendMode, DesktopBackend, ToastLevel,
    WorkspaceProfile,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

actions!(app, [ZoomIn, ZoomOut, ZoomReset]);

struct AppKeysBound;
impl Global for AppKeysBound {}

/// Register global UI Zoom shortcuts (`Ctrl+=`, `Ctrl++`, `Ctrl+-`, `Ctrl+0`) once per `gpui::App`.
pub fn init_app_keys(cx: &mut App) {
    if cx.has_global::<AppKeysBound>() {
        return;
    }
    cx.set_global(AppKeysBound);
    cx.bind_keys([
        KeyBinding::new("ctrl-=", ZoomIn, None),
        KeyBinding::new("ctrl-+", ZoomIn, None),
        KeyBinding::new("ctrl--", ZoomOut, None),
        KeyBinding::new("ctrl-0", ZoomReset, None),
    ]);
}

const BOARD_MCU_PRESETS: &[&str] = &[
    "ing9188xx",
    "ing9168xx",
    "ing20xx",
    "ing926xx",
    "stm32f4xx",
    "stm32g4xx",
    "nrf52840",
];
const BOARD_SWD_CLOCKS_KHZ: &[u32] = &[1000, 2000, 4000, 8000];

#[derive(Debug, Clone)]
struct ToastItem {
    id: u64,
    level: ToastLevel,
    message: String,
    created_at: Instant,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
enum WinUpdateState {
    Idle,
    Checking,
    UpToDate {
        latest_tag: String,
    },
    Available {
        manifest: crate::updater::UpdateManifest,
        install_kind: crate::updater::InstallKind,
        asset: Option<crate::updater::UpdateAsset>,
    },
    Downloading {
        manifest: crate::updater::UpdateManifest,
        asset: crate::updater::UpdateAsset,
        progress: crate::updater::DownloadProgress,
    },
    ReadyToInstall {
        manifest: crate::updater::UpdateManifest,
        verified: crate::updater::VerifiedDownload,
    },
    Error(String),
}

pub struct MainApp {
    pub backend: DesktopBackend,
    pub current_tab: AppTab,
    pub theme_preset: ThemePreset,
    pub custom_theme_id: Option<String>,
    pub custom_themes: Vec<CustomThemeEntry>,
    pub appearance_mode: AppearanceMode,
    pub custom_accent_hex: Option<u32>,
    pub serial_rx_color_hex: Option<u32>,
    pub locale: Locale,
    pub ui_scale_percent: u16,
    pub mono_font_size_px: f32,
    pub ui_font_family: String,
    pub mono_font_family: String,
    pub font_size_px: u8,
    pub force_dark_terminal: bool,
    pub auto_connect_on_startup: bool,
    pub last_system_dpi_scale: f32,
    pub show_settings: bool,
    pub show_quick_nav: bool,
    settings_w: f32,
    settings_h: f32,
    is_resizing_settings: bool,
    last_exclusive_op: Option<String>,
    pub rss_mb: f64,
    pub trim_notice: Option<String>,
    skill_install_status: Option<String>,
    skill_installing: bool,
    #[cfg(target_os = "windows")]
    win_install_kind: crate::updater::InstallKind,
    #[cfg(target_os = "windows")]
    win_update_state: WinUpdateState,
    #[cfg(target_os = "windows")]
    win_update_cancel: Arc<AtomicBool>,
    #[cfg(target_os = "windows")]
    win_update_progress_shared: Arc<Mutex<Option<crate::updater::DownloadProgress>>>,
    #[cfg(target_os = "windows")]
    silent_update_check: bool,
    #[cfg(target_os = "windows")]
    update_mirror_input: Entity<InputState>,
    font_catalog: FontCatalog,
    hdr_mcu_select: Entity<SelectState<Vec<String>>>,
    hdr_swd_clk_select: Entity<SelectState<Vec<String>>>,
    hdr_theme_select: Entity<SelectState<Vec<String>>>,
    hdr_locale_select: Entity<SelectState<Vec<String>>>,
    ui_font_select: Entity<SelectState<SearchableVec<SharedString>>>,
    mono_font_select: Entity<SelectState<SearchableVec<SharedString>>>,
    accent_hex_input: Entity<InputState>,
    rx_color_hex_input: Entity<InputState>,
    ai_base_url_input: Entity<InputState>,
    ai_model_input: Entity<InputState>,
    ai_key_input: Entity<InputState>,
    nav_search_input: Entity<InputState>,
    focus_handle: FocusHandle,
    toasts: Arc<Mutex<Vec<ToastItem>>>,
    toast_dirty: Arc<AtomicBool>,
    state_dirty: Arc<AtomicBool>,
    last_seen_cfg_rev: u64,
    _event_sub_id: u64,
    _subscriptions: Vec<Subscription>,

    // All 15 modular GPUI workspace entities
    pub terminal: Entity<SerialTerminalView>,
    pub plotter: Entity<WaveformPlotterView>,
    pub ble_rf: Entity<BleRfHciConsoleView>,
    pub flasher: Entity<PyocdFlasherView>,
    pub merger: Entity<FirmwareMergerView>,
    pub analyzer: Entity<FirmwareResourceAnalyzerView>,
    pub svd: Entity<SvdRegisterInspectorView>,
    pub rtos: Entity<RTOSTracerView>,
    pub lcd: Entity<LcdScreenMirrorView>,
    pub hardfault: Entity<HardFaultInspectorView>,
    pub memory: Entity<MemoryInspectorView>,
    pub profiler: Entity<McuProfilerView>,
    pub sequencer: Entity<HilTestSequencerView>,
    pub calculator: Entity<RadixCalculatorView>,
    pub ai: Entity<AiCopilotView>,
}

impl Drop for MainApp {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._event_sub_id);
    }
}

impl Focusable for MainApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MainApp {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        register_bundled_fonts(cx);
        init_app_keys(cx);

        let cfg = backend.config.get();
        let last_seen_cfg_rev = backend.config.revision();
        let locale = Locale::from_id(&cfg.locale_id);
        set_current_locale(locale);

        let ui_scale_percent = cfg.clamped_ui_scale_percent();
        let mono_font_size_px = cfg.clamped_mono_font_size_px();
        let ui_font_family = if cfg.ui_font_family.trim().is_empty() {
            ".SystemUIFont".to_string()
        } else {
            cfg.ui_font_family.trim().to_string()
        };
        let mono_font_family = if cfg.mono_font_family.trim().is_empty() {
            "JetBrains Mono".to_string()
        } else {
            cfg.mono_font_family.trim().to_string()
        };
        let appearance_mode = AppearanceMode::from_id(&cfg.appearance_mode);
        let custom_accent_hex = cfg.custom_accent_hex;
        let serial_rx_color_hex = cfg.serial_rx_color_hex;
        let force_dark_terminal = cfg.force_dark_terminal;
        let auto_connect_on_startup = cfg.auto_connect_on_startup;
        let initial_tab = AppTab::from_id(&cfg.last_tab);

        backend.debug_probe.set_mode(cfg.debug_backend);
        let custom_themes = backend.config.load_custom_themes_dir();
        let (theme_preset, custom_theme_id) =
            apply_full_theme_and_typography(&cfg, &custom_themes, Some(window), cx);

        let font_catalog = FontCatalog::discover(cx, &ui_font_family, &mono_font_family);
        let ui_font_ix = font_catalog
            .ui_fonts
            .iter()
            .position(|f| f.as_ref().eq_ignore_ascii_case(&ui_font_family))
            .map(|r| IndexPath::default().row(r));
        let mono_font_ix = font_catalog
            .mono_fonts
            .iter()
            .position(|f| f.as_ref().eq_ignore_ascii_case(&mono_font_family))
            .map(|r| IndexPath::default().row(r));

        let ui_fonts_vec = font_catalog.ui_fonts.clone();
        let ui_font_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(ui_fonts_vec), ui_font_ix, window, cx)
                .searchable(true)
        });
        let mono_fonts_vec = font_catalog.mono_fonts.clone();
        let mono_font_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(mono_fonts_vec), mono_font_ix, window, cx)
                .searchable(true)
        });

        let init_accent_str = custom_accent_hex
            .map(|h| format!("#{:06X}", h & 0x00FF_FFFF))
            .unwrap_or_default();
        let accent_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#10B981 (自定义主强调色 HEX)");
            if !init_accent_str.is_empty() {
                st.set_value(init_accent_str, window, cx);
            }
            st
        });

        let init_rx_color_str = serial_rx_color_hex
            .map(|h| format!("#{:06X}", h & 0x00FF_FFFF))
            .unwrap_or_default();
        let rx_color_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#22C55E (自定义 RX 颜色 HEX)");
            if !init_rx_color_str.is_empty() {
                st.set_value(init_rx_color_str, window, cx);
            }
            st
        });

        let init_ai_url = cfg.ai_api_base_url.clone();
        let ai_base_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("OpenAI 兼容 Base URL (例如 https://api.openai.com/v1)");
            if !init_ai_url.is_empty() {
                st.set_value(init_ai_url, window, cx);
            }
            st
        });

        let init_ai_model = cfg.ai_api_model.clone();
        let ai_model_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("模型名称 (例如 gpt-4o-mini / deepseek-chat)");
            if !init_ai_model.is_empty() {
                st.set_value(init_ai_model, window, cx);
            }
            st
        });

        let init_ai_key = cfg.ai_api_key.clone();
        let ai_key_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("API Key (仅保存在本机，导出 .hilproj.json 时自动剥离)");
            st.set_masked(true, window, cx);
            if !init_ai_key.is_empty() {
                st.set_value(init_ai_key, window, cx);
            }
            st
        });

        #[cfg(target_os = "windows")]
        let (win_install_kind, silent_update_check, update_mirror_input) = {
            let kind = crate::updater::detect_install_kind();
            let silent = cfg.silent_update_check;
            let init_mirror = cfg.update_mirror_url.clone();
            let mirror_input = cx.new(|cx| {
                let mut st = InputState::new(window, cx).placeholder(
                    "可选 GitHub 镜像前缀 (如 https://ghfast.top/，留空直连 GitHub)",
                );
                if !init_mirror.is_empty() {
                    st.set_value(init_mirror, window, cx);
                }
                st
            });
            (kind, silent, mirror_input)
        };

        let metrics = backend.collect_metrics();
        let ws_init = backend.workspace.snapshot();
        let mcu_items: Vec<String> = BOARD_MCU_PRESETS.iter().map(|s| (*s).to_string()).collect();
        let mcu_row = BOARD_MCU_PRESETS
            .iter()
            .position(|m| m.eq_ignore_ascii_case(&ws_init.target_mcu))
            .unwrap_or(0);
        let hdr_mcu_select = cx.new(|cx| {
            SelectState::new(mcu_items, Some(IndexPath::default().row(mcu_row)), window, cx)
        });
        let swd_clk_items: Vec<String> = BOARD_SWD_CLOCKS_KHZ
            .iter()
            .map(|c| format!("SWD {}MHz", c / 1000))
            .collect();
        let swd_clk_row = BOARD_SWD_CLOCKS_KHZ
            .iter()
            .position(|&c| c == ws_init.swd_clock_khz)
            .unwrap_or(2);
        let hdr_swd_clk_select = cx.new(|cx| {
            SelectState::new(
                swd_clk_items,
                Some(IndexPath::default().row(swd_clk_row)),
                window,
                cx,
            )
        });
        let theme_items: Vec<String> = ThemePreset::ALL
            .iter()
            .map(|p| p.palette().name.to_string())
            .collect();
        let theme_row = ThemePreset::ALL
            .iter()
            .position(|&p| p == theme_preset)
            .unwrap_or(0);
        let hdr_theme_select = cx.new(|cx| {
            SelectState::new(
                theme_items,
                Some(IndexPath::default().row(theme_row)),
                window,
                cx,
            )
        });
        let locale_items: Vec<String> = [Locale::ZhCn, Locale::ZhTw, Locale::En]
            .iter()
            .map(|l| l.label().to_string())
            .collect();
        let locale_row = match locale {
            Locale::ZhCn => 0,
            Locale::ZhTw => 1,
            Locale::En => 2,
        };
        let hdr_locale_select = cx.new(|cx| {
            SelectState::new(
                locale_items,
                Some(IndexPath::default().row(locale_row)),
                window,
                cx,
            )
        });
        let nav_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索模块名称或功能 (回车直达)...")
        });

        // Global EventBus subscription (Toasts + WorkspaceChanged + ConfigChanged)
        let toasts: Arc<Mutex<Vec<ToastItem>>> = Arc::new(Mutex::new(Vec::new()));
        let toast_dirty = Arc::new(AtomicBool::new(false));
        let state_dirty = Arc::new(AtomicBool::new(false));
        let toast_id_seq = Arc::new(AtomicU64::new(1));
        let toasts_ref = Arc::clone(&toasts);
        let toast_dirty_ref = Arc::clone(&toast_dirty);
        let state_dirty_ref = Arc::clone(&state_dirty);
        let event_sub_id = backend.events.subscribe(move |ev| match ev {
            BackendEvent::Toast { level, message } => {
                let mut list = toasts_ref.lock().unwrap();
                let id = toast_id_seq.fetch_add(1, Ordering::Relaxed);
                list.push(ToastItem {
                    id,
                    level: *level,
                    message: message.clone(),
                    created_at: Instant::now(),
                });
                if list.len() > 4 {
                    list.remove(0);
                }
                toast_dirty_ref.store(true, Ordering::Release);
            }
            BackendEvent::WorkspaceChanged | BackendEvent::ConfigChanged { .. } => {
                state_dirty_ref.store(true, Ordering::Release);
            }
            _ => {}
        });

        let mut subscriptions = Vec::with_capacity(12);

        subscriptions.push(cx.subscribe_in(
            &hdr_mcu_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.backend.workspace.set_target_mcu(chosen);
                    this.backend.notify_info(format!(
                        "共享目标芯片已切换为 {} (Flash 基址 0x{:08X})",
                        chosen,
                        this.backend.workspace.default_flash_base()
                    ));
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &hdr_swd_clk_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    let khz = chosen
                        .trim_start_matches("SWD")
                        .trim()
                        .trim_end_matches("MHz")
                        .trim()
                        .parse::<u32>()
                        .map(|m| m * 1000)
                        .unwrap_or(4000);
                    this.backend.workspace.set_swd_clock_khz(khz);
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &hdr_theme_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(&preset) = ThemePreset::ALL
                        .iter()
                        .find(|p| p.palette().name == chosen.as_str())
                    {
                        this.set_theme(preset, window, cx);
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &hdr_locale_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    let loc = match chosen.as_str() {
                        s if s == Locale::ZhTw.label() => Locale::ZhTw,
                        s if s == Locale::En.label() => Locale::En,
                        _ => Locale::ZhCn,
                    };
                    this.set_locale(loc, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &nav_search_input,
            window,
            |this, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let q = input.read(cx).value().to_lowercase();
                    if let Some(first) = AppTab::ALL.iter().copied().find(|t| {
                        q.is_empty()
                            || tr(this.locale, t.title_key()).to_lowercase().contains(&q)
                            || tr(this.locale, t.desc_key()).to_lowercase().contains(&q)
                    }) {
                        this.select_tab(first, cx);
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &ui_font_select,
            window,
            |this, _sel, ev: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(family)) = ev {
                    this.set_ui_font_family(family.to_string(), Some(window), cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &mono_font_select,
            window,
            |this, _sel, ev: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(family)) = ev {
                    this.set_mono_font_family(family.to_string(), Some(window), cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &accent_hex_input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let raw = input.read(cx).value().to_string();
                    this.apply_custom_accent_input(&raw, window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &rx_color_hex_input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let raw = input.read(cx).value().to_string();
                    this.apply_serial_rx_color_input(&raw, window, cx);
                }
            },
        ));

        // Event-driven WindowBounds memory (move, resize, maximize, fullscreen, monitor UUID)
        subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| {
            if cfg!(test) {
                return;
            }
            this.last_system_dpi_scale = window.scale_factor();
            let updated = this.backend.config.update(|cfg| {
                snapshot_window_into_config(window, cx, cfg);
            });
            let _ = updated;
            this.last_seen_cfg_rev = this.backend.config.revision();
        }));

        // Live OS Dark/Light appearance follower when `appearance_mode == Auto`
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.appearance_mode == AppearanceMode::Auto {
                let cfg = this.backend.config.get();
                let (preset, custom_id) = apply_full_theme_and_typography(
                    &cfg,
                    &this.custom_themes,
                    Some(window),
                    cx,
                );
                this.theme_preset = preset;
                this.custom_theme_id = custom_id;
                this.notify_all_views(cx);
                cx.notify();
            }
        }));

        // Reliable synchronous disk flush on window close & app quit
        if !cfg!(test) {
            let backend_on_close = backend.clone();
            window.on_window_should_close(cx, move |window, cx| {
                backend_on_close.config.update(|cfg| {
                    snapshot_window_into_config(window, cx, cfg);
                });
                let _ = backend_on_close.config.flush_sync();
                true
            });
        }

        subscriptions.push(cx.on_app_quit(|this, _cx| {
            let backend = this.backend.clone();
            async move {
                if !cfg!(test) {
                    let _ = backend.config.flush_sync();
                }
            }
        }));

        let terminal = cx.new(|cx| SerialTerminalView::new(backend.clone(), locale, window, cx));
        let plotter = cx.new(|cx| WaveformPlotterView::new(backend.clone(), locale, window, cx));
        plotter.update(cx, |p, _| {
            p.set_visible(initial_tab == AppTab::Plotter);
        });
        let ble_rf = cx.new(|cx| BleRfHciConsoleView::new(backend.clone(), window, cx));
        let flasher = cx.new(|cx| PyocdFlasherView::new(backend.clone(), window, cx));
        let merger = cx.new(|cx| FirmwareMergerView::new(backend.clone(), window, cx));
        let analyzer = cx.new(|_| FirmwareResourceAnalyzerView::new(backend.clone()));
        let svd = cx.new(|cx| SvdRegisterInspectorView::new(backend.clone(), window, cx));
        let rtos = cx.new(|_| RTOSTracerView::new(backend.clone()));
        let lcd = cx.new(|cx| LcdScreenMirrorView::new(backend.clone(), window, cx));
        let hardfault = cx.new(|_| HardFaultInspectorView::new(backend.clone()));
        let memory = cx.new(|cx| MemoryInspectorView::new(backend.clone(), window, cx));
        let profiler = cx.new(|cx| McuProfilerView::new(backend.clone(), window, cx));
        let sequencer = cx.new(|cx| HilTestSequencerView::new(backend.clone(), window, cx));
        let calculator = cx.new(|cx| RadixCalculatorView::new(window, cx));
        let ai = cx.new(|cx| AiCopilotView::new(backend.clone(), window, cx));

        let last_system_dpi_scale = window.scale_factor();

        // Lightweight toast expiry + RAM refresh + cross-view config sync loop
        cx.spawn(async move |this, cx| {
            let mut ticks: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                ticks = ticks.wrapping_add(1);
                let ok = this
                    .update(cx, |app, cx| {
                        let mut changed = app.toast_dirty.swap(false, Ordering::AcqRel);
                        if app.state_dirty.swap(false, Ordering::AcqRel) {
                            let rev = app.backend.config.revision();
                            if rev != app.last_seen_cfg_rev {
                                app.last_seen_cfg_rev = rev;
                                let snap = app.backend.config.get();
                                app.force_dark_terminal = snap.force_dark_terminal;
                                app.serial_rx_color_hex = snap.serial_rx_color_hex;
                                app.auto_connect_on_startup = snap.auto_connect_on_startup;
                            }
                            changed = true;
                        }
                        {
                            let mut list = app.toasts.lock().unwrap();
                            let before = list.len();
                            list.retain(|t| t.created_at.elapsed() < Duration::from_millis(3400));
                            if list.len() != before {
                                changed = true;
                            }
                        }
                        let cur_exclusive = app.backend.debug_probe.active_exclusive_operation();
                        if cur_exclusive != app.last_exclusive_op {
                            app.last_exclusive_op = cur_exclusive;
                            changed = true;
                        }
                        if ticks % 42 == 0 {
                            app.rss_mb = app.backend.collect_metrics().total_rss_mb;
                            app.trim_notice = None;
                            changed = true;
                        }
                        #[cfg(target_os = "windows")]
                        {
                            if let Some(prog) = app.win_update_progress_shared.lock().unwrap().take()
                            {
                                if let WinUpdateState::Downloading { progress, .. } =
                                    &mut app.win_update_state
                                {
                                    *progress = prog;
                                    changed = true;
                                }
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        #[cfg(target_os = "windows")]
        if !cfg!(test) {
            // Clean stale temp update downloads in background
            std::thread::spawn(|| {
                crate::updater::cleanup_stale_update_cache();
            });
            // Optional silent update check 4 seconds after startup (Windows only)
            if silent_update_check {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(4))
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        if app.silent_update_check && matches!(app.win_update_state, WinUpdateState::Idle)
                        {
                            app.start_windows_update_check(true, cx);
                        }
                    });
                })
                .detach();
            }
        }

        Self {
            backend,
            current_tab: initial_tab,
            theme_preset,
            custom_theme_id,
            custom_themes,
            appearance_mode,
            custom_accent_hex,
            serial_rx_color_hex,
            locale,
            ui_scale_percent,
            mono_font_size_px,
            ui_font_family,
            mono_font_family,
            font_size_px: mono_font_size_px.round() as u8,
            force_dark_terminal,
            auto_connect_on_startup,
            last_system_dpi_scale,
            show_settings: false,
            show_quick_nav: false,
            settings_w: 780.0,
            settings_h: 680.0,
            is_resizing_settings: false,
            last_exclusive_op: None,
            rss_mb: metrics.total_rss_mb,
            trim_notice: None,
            skill_install_status: None,
            skill_installing: false,
            #[cfg(target_os = "windows")]
            win_install_kind,
            #[cfg(target_os = "windows")]
            win_update_state: WinUpdateState::Idle,
            #[cfg(target_os = "windows")]
            win_update_cancel: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "windows")]
            win_update_progress_shared: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "windows")]
            silent_update_check,
            #[cfg(target_os = "windows")]
            update_mirror_input,
            font_catalog,
            hdr_mcu_select,
            hdr_swd_clk_select,
            hdr_theme_select,
            hdr_locale_select,
            ui_font_select,
            mono_font_select,
            accent_hex_input,
            rx_color_hex_input,
            ai_base_url_input,
            ai_model_input,
            ai_key_input,
            nav_search_input,
            focus_handle: cx.focus_handle(),
            toasts,
            toast_dirty,
            state_dirty,
            last_seen_cfg_rev,
            _event_sub_id: event_sub_id,
            _subscriptions: subscriptions,
            terminal,
            plotter,
            ble_rf,
            flasher,
            merger,
            analyzer,
            svd,
            rtos,
            lcd,
            hardfault,
            memory,
            profiler,
            sequencer,
            calculator,
            ai,
        }
    }

    fn notify_all_views(&mut self, cx: &mut Context<Self>) {
        self.terminal.update(cx, |_, cx| cx.notify());
        self.plotter.update(cx, |_, cx| cx.notify());
        self.ble_rf.update(cx, |_, cx| cx.notify());
        self.flasher.update(cx, |_, cx| cx.notify());
        self.merger.update(cx, |_, cx| cx.notify());
        self.analyzer.update(cx, |_, cx| cx.notify());
        self.svd.update(cx, |_, cx| cx.notify());
        self.rtos.update(cx, |_, cx| cx.notify());
        self.lcd.update(cx, |_, cx| cx.notify());
        self.hardfault.update(cx, |_, cx| cx.notify());
        self.memory.update(cx, |_, cx| cx.notify());
        self.profiler.update(cx, |_, cx| cx.notify());
        self.sequencer.update(cx, |_, cx| cx.notify());
        self.calculator.update(cx, |_, cx| cx.notify());
        self.ai.update(cx, |_, cx| cx.notify());
    }

    fn reload_views_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        self.terminal.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        self.flasher.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        self.memory.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn select_tab(&mut self, tab: AppTab, cx: &mut Context<Self>) {
        self.current_tab = tab;
        self.show_quick_nav = false;
        let tab_id = tab.as_id().to_string();
        self.backend.config.update(|cfg| {
            cfg.last_tab = tab_id;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        self.plotter.update(cx, |p, cx| {
            p.set_visible(tab == AppTab::Plotter);
            cx.notify();
        });
        cx.notify();
    }

    pub fn set_theme(&mut self, preset: ThemePreset, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_preset = preset;
        self.custom_theme_id = None;
        if self.appearance_mode != AppearanceMode::Auto {
            self.appearance_mode = if preset.palette().is_dark {
                AppearanceMode::Dark
            } else {
                AppearanceMode::Light
            };
        }
        let mode_id = self.appearance_mode.as_id().to_string();
        let cfg = self.backend.config.update(|cfg| {
            cfg.theme_id = preset.as_id().to_string();
            cfg.appearance_mode = mode_id;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        let (resolved_preset, custom_id) =
            apply_full_theme_and_typography(&cfg, &self.custom_themes, Some(window), cx);
        self.theme_preset = resolved_preset;
        self.custom_theme_id = custom_id;
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_custom_theme(
        &mut self,
        theme_id: String,
        is_dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance_mode = if is_dark {
            AppearanceMode::Dark
        } else {
            AppearanceMode::Light
        };
        let mode_id = self.appearance_mode.as_id().to_string();
        let cfg = self.backend.config.update(|cfg| {
            cfg.theme_id = theme_id.clone();
            cfg.appearance_mode = mode_id;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        let (resolved_preset, custom_id) =
            apply_full_theme_and_typography(&cfg, &self.custom_themes, Some(window), cx);
        self.theme_preset = resolved_preset;
        self.custom_theme_id = custom_id;
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_appearance_mode(
        &mut self,
        mode: AppearanceMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance_mode = mode;
        let want_dark = mode.resolve_is_dark(Some(window), cx);
        if mode != AppearanceMode::Auto {
            let cur_is_dark = self.is_active_theme_dark(cx);
            if cur_is_dark != want_dark {
                self.custom_theme_id = None;
                self.theme_preset = if want_dark {
                    ThemePreset::DarkSlate
                } else {
                    ThemePreset::LightWhite
                };
            }
        }
        let target_theme_id = self
            .custom_theme_id
            .clone()
            .unwrap_or_else(|| self.theme_preset.as_id().to_string());
        let cfg = self.backend.config.update(|cfg| {
            cfg.appearance_mode = mode.as_id().to_string();
            cfg.theme_id = target_theme_id;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        let (resolved_preset, custom_id) =
            apply_full_theme_and_typography(&cfg, &self.custom_themes, Some(window), cx);
        self.theme_preset = resolved_preset;
        self.custom_theme_id = custom_id;
        self.notify_all_views(cx);
        cx.notify();
    }

    fn apply_custom_accent_input(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.set_custom_accent(None, window, cx);
            self.backend.notify_info("已恢复主题默认主强调色");
            return;
        }
        match parse_hex_color_u32(trimmed) {
            Some(hex) => {
                self.set_custom_accent(Some(hex), window, cx);
                self.accent_hex_input.update(cx, |inp, cx| {
                    inp.set_value(format!("#{:06X}", hex), window, cx);
                });
                self.backend
                    .notify_success(format!("已应用自定义主强调色 #{:06X}", hex));
            }
            None => {
                self.backend
                    .notify_warn("请输入 6 位十六进制颜色码，例如 #10B981 或 #38BDF8");
            }
        }
    }

    pub fn set_custom_accent(
        &mut self,
        accent_hex: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.custom_accent_hex = accent_hex;
        let cfg = self.backend.config.update(|cfg| {
            cfg.custom_accent_hex = accent_hex;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        let (preset, custom_id) =
            apply_full_theme_and_typography(&cfg, &self.custom_themes, Some(window), cx);
        self.theme_preset = preset;
        self.custom_theme_id = custom_id;
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_serial_rx_color(
        &mut self,
        color_hex: Option<u32>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let norm = color_hex.map(|h| h & 0x00FF_FFFF);
        self.serial_rx_color_hex = norm;
        if let Some(w) = window {
            let txt = norm.map(|h| format!("#{:06X}", h)).unwrap_or_default();
            self.rx_color_hex_input.update(cx, |inp, cx| {
                inp.set_value(txt, w, cx);
            });
        }
        let cfg = self.backend.config.update(|cfg| {
            cfg.serial_rx_color_hex = norm;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        self.reload_views_from_config(&cfg, cx);
        self.backend.notify_info(format!(
            "串口终端文本颜色已切换为: {}",
            serial_rx_color_label(norm)
        ));
    }

    pub fn apply_serial_rx_color_input(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.set_serial_rx_color(None, Some(window), cx);
            return;
        }
        match parse_hex_color_u32(trimmed) {
            Some(hex) => {
                self.set_serial_rx_color(Some(hex), Some(window), cx);
            }
            None => {
                self.backend
                    .notify_warn("请输入 6 位十六进制颜色码，例如 #22C55E 或 #4ADE80");
            }
        }
    }

    pub fn set_ui_scale_percent(&mut self, scale_pct: u16, cx: &mut Context<Self>) {
        let clamped = scale_pct.clamp(80, 200);
        self.ui_scale_percent = clamped;
        let cfg = self.backend.config.update(|cfg| {
            cfg.ui_scale_percent = clamped;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        apply_typography_and_scale(&cfg, cx);
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let next = step_ui_scale(self.ui_scale_percent, 10);
        self.set_ui_scale_percent(next, cx);
        self.backend
            .notify_info(format!("界面缩放: {}% (Ctrl+0 重置 100%)", next));
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let next = step_ui_scale(self.ui_scale_percent, -10);
        self.set_ui_scale_percent(next, cx);
        self.backend
            .notify_info(format!("界面缩放: {}% (Ctrl+0 重置 100%)", next));
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        self.set_ui_scale_percent(100, cx);
        self.backend.notify_info("界面缩放已重置为 100%");
    }

    fn on_action_zoom_in(&mut self, _: &ZoomIn, _window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_in(cx);
    }

    fn on_action_zoom_out(&mut self, _: &ZoomOut, _window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_out(cx);
    }

    fn on_action_zoom_reset(
        &mut self,
        _: &ZoomReset,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.zoom_reset(cx);
    }

    pub fn set_mono_font_size_px(&mut self, size_px: f32, cx: &mut Context<Self>) {
        let clamped = (size_px * 2.0).round() / 2.0;
        let clamped = clamped.clamp(10.0, 24.0);
        self.mono_font_size_px = clamped;
        self.font_size_px = clamped.round() as u8;
        let cfg = self.backend.config.update(|cfg| {
            cfg.mono_font_size_px = clamped;
            cfg.font_size_px = clamped.round().clamp(11.0, 18.0) as u8;
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        apply_typography_and_scale(&cfg, cx);
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_font_size(&mut self, size_px: u8, cx: &mut Context<Self>) {
        self.set_mono_font_size_px(size_px as f32, cx);
    }

    pub fn set_ui_font_family(
        &mut self,
        family: String,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = family.trim();
        let next = if trimmed.is_empty() {
            ".SystemUIFont".to_string()
        } else {
            trimmed.to_string()
        };
        self.ui_font_family = next.clone();
        let cfg = self.backend.config.update(|cfg| {
            cfg.ui_font_family = next.clone();
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        apply_typography_and_scale(&cfg, cx);
        if let Some(w) = window {
            w.refresh();
        }
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_mono_font_family(
        &mut self,
        family: String,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = family.trim();
        let next = if trimmed.is_empty() {
            "JetBrains Mono".to_string()
        } else {
            trimmed.to_string()
        };
        self.mono_font_family = next.clone();
        let cfg = self.backend.config.update(|cfg| {
            cfg.mono_font_family = next.clone();
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        apply_typography_and_scale(&cfg, cx);
        if let Some(w) = window {
            w.refresh();
        }
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        self.locale = locale;
        set_current_locale(locale);
        self.backend.config.update(|cfg| {
            cfg.locale_id = locale.as_id().to_string();
        });
        self.last_seen_cfg_rev = self.backend.config.revision();
        self.terminal.update(cx, |v, cx| {
            v.set_locale(locale, cx);
            cx.notify();
        });
        self.plotter.update(cx, |v, cx| {
            v.set_locale(locale);
            cx.notify();
        });
        self.notify_all_views(cx);
        cx.notify();
    }

    pub fn refresh_metrics(&mut self, cx: &mut Context<Self>) {
        self.rss_mb = self.backend.collect_metrics().total_rss_mb;
        self.trim_notice = Some("已刷新".into());
        cx.notify();
    }

    #[cfg(target_os = "windows")]
    fn start_windows_update_check(&mut self, silent: bool, cx: &mut Context<Self>) {
        if matches!(
            self.win_update_state,
            WinUpdateState::Checking | WinUpdateState::Downloading { .. }
        ) {
            return;
        }
        let mirror = self.update_mirror_input.read(cx).value().trim().to_string();
        if !silent {
            self.win_update_state = WinUpdateState::Checking;
            cx.notify();
        }
        let backend = self.backend.clone();
        let ignored_ver = backend.config.get().ignored_update_version.clone();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::updater::check_for_updates(&mirror) })
                .await;
            let _ = view.update(cx, |app, cx| {
                match res {
                    Ok(crate::updater::UpdateCheckOutcome::UpToDate { latest_tag, .. }) => {
                        if !silent {
                            app.win_update_state = WinUpdateState::UpToDate {
                                latest_tag: latest_tag.clone(),
                            };
                            backend.notify_success(format!("当前已是最新版本 ({latest_tag})"));
                        }
                    }
                    Ok(crate::updater::UpdateCheckOutcome::Available {
                        manifest,
                        install_kind,
                        asset,
                        ..
                    }) => {
                        let is_ignored =
                            silent && ignored_ver.eq_ignore_ascii_case(&manifest.version);
                        if !is_ignored {
                            let tag = manifest.tag.clone();
                            app.win_update_state = WinUpdateState::Available {
                                manifest,
                                install_kind,
                                asset,
                            };
                            backend.notify_info(format!(
                                "发现 Windows 新版本 {tag}，可在「设置 → 版本与自动更新」一键下载更新"
                            ));
                        }
                    }
                    Err(err) => {
                        if !silent {
                            app.win_update_state = WinUpdateState::Error(err.clone());
                            backend.notify_warn(err);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(target_os = "windows")]
    fn start_windows_update_download(&mut self, cx: &mut Context<Self>) {
        let (manifest, install_kind, asset) = match &self.win_update_state {
            WinUpdateState::Available {
                manifest,
                install_kind,
                asset: Some(asset),
            } => (manifest.clone(), *install_kind, asset.clone()),
            _ => return,
        };
        let mirror = self.update_mirror_input.read(cx).value().trim().to_string();
        self.win_update_cancel.store(false, Ordering::Release);
        *self.win_update_progress_shared.lock().unwrap() = None;
        self.win_update_state = WinUpdateState::Downloading {
            manifest: manifest.clone(),
            asset: asset.clone(),
            progress: crate::updater::DownloadProgress {
                downloaded_bytes: 0,
                total_bytes: asset.size,
                bytes_per_sec: 0.0,
            },
        };
        cx.notify();

        let cancel_flag = Arc::clone(&self.win_update_cancel);
        let prog_shared = Arc::clone(&self.win_update_progress_shared);
        let backend = self.backend.clone();
        let ver = manifest.version.clone();
        let asset_clone = asset.clone();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    crate::updater::download_and_verify_asset(
                        &ver,
                        install_kind,
                        &asset_clone,
                        &mirror,
                        &cancel_flag,
                        move |p| {
                            if let Ok(mut guard) = prog_shared.lock() {
                                *guard = Some(p);
                            }
                        },
                    )
                })
                .await;
            let _ = view.update(cx, |app, cx| {
                match res {
                    Ok(verified) => {
                        let tag = manifest.tag.clone();
                        app.win_update_state = WinUpdateState::ReadyToInstall {
                            manifest,
                            verified,
                        };
                        backend.notify_success(format!(
                            "更新包 {tag} 下载并 SHA-256 校验通过，点击「立即退出并安装更新」即可升级"
                        ));
                    }
                    Err(err) => {
                        if err == "已取消下载" {
                            app.win_update_state = WinUpdateState::Available {
                                manifest,
                                install_kind,
                                asset: Some(asset),
                            };
                            backend.notify_info("已取消更新包下载");
                        } else {
                            app.win_update_state = WinUpdateState::Error(err.clone());
                            backend.notify_warn(err);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(target_os = "windows")]
    fn install_windows_verified_update(&mut self, cx: &mut Context<Self>) {
        let verified = match &self.win_update_state {
            WinUpdateState::ReadyToInstall { verified, .. } => verified.clone(),
            _ => return,
        };
        // Flush config, close serial/SWD connections, and terminate sidecar daemons so no EXE is locked.
        self.backend.shutdown();
        match crate::updater::launch_verified_update(&verified) {
            Ok(()) => {
                cx.quit();
            }
            Err(err) => {
                self.win_update_state = WinUpdateState::Error(err.clone());
                self.backend.notify_warn(err);
                cx.notify();
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn render_header_update_badge(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let sem = SemanticColors::for_theme(cx.theme().mode.is_dark());
        let label = match &self.win_update_state {
            WinUpdateState::Available { manifest, .. } => format!("↑ {}", manifest.tag),
            WinUpdateState::Downloading { progress, .. } => {
                format!("↓ {:.0}%", progress.fraction() * 100.0)
            }
            WinUpdateState::ReadyToInstall { manifest, .. } => {
                format!("安装 {}", manifest.tag)
            }
            _ => return None,
        };
        Some(
            div()
                .id("hdr-win-update-badge")
                .px_2()
                .py_0p5()
                .rounded_md()
                .cursor_pointer()
                .bg(sem.success.opacity(0.16))
                .border_1()
                .border_color(sem.success.opacity(0.5))
                .hover(|s| s.bg(sem.success.opacity(0.26)))
                .text_size(rem_px(11.))
                .font_semibold()
                .text_color(sem.success)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_settings = true;
                    this.show_quick_nav = false;
                    cx.notify();
                }))
                .child(label)
                .into_any_element(),
        )
    }

    #[cfg(not(target_os = "windows"))]
    fn render_header_update_badge(&self, _cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        None
    }

    fn is_active_theme_dark(&self, cx: &App) -> bool {
        cx.theme().mode.is_dark()
    }

    pub fn open_quick_nav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_quick_nav = !self.show_quick_nav;
        if self.show_quick_nav {
            self.show_settings = false;
            self.nav_search_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let ctrl = ks.modifiers.control || ks.modifiers.platform;
        if ctrl && ks.key.eq_ignore_ascii_case("k") {
            self.open_quick_nav(window, cx);
        } else if ctrl && ks.key == "," {
            self.show_settings = !self.show_settings;
            self.show_quick_nav = false;
            cx.notify();
        } else if ctrl
            && ks.key.eq_ignore_ascii_case("f")
            && self.current_tab == AppTab::Terminal
        {
            self.terminal
                .update(cx, |v, cx| v.focus_active_search(window, cx));
        } else if ctrl && ks.key.eq_ignore_ascii_case("f") && self.current_tab == AppTab::Svd {
            self.svd.update(cx, |v, cx| v.focus_search(window, cx));
        } else if ctrl && ks.key.len() == 1 && ks.key != "0" {
            if let Some(digit) = ks.key.chars().next().and_then(|c| c.to_digit(10)) {
                if (1..=9).contains(&digit) {
                    if let Some(&tab) = AppTab::ALL.get((digit - 1) as usize) {
                        self.select_tab(tab, cx);
                    }
                }
            }
        } else if ks.key == "escape" && (self.show_quick_nav || self.show_settings) {
            self.show_quick_nav = false;
            self.show_settings = false;
            cx.notify();
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let active_count = self
            .terminal
            .read(cx)
            .active_connection_count()
            .max(self.backend.serial.active_ports().len() + self.backend.network.active_count());
        let under_budget = self.rss_mb < 100.0;
        let ws = self.backend.workspace.snapshot();
        let elf_badge = ws
            .elf_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());

        h_flex()
            .w_full()
            .px_4()
            .py_2()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            // Left: Brand + Live Hardware Status + Memory Budget Pill + Shared Board Context
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                img("brand/logo.png")
                                    .w(rem_px(34.))
                                    .h(rem_px(34.))
                                    .rounded_lg(),
                            )
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_bold()
                                                    .child(tr(self.locale, "app_title")),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(rem_px(6.))
                                                    .h(rem_px(6.))
                                                    .rounded_full()
                                                    .bg(if active_count > 0 {
                                                        sem.success
                                                    } else {
                                                        theme.muted_foreground
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(rem_px(11.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(if active_count > 0 {
                                                        format!(
                                                            "{} · {} 串口已连接",
                                                            tr(self.locale, "hardware_online"),
                                                            active_count
                                                        )
                                                    } else {
                                                        tr(self.locale, "waiting_hardware")
                                                            .to_string()
                                                    }),
                                            ),
                                    ),
                            ),
                    )
                    // Hairline Vertical Divider + Live Memory Budget Pill (< 100MB constraint)
                    .child(div().w(px(1.)).h(rem_px(22.)).bg(theme.border))
                    .child(
                        h_flex()
                            .id("hdr-ram-pill")
                            .px_2p5()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_metrics(cx)))
                            .child(
                                div()
                                    .w(rem_px(7.))
                                    .h(rem_px(7.))
                                    .rounded_full()
                                    .bg(if under_budget { sem.success } else { sem.warning }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("RAM:"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(if under_budget {
                                        sem.success
                                    } else {
                                        sem.warning
                                    })
                                    .child(format!("{:.1} MB", self.rss_mb)),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.))
                                    .text_color(theme.muted_foreground)
                                    .child("/ 100MB"),
                            )
                            .when_some(self.trim_notice.clone(), |this, note| {
                                this.child(
                                    div()
                                        .text_size(rem_px(10.))
                                        .text_color(sem.info)
                                        .child(format!("({})", note)),
                                )
                            }),
                    )
                    // Shared Board-Level Context Quick Strip (MCU / SWD Clock / Singleton ELF)
                    .child(
                        h_flex()
                            .id("hdr-board-context")
                            .px_2()
                            .py_0p5()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .w(rem_px(112.))
                                    .child(Select::new(&self.hdr_mcu_select).xsmall()),
                            )
                            .child(div().w(px(1.)).h(rem_px(13.)).bg(theme.border))
                            .child(
                                div()
                                    .w(rem_px(96.))
                                    .child(Select::new(&self.hdr_swd_clk_select).xsmall()),
                            )
                            .child(div().w(px(1.)).h(rem_px(13.)).bg(theme.border))
                            .child(
                                div()
                                    .id("hdr-shared-elf")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.accent))
                                    .text_size(rem_px(11.))
                                    .font_medium()
                                    .text_color(if elf_badge.is_some() {
                                        sem.success
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let backend_sta = backend.clone();
                                            let picked =
                                                crate::file_dialog::run_sta_file_dialog(
                                                    cx,
                                                    move || {
                                                        let p = rfd::FileDialog::new()
                                                            .add_filter(
                                                                "ELF / AXF Firmware",
                                                                &["elf", "axf", "out"],
                                                            )
                                                            .pick_file()?;
                                                        let res =
                                                            backend_sta.workspace.load_or_get_elf(&p);
                                                        Some((p, res))
                                                    },
                                                )
                                                .await;
                                            if let Some((path, res)) = picked {
                                                match res {
                                                    Ok(art) => {
                                                        let sym_cnt =
                                                            art.watch_summary.symbols.len();
                                                        let _ =
                                                            view.update(cx, |app, cx| {
                                                                app.memory.update(cx, |m, cx| {
                                                                    m.load_elf_file_path(
                                                                        &path, cx,
                                                                    );
                                                                });
                                                                app.analyzer.update(cx, |a, cx| {
                                                                    a.load_file_path(
                                                                        path.clone(),
                                                                        cx,
                                                                    );
                                                                });
                                                                app.notify_all_views(cx);
                                                                cx.notify();
                                                            });
                                                        backend.notify_success(format!(
                                                            "已共享载入 ELF `{}` ({} 个全局变量 · 全模块就绪)",
                                                            path.file_name()
                                                                .and_then(|s| s.to_str())
                                                                .unwrap_or("firmware.elf"),
                                                            sym_cnt
                                                        ));
                                                    }
                                                    Err(e) => backend.notify_error(e),
                                                }
                                            }
                                        })
                                        .detach();
                                    }))
                                    .child(match elf_badge {
                                        Some(name) => format!("ELF: {}", name),
                                        None => format!("+ {}", tr(self.locale, "load_elf")),
                                    }),
                            ),
                    )
                    .when_some(
                        self.backend.debug_probe.active_exclusive_operation(),
                        |this, op| {
                            this.child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .gap_1()
                                    .items_center()
                                    .rounded_md()
                                    .bg(sem.warning.opacity(0.14))
                                    .border_1()
                                    .border_color(sem.warning.opacity(0.45))
                                    .child(
                                        div()
                                            .w(rem_px(6.))
                                            .h(rem_px(6.))
                                            .rounded_full()
                                            .bg(sem.warning),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(sem.warning)
                                            .child(format!("SWD 独占: {}", op)),
                                    ),
                            )
                        },
                    ),
            )
            // Right: Active Connections + UI Zoom + Theme + Locale + Settings
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(if active_count > 0 {
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .bg(sem.success.opacity(0.14))
                            .border_1()
                            .border_color(sem.success.opacity(0.4))
                            .child(
                                div()
                                    .w(rem_px(7.))
                                    .h(rem_px(7.))
                                    .rounded_full()
                                    .bg(sem.success),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(sem.success)
                                    .child(format!("{} 会话在线", active_count)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_size(rem_px(11.))
                            .text_color(theme.muted_foreground)
                            .child("无活动连接")
                            .into_any_element()
                    })
                    .when_some(self.render_header_update_badge(cx), |this, badge| {
                        this.child(badge)
                    })
                    .child(
                        Button::new("hdr-zoom")
                            .xsmall()
                            .ghost()
                            .label(format!("{}%", self.ui_scale_percent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.ui_scale_percent != 100 {
                                    this.zoom_reset(cx);
                                } else {
                                    this.show_settings = true;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .w(rem_px(132.))
                            .child(Select::new(&self.hdr_theme_select).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(76.))
                            .child(Select::new(&self.hdr_locale_select).xsmall()),
                    )
                    .child(
                        Button::new("hdr-settings")
                            .xsmall()
                            .primary()
                            .icon(IconName::Settings)
                            .label(tr(self.locale, "settings"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_settings = !this.show_settings;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);

        h_flex()
            .w_full()
            .px_2()
            .items_center()
            .justify_between()
            .gap_1()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            // Scrollable 15 Tabs Strip
            .child(
                h_flex()
                    .id("main-tab-bar")
                    .flex_1()
                    .gap_0p5()
                    .overflow_x_scroll()
                    .children(AppTab::ALL.iter().copied().map(|tab| {
                        let active = self.current_tab == tab;
                        let accent = tab.accent_color_themed(is_dark);
                        h_flex()
                            .id(("tab-item", tab.index()))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_3()
                            .py_2()
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .border_b_2()
                            .border_color(if active { accent } else { theme.transparent })
                            .bg(if active {
                                theme.accent
                            } else {
                                theme.transparent
                            })
                            .hover(|s| s.bg(theme.accent.opacity(0.65)))
                            .text_xs()
                            .font_semibold()
                            .text_color(if active {
                                accent
                            } else {
                                theme.muted_foreground
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_tab(tab, cx);
                            }))
                            .child(Icon::new(tab.icon()).xsmall().text_color(accent))
                            .child(tr(self.locale, tab.title_key()))
                    })),
            )
            // Right: Quick Nav Button (Ctrl+K) + Memory Budget Hint
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .pl_2()
                    .border_l_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .id("tabbar-quick-nav")
                            .px_2p5()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .bg(theme.accent)
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_quick_nav(window, cx);
                            }))
                            .child(
                                Icon::new(IconName::LayoutDashboard)
                                    .xsmall()
                                    .text_color(sem.info),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(sem.info)
                                    .child(tr(self.locale, "quick_nav")),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_size(rem_px(9.5))
                                    .text_color(theme.muted_foreground)
                                    .child("Ctrl+K"),
                            ),
                    )
                    .child(
                        div()
                            .pr_1()
                            .text_size(rem_px(10.5))
                            .text_color(theme.muted_foreground)
                            .child("Strict <100MB"),
                    ),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let os_arch = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        let bridge_label = match self.backend.bridge.listen_port() {
            Some(p) => format!(
                "MCP Bridge :{} ({})",
                p,
                if self.backend.bridge.is_mcp_shared() {
                    "共享"
                } else {
                    "独占锁定"
                }
            ),
            None => "MCP Bridge 未启动".into(),
        };
        let active_serials = self.backend.serial.active_ports().len();
        let active_net = self.backend.network.active_count();
        h_flex()
            .w_full()
            .px_4()
            .py_1()
            .items_center()
            .justify_between()
            .bg(theme.secondary)
            .border_t_1()
            .border_color(theme.border)
            .text_size(rem_px(11.))
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .child(os_arch)
                    .child("•")
                    .child(concat!("AI-HIL v", env!("CARGO_PKG_VERSION"), " (GPUI)"))
                    .child("•")
                    .child(format!(
                        "DPI {:.0}% · UI {}% · Mono {:.1}px",
                        self.last_system_dpi_scale * 100.0,
                        self.ui_scale_percent,
                        self.mono_font_size_px
                    ))
                    .child("•")
                    .child(format!(
                        "SWD: {}",
                        self.backend.debug_probe.mode().short_badge()
                    ))
                    .child("•")
                    .child(format!("串口: {} · 网络: {}", active_serials, active_net))
                    .child("•")
                    .child(bridge_label),
            )
            .child(
                div()
                    .text_size(rem_px(10.5))
                    .text_color(theme.muted_foreground)
                    .child("Ctrl++/-/0 缩放 · Ctrl+K 导航 · Ctrl+, 设置 · Ctrl+1~9 切页"),
            )
    }

    fn render_active_workspace(&self) -> gpui::AnyElement {
        match self.current_tab {
            AppTab::Terminal => self.terminal.clone().into_any_element(),
            AppTab::Plotter => self.plotter.clone().into_any_element(),
            AppTab::BleRf => self.ble_rf.clone().into_any_element(),
            AppTab::Flasher => self.flasher.clone().into_any_element(),
            AppTab::Merger => self.merger.clone().into_any_element(),
            AppTab::Analyzer => self.analyzer.clone().into_any_element(),
            AppTab::Svd => self.svd.clone().into_any_element(),
            AppTab::Rtos => self.rtos.clone().into_any_element(),
            AppTab::Lcd => self.lcd.clone().into_any_element(),
            AppTab::HardFault => self.hardfault.clone().into_any_element(),
            AppTab::Memory => self.memory.clone().into_any_element(),
            AppTab::Profiler => self.profiler.clone().into_any_element(),
            AppTab::Sequencer => self.sequencer.clone().into_any_element(),
            AppTab::Calculator => self.calculator.clone().into_any_element(),
            AppTab::Ai => self.ai.clone().into_any_element(),
        }
    }

    fn render_settings_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            is_dark,
            overlay_bg,
            border_col,
            secondary_bg,
            bg_col,
            muted_fg,
            primary_col,
            accent_bg,
        ) = {
            let theme = cx.theme();
            (
                theme.mode.is_dark(),
                theme.overlay,
                theme.border,
                theme.secondary,
                theme.background,
                theme.muted_foreground,
                theme.primary,
                theme.accent,
            )
        };
        let sem = SemanticColors::for_theme(is_dark);

        div()
            .id("settings-backdrop")
            .absolute()
            .inset_0()
            .bg(overlay_bg)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if !this.is_resizing_settings {
                    return;
                }
                let vp = window.viewport_size();
                let rem_ratio = (f32::from(window.rem_size()) / 16.0).max(0.5);
                let vw: f32 = f32::from(vp.width) / rem_ratio;
                let vh: f32 = f32::from(vp.height) / rem_ratio;
                let mx: f32 = f32::from(ev.position.x) / rem_ratio;
                let my: f32 = f32::from(ev.position.y) / rem_ratio;
                this.settings_w = ((mx - vw * 0.5) * 2.0).clamp(560.0, (vw * 0.94).max(560.0));
                this.settings_h = ((my - vh * 0.5) * 2.0).clamp(440.0, (vh * 0.92).max(440.0));
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.is_resizing_settings {
                        this.is_resizing_settings = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.is_resizing_settings = false;
                    this.show_settings = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .w(rem_px(self.settings_w))
                    .h(rem_px(self.settings_h))
                    .max_w(relative(0.94))
                    .max_h(relative(0.92))
                    .rounded_xl()
                    .border_1()
                    .border_color(border_col)
                    .bg(secondary_bg)
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    // Modal Header
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_5()
                            .py_3p5()
                            .justify_between()
                            .items_center()
                            .bg(bg_col)
                            .border_b_1()
                            .border_color(border_col)
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(rem_px(32.))
                                            .h(rem_px(32.))
                                            .rounded_lg()
                                            .bg(sem.info.opacity(0.14))
                                            .border_1()
                                            .border_color(sem.info.opacity(0.35))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(IconName::Settings)
                                                    .small()
                                                    .text_color(sem.info),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .child("全局设置与高分屏 / 换肤 / 字体 / 引擎配置"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child("拖动右下角 ↘ 调整大小 · UI 整体缩放与串口/Hex 等宽字号双轨独立调节"),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        Button::new("settings-size-tog")
                                            .xsmall()
                                            .ghost()
                                            .label(if self.settings_w > 840.0 {
                                                "标准尺寸"
                                            } else {
                                                "宽屏展开"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.settings_w > 840.0 {
                                                    this.settings_w = 780.0;
                                                    this.settings_h = 680.0;
                                                } else {
                                                    this.settings_w = 980.0;
                                                    this.settings_h = 780.0;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("close-settings-x")
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Close)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_settings = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    // Modal Scrollable Body
                    .child(
                        div()
                            .id("settings-body-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .p_5()
                                    .gap_4()
                                    // 1. HiDPI & Global UI Zoom (80%~200%) + Searchable Fonts + Independent Mono Size
                                    .child(self.render_settings_zoom_and_fonts_section(sem, cx))
                                    // 2. Appearance Mode (Dark / Light / Auto) + 9 Built-in Presets + External JSON Skins + Custom Accent
                                    .child(self.render_settings_skinning_section(sem, cx))
                                    // 3. Language + Startup Serial Safety Toggle
                                    .child(self.render_settings_locale_and_startup_section(sem, cx))
                                    // 4. Debug Probe Backend Engine (PyOCD vs probe-rs Hybrid)
                                    .child(self.render_settings_probe_engine_section(sem, cx))
                                    // 5. Dual-Mode AI Copilot OpenAI-Compatible API Config
                                    .child(self.render_settings_ai_api_section(sem, cx))
                                    // 6. Portable Workspace Profile (.hilproj.json) & About / Updates
                                    .child(self.render_settings_profile_and_about_section(cx)),
                            ),
                    )
                    // Modal Footer + Bottom-Right Drag Resize Grip
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_5()
                            .py_3()
                            .justify_between()
                            .items_center()
                            .bg(bg_col)
                            .border_t_1()
                            .border_color(border_col)
                            .child(
                                Button::new("settings-reset")
                                    .xsmall()
                                    .ghost()
                                    .label("恢复默认设置")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.backend.debug_probe.set_mode(DebugBackendMode::PyOcd);
                                        this.ui_scale_percent = 100;
                                        this.mono_font_size_px = 13.0;
                                        this.font_size_px = 13;
                                        this.ui_font_family = ".SystemUIFont".into();
                                        this.mono_font_family = "JetBrains Mono".into();
                                        this.appearance_mode = AppearanceMode::Dark;
                                        this.custom_accent_hex = None;
                                        this.serial_rx_color_hex = None;
                                        this.custom_theme_id = None;
                                        this.force_dark_terminal = false;
                                        this.auto_connect_on_startup = false;
                                        this.accent_hex_input.update(cx, |inp, cx| {
                                            inp.set_value("", window, cx);
                                        });
                                        this.rx_color_hex_input.update(cx, |inp, cx| {
                                            inp.set_value("", window, cx);
                                        });
                                        let cfg = this.backend.config.update(|cfg| {
                                            cfg.debug_backend = DebugBackendMode::PyOcd;
                                            cfg.ui_scale_percent = 100;
                                            cfg.mono_font_size_px = 13.0;
                                            cfg.font_size_px = 13;
                                            cfg.ui_font_family = ".SystemUIFont".into();
                                            cfg.mono_font_family = "JetBrains Mono".into();
                                            cfg.appearance_mode = "Dark".into();
                                            cfg.theme_id = "DarkSlate".into();
                                            cfg.custom_accent_hex = None;
                                            cfg.serial_rx_color_hex = None;
                                            cfg.serial_ansi_color = true;
                                            cfg.serial_show_tx = true;
                                            cfg.force_dark_terminal = false;
                                            cfg.auto_connect_on_startup = false;
                                            cfg.locale_id = "zh-CN".into();
                                        });
                                        this.last_seen_cfg_rev = this.backend.config.revision();
                                        this.set_locale(Locale::ZhCn, cx);
                                        let (preset, _) = apply_full_theme_and_typography(
                                            &cfg,
                                            &this.custom_themes,
                                            Some(window),
                                            cx,
                                        );
                                        this.theme_preset = preset;
                                        this.reload_views_from_config(&cfg, cx);
                                    })),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("close-settings")
                                            .small()
                                            .primary()
                                            .label(tr(self.locale, "close"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_settings = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("settings-resize-grip")
                                            .px_1p5()
                                            .py_1()
                                            .rounded_sm()
                                            .cursor_nwse_resize()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .hover(move |s| {
                                                s.text_color(primary_col).bg(accent_bg)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.is_resizing_settings = true;
                                                    cx.notify();
                                                }),
                                            )
                                            .child("↘"),
                                    ),
                            ),
                    ),
            )
    }

    fn render_settings_zoom_and_fonts_section(
        &self,
        sem: SemanticColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let eff_scale = (self.last_system_dpi_scale * self.ui_scale_percent as f32).round();

        v_flex()
            .gap_2p5()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .child("高分屏全局缩放 (UI Zoom) & 字体字号体系"),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .text_color(sem.info)
                                    .child(format!(
                                        "系统 DPI: {:.0}% ({:.2}x) · 应用缩放: {}% · 综合等效: {:.0}% (Ctrl++ / Ctrl+- / Ctrl+0)",
                                        self.last_system_dpi_scale * 100.0,
                                        self.last_system_dpi_scale,
                                        self.ui_scale_percent,
                                        eff_scale
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("zoom-dec")
                                    .xsmall()
                                    .label("-10%")
                                    .on_click(cx.listener(|this, _, _, cx| this.zoom_out(cx))),
                            )
                            .child(
                                Button::new("zoom-rst")
                                    .xsmall()
                                    .ghost()
                                    .label(format!("{}%", self.ui_scale_percent))
                                    .on_click(cx.listener(|this, _, _, cx| this.zoom_reset(cx))),
                            )
                            .child(
                                Button::new("zoom-inc")
                                    .xsmall()
                                    .label("+10%")
                                    .on_click(cx.listener(|this, _, _, cx| this.zoom_in(cx))),
                            ),
                    ),
            )
            // Quick Zoom Preset Chips (80% ~ 200%)
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .children(UI_SCALE_PRESETS.iter().copied().enumerate().map(|(i, pct)| {
                        let active = self.ui_scale_percent == pct;
                        div()
                            .id(("zoom-chip", i))
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if active { sem.info } else { theme.border })
                            .bg(if active {
                                sem.info.opacity(0.16)
                            } else {
                                theme.secondary
                            })
                            .text_size(rem_px(11.))
                            .font_semibold()
                            .text_color(if active { sem.info } else { theme.foreground })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_ui_scale_percent(pct, cx);
                            }))
                            .child(format!("{}%", pct))
                    })),
            )
            // Searchable UI Font + Searchable Mono Font Selectors
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(rem_px(240.))
                            .gap_1()
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "界面 UI 字体 (已发现 {} 款本机字体)",
                                        self.font_catalog.ui_fonts.len()
                                    )),
                            )
                            .child(
                                Select::new(&self.ui_font_select)
                                    .small()
                                    .search_placeholder("输入字体名搜索 (如 YaHei / Inter / Segoe)..."),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(rem_px(240.))
                            .gap_1()
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child("终端 / Hex / 寄存器等宽字体 (内置 JetBrains Mono 保底)"),
                            )
                            .child(
                                Select::new(&self.mono_font_select)
                                    .small()
                                    .search_placeholder("输入字体名搜索 (如 JetBrains / Cascadia / Consolas)..."),
                            ),
                    ),
            )
            // Decoupled Independent Monospace Font Size Stepper (10px ~ 24px)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .child(format!(
                                        "终端 / Hex / 代码等宽区独立字号: {:.1}px",
                                        self.mono_font_size_px
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child("与全局界面缩放解耦：放大串口日志与内存 Hex 表格时不会撑大顶栏与按钮"),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("mono-font-dec")
                                    .xsmall()
                                    .label("A-")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next = (this.mono_font_size_px - 1.0).max(10.0);
                                        this.set_mono_font_size_px(next, cx);
                                    })),
                            )
                            .child(
                                Button::new("mono-font-rst")
                                    .xsmall()
                                    .ghost()
                                    .label("13px")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_mono_font_size_px(13.0, cx);
                                    })),
                            )
                            .child(
                                Button::new("mono-font-inc")
                                    .xsmall()
                                    .label("A+")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next = (this.mono_font_size_px + 1.0).min(24.0);
                                        this.set_mono_font_size_px(next, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_settings_skinning_section(
        &self,
        sem: SemanticColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();

        v_flex()
            .gap_2p5()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .child("外观模式、9 套内置主题与自定义皮肤系统"),
                    )
                    .child(
                        h_flex()
                            .p_0p5()
                            .gap_1()
                            .rounded_lg()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .child({
                                let active = self.appearance_mode == AppearanceMode::Dark;
                                let b = Button::new("mode-dark")
                                    .xsmall()
                                    .icon(IconName::Moon)
                                    .label("深色")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_appearance_mode(AppearanceMode::Dark, window, cx);
                                    }));
                                if active { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let active = self.appearance_mode == AppearanceMode::Light;
                                let b = Button::new("mode-light")
                                    .xsmall()
                                    .icon(IconName::Sun)
                                    .label("浅色")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_appearance_mode(AppearanceMode::Light, window, cx);
                                    }));
                                if active { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let active = self.appearance_mode == AppearanceMode::Auto;
                                let b = Button::new("mode-auto")
                                    .xsmall()
                                    .label(tr(self.locale, "appearance_auto"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_appearance_mode(AppearanceMode::Auto, window, cx);
                                    }));
                                if active { b.primary() } else { b.ghost() }
                            }),
                    ),
            )
            // 9 Built-in Theme Swatch Cards
            .child(
                h_flex().gap_2().flex_wrap().children(
                    ThemePreset::ALL
                        .iter()
                        .copied()
                        .enumerate()
                        .map(|(i, preset)| {
                            let pal = preset.palette();
                            let selected =
                                self.custom_theme_id.is_none() && self.theme_preset == preset;
                            v_flex()
                                .id(("theme-swatch", i))
                                .w(rem_px(170.))
                                .p_2p5()
                                .gap_2()
                                .rounded_lg()
                                .cursor_pointer()
                                .border_1()
                                .border_color(if selected { sem.success } else { theme.border })
                                .bg(if selected {
                                    theme.accent
                                } else {
                                    theme.secondary
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.set_theme(preset, window, cx);
                                }))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .w(rem_px(14.))
                                                .h(rem_px(14.))
                                                .rounded_full()
                                                .bg(rgb(pal.accent)),
                                        )
                                        .child(
                                            div()
                                                .w(rem_px(12.))
                                                .h(rem_px(12.))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(theme.border)
                                                .bg(rgb(pal.card_bg)),
                                        )
                                        .child(
                                            div()
                                                .w(rem_px(12.))
                                                .h(rem_px(12.))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(theme.border)
                                                .bg(rgb(pal.bg)),
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme.background)
                                                .text_size(rem_px(9.))
                                                .text_color(theme.muted_foreground)
                                                .child(if pal.is_dark { "DARK" } else { "LIGHT" }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(div().text_xs().font_medium().child(pal.name))
                                        .when(selected, |this| {
                                            this.child(
                                                div()
                                                    .w(rem_px(6.))
                                                    .h(rem_px(6.))
                                                    .rounded_full()
                                                    .bg(sem.success),
                                            )
                                        }),
                                )
                        }),
                ),
            )
            // External `themes/*.json` Skins + Reload Button
            .child(
                v_flex()
                    .gap_1p5()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(if self.custom_themes.is_empty() {
                                        "外部自定义皮肤目录 (themes/*.json): 暂无外部皮肤文件"
                                            .to_string()
                                    } else {
                                        format!(
                                            "外部自定义皮肤 (themes/*.json): 已加载 {} 套",
                                            self.custom_themes.len()
                                        )
                                    }),
                            )
                            .child(
                                Button::new("reload-ext-themes")
                                    .xsmall()
                                    .ghost()
                                    .label("刷新外部皮肤")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.custom_themes =
                                            this.backend.config.load_custom_themes_dir();
                                        let cfg = this.backend.config.get();
                                        let (p, cid) = apply_full_theme_and_typography(
                                            &cfg,
                                            &this.custom_themes,
                                            Some(window),
                                            cx,
                                        );
                                        this.theme_preset = p;
                                        this.custom_theme_id = cid;
                                        this.backend.notify_info(format!(
                                            "已扫描外部皮肤目录，共加载 {} 套自定义皮肤",
                                            this.custom_themes.len()
                                        ));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(!self.custom_themes.is_empty(), |this| {
                        this.child(
                            h_flex().gap_2().flex_wrap().children(
                                self.custom_themes.iter().enumerate().map(|(ix, entry)| {
                                    let pal = resolve_custom_theme_palette(entry);
                                    let selected =
                                        self.custom_theme_id.as_deref() == Some(entry.id.as_str());
                                    let tid = entry.id.clone();
                                    let is_dark_entry = entry.is_dark;
                                    h_flex()
                                        .id(("custom-theme-card", ix))
                                        .px_2p5()
                                        .py_1p5()
                                        .gap_2()
                                        .items_center()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(if selected {
                                            sem.success
                                        } else {
                                            theme.border
                                        })
                                        .bg(if selected {
                                            theme.accent
                                        } else {
                                            theme.secondary
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.set_custom_theme(
                                                tid.clone(),
                                                is_dark_entry,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            div()
                                                .w(rem_px(12.))
                                                .h(rem_px(12.))
                                                .rounded_full()
                                                .bg(rgb(pal.accent)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_medium()
                                                .child(entry.name.clone()),
                                        )
                                }),
                            ),
                        )
                    }),
            )
            // Custom Accent Color (#RRGGBB) + Force Dark Terminal Switch
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(14.))
                                    .h(rem_px(14.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.primary),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .font_medium()
                                    .child("自定义强调色:"),
                            )
                            .child(
                                div()
                                    .w(rem_px(145.))
                                    .child(Input::new(&self.accent_hex_input).xsmall()),
                            )
                            .child(
                                Button::new("apply-accent-btn")
                                    .xsmall()
                                    .primary()
                                    .label("应用")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let raw =
                                            this.accent_hex_input.read(cx).value().to_string();
                                        this.apply_custom_accent_input(&raw, window, cx);
                                    })),
                            )
                            .when(self.custom_accent_hex.is_some(), |this| {
                                this.child(
                                    Button::new("clear-accent-btn")
                                        .xsmall()
                                        .ghost()
                                        .label("重置色")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.accent_hex_input.update(cx, |inp, cx| {
                                                inp.set_value("", window, cx);
                                            });
                                            this.set_custom_accent(None, window, cx);
                                        })),
                                )
                            }),
                    )
                    .child({
                        let force_dark = self.force_dark_terminal;
                        let b = Button::new("tog-force-dark-term")
                            .xsmall()
                            .label(if force_dark {
                                "● 终端区保持深色底: 开"
                            } else {
                                "○ 终端区保持深色底: 关 (跟随主题)"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.force_dark_terminal = !this.force_dark_terminal;
                                let val = this.force_dark_terminal;
                                let cfg = this.backend.config.update(|cfg| {
                                    cfg.force_dark_terminal = val;
                                });
                                this.last_seen_cfg_rev = this.backend.config.revision();
                                this.reload_views_from_config(&cfg, cx);
                            }));
                        if force_dark { b.primary() } else { b.ghost() }
                    }),
            )
            // Serial RX Receive Data Text Color Presets + Custom #RRGGBB
            .child(
                v_flex()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(rem_px(11.5))
                                            .font_semibold()
                                            .child("串口终端文本颜色 (RX / TX / 系统日志统一配色)"),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(10.5))
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "当前: {} · 统一作用于 RX、TX、开关串口日志与 TTY（开启 ANSI 时彩色码仍优先）",
                                                serial_rx_color_label(self.serial_rx_color_hex)
                                            )),
                                    ),
                            )
                            .child({
                                let preview_bg: Hsla = if theme.mode.is_dark() || self.force_dark_terminal {
                                    rgb(0x0b1120).into()
                                } else {
                                    theme.secondary
                                };
                                let preview_fg: Hsla = self
                                    .serial_rx_color_hex
                                    .map(|h| rgb(h).into())
                                    .unwrap_or_else(|| {
                                        if self.force_dark_terminal && !theme.mode.is_dark() {
                                            rgb(0xe2e8f0).into()
                                        } else {
                                            theme.foreground
                                        }
                                    });
                                h_flex()
                                    .px_2()
                                    .py_0p5()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(preview_bg)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(rem_px(11.))
                                    .child(
                                        div()
                                            .px_1()
                                            .rounded_xs()
                                            .bg(sem.success.opacity(0.2))
                                            .text_color(sem.success)
                                            .font_semibold()
                                            .child("SYS/TX/RX"),
                                    )
                                    .child(
                                        div()
                                            .text_color(preview_fg)
                                            .child("已连接 COM3 · AT+VER · temp=26.5C [OK]"),
                                    )
                            }),
                    )
                    .child(
                        h_flex().gap_1p5().flex_wrap().children(
                            SERIAL_RX_COLOR_PRESETS.iter().enumerate().map(|(ix, preset)| {
                                let selected = self.serial_rx_color_hex == preset.hex;
                                let target_hex = preset.hex;
                                let swatch_col: Hsla =
                                    preset.hex.map(|h| rgb(h).into()).unwrap_or(theme.foreground);
                                h_flex()
                                    .id(("rx-color-preset", ix))
                                    .px_2()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if selected {
                                        theme.primary
                                    } else {
                                        theme.border
                                    })
                                    .bg(if selected {
                                        theme.accent
                                    } else {
                                        theme.secondary
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.set_serial_rx_color(target_hex, Some(window), cx);
                                    }))
                                    .child(
                                        div()
                                            .w(rem_px(10.))
                                            .h(rem_px(10.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(swatch_col),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(11.))
                                            .font_medium()
                                            .child(preset.label),
                                    )
                            }),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child("自定义终端颜色 HEX:"),
                            )
                            .child(
                                div()
                                    .w(rem_px(155.))
                                    .child(Input::new(&self.rx_color_hex_input).xsmall()),
                            )
                            .child(
                                Button::new("apply-rx-color-btn")
                                    .xsmall()
                                    .primary()
                                    .label("应用颜色")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let raw =
                                            this.rx_color_hex_input.read(cx).value().to_string();
                                        this.apply_serial_rx_color_input(&raw, window, cx);
                                    })),
                            )
                            .when(self.serial_rx_color_hex.is_some(), |this| {
                                this.child(
                                    Button::new("clear-rx-color-btn")
                                        .xsmall()
                                        .ghost()
                                        .label("恢复跟随主题")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_serial_rx_color(None, Some(window), cx);
                                        })),
                                )
                            }),
                    ),
            )
    }

    fn render_settings_locale_and_startup_section(
        &self,
        sem: SemanticColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let auto_conn = self.auto_connect_on_startup;

        v_flex()
            .gap_2p5()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .child("界面语言 (Language) & 启动硬件安全策略"),
            )
            .child(
                h_flex().gap_2().children(
                    [Locale::ZhCn, Locale::ZhTw, Locale::En]
                        .into_iter()
                        .enumerate()
                        .map(|(i, loc)| {
                            let active = self.locale == loc;
                            h_flex()
                                .id(("lang-opt", i))
                                .flex_1()
                                .py_1p5()
                                .justify_center()
                                .items_center()
                                .rounded_lg()
                                .cursor_pointer()
                                .border_1()
                                .border_color(if active { sem.info } else { theme.border })
                                .bg(if active {
                                    sem.info.opacity(0.16)
                                } else {
                                    theme.secondary
                                })
                                .text_xs()
                                .font_semibold()
                                .text_color(if active { sem.info } else { theme.foreground })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_locale(loc, cx);
                                }))
                                .child(loc.native_name())
                        }),
                ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .child("启动时自动打开上次连接的物理串口"),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child("默认关闭：自动恢复窗口位置/最大化/分屏与上次功能 Tab，但不自动抢占 COM 口阻塞外部烧录"),
                            ),
                    )
                    .child({
                        let b = Button::new("tog-auto-connect-startup")
                            .xsmall()
                            .label(if auto_conn { "● 已开启" } else { "○ 默认关闭" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.auto_connect_on_startup = !this.auto_connect_on_startup;
                                let val = this.auto_connect_on_startup;
                                this.backend.config.update(|cfg| {
                                    cfg.auto_connect_on_startup = val;
                                });
                                this.last_seen_cfg_rev = this.backend.config.revision();
                                cx.notify();
                            }));
                        if auto_conn { b.primary() } else { b }
                    }),
            )
    }

    fn render_settings_probe_engine_section(
        &self,
        sem: SemanticColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let cur_mode = self.backend.debug_probe.mode();

        v_flex()
            .flex_shrink_0()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .child("高级设置 · Debug 探针后端引擎"),
                    )
                    .child(
                        div()
                            .text_size(rem_px(10.5))
                            .text_color(sem.warning)
                            .child("跨进程探针租约仲裁已启用 · 双轨并行：probe-rs 模式优先纯 Rust .FLM 烧录，未适配芯片自动回退 PyOCD"),
                    ),
            )
            .child(
                v_flex().gap_2().children(
                    [DebugBackendMode::PyOcd, DebugBackendMode::ProbeRsHybrid]
                        .into_iter()
                        .enumerate()
                        .map(|(i, mode)| {
                            let active = cur_mode == mode;
                            h_flex()
                                .id(("dbg-backend-opt", i))
                                .flex_shrink_0()
                                .w_full()
                                .p_2p5()
                                .gap_3()
                                .items_center()
                                .justify_between()
                                .rounded_lg()
                                .cursor_pointer()
                                .border_1()
                                .border_color(if active { sem.success } else { theme.border })
                                .bg(if active {
                                    sem.success.opacity(0.12)
                                } else {
                                    theme.secondary
                                })
                                .hover(|s| s.border_color(sem.success.opacity(0.65)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.backend.debug_probe.set_mode(mode);
                                    this.backend.config.update(|cfg| {
                                        cfg.debug_backend = mode;
                                    });
                                    this.last_seen_cfg_rev = this.backend.config.revision();
                                    this.backend.notify_success(format!(
                                        "已切换 Debug 探针后端: {}",
                                        mode.label()
                                    ));
                                    cx.notify();
                                }))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .w_full()
                                                .text_xs()
                                                .font_bold()
                                                .text_color(if active {
                                                    sem.success
                                                } else {
                                                    theme.foreground
                                                })
                                                .child(mode.label()),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .text_size(rem_px(11.))
                                                .text_color(theme.muted_foreground)
                                                .child(mode.description()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if active {
                                            sem.success
                                        } else {
                                            theme.border
                                        })
                                        .bg(if active {
                                            sem.success.opacity(0.18)
                                        } else {
                                            theme.background
                                        })
                                        .text_size(rem_px(11.))
                                        .font_semibold()
                                        .text_color(if active {
                                            sem.success
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .child(if active { "● 已启用" } else { "○ 启用" }),
                                )
                        }),
                ),
            )
    }

    fn render_settings_ai_api_section(
        &self,
        sem: SemanticColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let has_key = !self.backend.config.get().ai_api_key.trim().is_empty();

        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .child("AI Copilot 智能硬件诊断 API 配置 (OpenAI 兼容接口)"),
                    )
                    .child(
                        div()
                            .text_size(rem_px(10.5))
                            .font_semibold()
                            .text_color(if has_key {
                                sem.success
                            } else {
                                theme.muted_foreground
                            })
                            .child(if has_key {
                                "● 已配置 LLM API Key (双模智能诊断已激活)"
                            } else {
                                "未配置 Key 时作为原生 MCP 调试控制台运行"
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(210.))
                            .child(Input::new(&self.ai_base_url_input).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(170.))
                            .child(Input::new(&self.ai_model_input).xsmall()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(210.))
                            .child(Input::new(&self.ai_key_input).xsmall().mask_toggle()),
                    )
                    .child(
                        Button::new("save-ai-api-cfg")
                            .xsmall()
                            .primary()
                            .label("保存 API")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let url = this
                                    .ai_base_url_input
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_string();
                                let model =
                                    this.ai_model_input.read(cx).value().trim().to_string();
                                let key = this.ai_key_input.read(cx).value().trim().to_string();
                                this.backend.config.update(|cfg| {
                                    cfg.ai_api_base_url = url;
                                    cfg.ai_api_model = model;
                                    cfg.ai_api_key = key;
                                });
                                this.last_seen_cfg_rev = this.backend.config.revision();
                                this.ai.update(cx, |_, cx| cx.notify());
                                this.backend
                                    .notify_success("已保存 AI Copilot 本地 API 配置");
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_settings_profile_and_about_section(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();

        v_flex()
            .gap_3()
            // 1-Click AI Skills & MCP Installer (Zero Python Dependency)
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .w_full()
                                            .text_xs()
                                            .font_bold()
                                            .child("AI Skills & MCP 一键部署（免 Python · 开箱即用）"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_size(rem_px(10.5))
                                            .text_color(theme.muted_foreground)
                                            .child(self.skill_install_status.clone().unwrap_or_else(
                                                || {
                                                    "一键注册 embedded-hil-debugger Skill 与 stdio-mcp 至 Claude / Cursor / Antigravity / Codex / Gemini"
                                                        .into()
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Button::new("settings-install-global-skills")
                                            .xsmall()
                                            .primary()
                                            .disabled(self.skill_installing)
                                            .label("一键安装到本机 AI 工具")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.skill_installing {
                                                    return;
                                                }
                                                this.skill_installing = true;
                                                this.skill_install_status = Some(
                                                    "正在部署全局 AI Skills 与 MCP 客户端配置..."
                                                        .into(),
                                                );
                                                let backend = this.backend.clone();
                                                cx.notify();
                                                cx.spawn(async move |view, cx| {
                                                    let res =
                                                        crate::file_dialog::spawn_sta_blocking(
                                                            cx,
                                                            crate::skill_installer::install_global_for_current_host,
                                                        )
                                                        .await;
                                                    let _ = view.update(cx, |app, cx| {
                                                        app.skill_installing = false;
                                                        match res {
                                                            Some(Ok(rep)) => {
                                                                let msg = rep.summary_line();
                                                                app.skill_install_status =
                                                                    Some(msg.clone());
                                                                backend.notify_success(msg);
                                                            }
                                                            Some(Err(err)) => {
                                                                app.skill_install_status =
                                                                    Some(err.clone());
                                                                backend.notify_error(err);
                                                            }
                                                            None => {
                                                                let err =
                                                                    "无法启动安装工作线程".to_string();
                                                                app.skill_install_status =
                                                                    Some(err.clone());
                                                                backend.notify_error(err);
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .detach();
                                            })),
                                    )
                                    .child(
                                        Button::new("settings-install-ws-skills")
                                            .xsmall()
                                            .disabled(self.skill_installing)
                                            .label("部署到指定工程目录...")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.skill_installing {
                                                    return;
                                                }
                                                let backend = this.backend.clone();
                                                cx.spawn(async move |view, cx| {
                                                    let picked =
                                                        crate::file_dialog::run_sta_file_dialog(
                                                            cx,
                                                            move || {
                                                                let dir = rfd::FileDialog::new()
                                                                    .set_title(
                                                                        "选择要部署 AI Skills & .mcp.json 的固件工程根目录",
                                                                    )
                                                                    .pick_folder()?;
                                                                let out = crate::skill_installer::install_workspace_for_current_host(&dir);
                                                                Some((dir, out))
                                                            },
                                                        )
                                                        .await;
                                                    if let Some((dir, res)) = picked {
                                                        let _ = view.update(cx, |app, cx| {
                                                            match res {
                                                                Ok(_) => {
                                                                    let msg = format!(
                                                                        "已部署至工程 `{}` (.agents/skills + .mcp.json)",
                                                                        dir.display()
                                                                    );
                                                                    app.skill_install_status =
                                                                        Some(msg.clone());
                                                                    backend.notify_success(msg);
                                                                }
                                                                Err(err) => {
                                                                    app.skill_install_status =
                                                                        Some(err.clone());
                                                                    backend.notify_error(err);
                                                                }
                                                            }
                                                            cx.notify();
                                                        });
                                                    }
                                                })
                                                .detach();
                                            })),
                                    ),
                            ),
                    ),
            )
            // Portable Workspace Profile (.hilproj.json) Import / Export
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .w_full()
                                            .text_xs()
                                            .font_bold()
                                            .child("板级工程档案 (.hilproj.json)"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_size(rem_px(10.5))
                                            .text_color(theme.muted_foreground)
                                            .child("一键导出/导入目标芯片、串口参数、自定义协议、高亮规则与 Live Watch 变量"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Button::new("settings-export-proj")
                                            .xsmall()
                                            .primary()
                                            .label("导出工程")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let cfg = this.backend.config.get();
                                                let mcu = this.backend.workspace.target_mcu();
                                                let prof = WorkspaceProfile::from_config(
                                                    &cfg,
                                                    "AI-HIL-Board",
                                                    mcu,
                                                );
                                                let backend = this.backend.clone();
                                                cx.spawn(async move |_view, cx| {
                                                    let res =
                                                        crate::file_dialog::run_sta_file_dialog(
                                                            cx,
                                                            move || {
                                                                let p = rfd::FileDialog::new()
                                                                    .add_filter(
                                                                        "HIL Workspace Profile",
                                                                        &["json"],
                                                                    )
                                                                    .set_file_name(
                                                                        "board.hilproj.json",
                                                                    )
                                                                    .save_file()?;
                                                                Some((
                                                                    p.clone(),
                                                                    prof.save_to_path(&p),
                                                                ))
                                                            },
                                                        )
                                                        .await;
                                                    if let Some((p, r)) = res {
                                                        match r {
                                                            Ok(()) => backend.notify_success(
                                                                format!(
                                                                    "工程档案已导出: {}",
                                                                    p.display()
                                                                ),
                                                            ),
                                                            Err(e) => backend.notify_error(e),
                                                        }
                                                    }
                                                })
                                                .detach();
                                            })),
                                    )
                                    .child(
                                        Button::new("settings-import-proj")
                                            .xsmall()
                                            .label("导入工程")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let backend = this.backend.clone();
                                                cx.spawn(async move |view, cx| {
                                                    let res =
                                                        crate::file_dialog::run_sta_file_dialog(
                                                            cx,
                                                            move || {
                                                                let p = rfd::FileDialog::new()
                                                                    .add_filter(
                                                                        "HIL Workspace Profile",
                                                                        &["json"],
                                                                    )
                                                                    .pick_file()?;
                                                                let prof =
                                                                    WorkspaceProfile::load_from_path(
                                                                        &p,
                                                                    );
                                                                Some((p, prof))
                                                            },
                                                        )
                                                        .await;
                                                    if let Some((p, r)) = res {
                                                        match r {
                                                            Ok(prof) => {
                                                                let mcu = prof.target_mcu.clone();
                                                                let clk = prof.swd_clock_khz;
                                                                let updated = backend
                                                                    .config
                                                                    .update(|cfg| {
                                                                        prof.apply_to_config(cfg);
                                                                    });
                                                                backend
                                                                    .workspace
                                                                    .set_target_mcu(mcu);
                                                                backend
                                                                    .workspace
                                                                    .set_swd_clock_khz(clk);
                                                                let _ = view.update(
                                                                    cx,
                                                                    |app, cx| {
                                                                        app.last_seen_cfg_rev = app
                                                                            .backend
                                                                            .config
                                                                            .revision();
                                                                        app.reload_views_from_config(
                                                                            &updated, cx,
                                                                        );
                                                                    },
                                                                );
                                                                backend.notify_success(format!(
                                                                    "已导入工程 `{}` ({}) 并同步共享板级上下文",
                                                                    prof.project_name,
                                                                    p.file_name()
                                                                        .and_then(|s| s.to_str())
                                                                        .unwrap_or("profile")
                                                                ));
                                                            }
                                                            Err(e) => backend.notify_error(e),
                                                        }
                                                    }
                                                })
                                                .detach();
                                            })),
                                    ),
                            ),
                    ),
            )
            // About & (Windows-only) Auto-Updater
            .child(self.render_settings_about_and_update_card(cx))
    }

    #[cfg(target_os = "windows")]
    #[inline(never)]
    fn render_settings_about_and_update_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let active_hw = self
            .terminal
            .read(cx)
            .active_connection_count()
            .max(self.backend.serial.active_ports().len() + self.backend.network.active_count())
            > 0
            || self.backend.debug_probe.active_exclusive_operation().is_some();

        let status_summary: String = match &self.win_update_state {
            WinUpdateState::Idle => format!(
                "当前形态：{} · 支持自动下载与 SHA-256 校验更新",
                self.win_install_kind.label_zh()
            ),
            WinUpdateState::Checking => "正在检查 GitHub 最新 Windows Release...".into(),
            WinUpdateState::UpToDate { latest_tag } => {
                format!("当前已是最新版本 ({latest_tag}) · {}", self.win_install_kind.label_zh())
            }
            WinUpdateState::Available {
                manifest,
                install_kind,
                asset,
            } => match asset {
                Some(a) => format!(
                    "发现新版本 {} · 匹配 {} ({})",
                    manifest.tag,
                    install_kind.label_zh(),
                    crate::updater::format_bytes(a.size)
                ),
                None => format!(
                    "发现新版本 {} (该版本未附带自动更新清单，请打开 Release 页面手动下载)",
                    manifest.tag
                ),
            },
            WinUpdateState::Downloading {
                manifest,
                asset,
                progress,
                ..
            } => {
                let speed = crate::updater::format_bytes(progress.bytes_per_sec as u64);
                format!(
                    "正在下载 {} ({}) · {} / {} · {:.0}% ({}/s)",
                    manifest.tag,
                    asset.name,
                    crate::updater::format_bytes(progress.downloaded_bytes),
                    crate::updater::format_bytes(progress.total_bytes.max(asset.size)),
                    progress.fraction() * 100.0,
                    speed
                )
            }
            WinUpdateState::ReadyToInstall { manifest, verified } => format!(
                "已就绪：{} ({}) · SHA-256 校验通过 ({}...)",
                manifest.tag,
                verified.install_kind.label_zh(),
                &verified.sha256[..12.min(verified.sha256.len())]
            ),
            WinUpdateState::Error(err) => err.clone(),
        };

        let is_checking = matches!(self.win_update_state, WinUpdateState::Checking);
        let is_downloading = matches!(self.win_update_state, WinUpdateState::Downloading { .. });
        let download_fraction = match &self.win_update_state {
            WinUpdateState::Downloading { progress, .. } => Some(progress.fraction()),
            _ => None,
        };
        let available_notes: Option<String> = match &self.win_update_state {
            WinUpdateState::Available { manifest, .. }
            | WinUpdateState::ReadyToInstall { manifest, .. }
                if !manifest.notes.trim().is_empty() =>
            {
                Some(manifest.notes.clone())
            }
            _ => None,
        };
        let can_download = matches!(
            &self.win_update_state,
            WinUpdateState::Available { asset: Some(_), .. }
        );
        let can_install = matches!(&self.win_update_state, WinUpdateState::ReadyToInstall { .. });
        let available_ver_to_skip: Option<String> = match &self.win_update_state {
            WinUpdateState::Available { manifest, .. } => Some(manifest.version.clone()),
            _ => None,
        };

        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(if can_install {
                sem.success.opacity(0.6)
            } else {
                theme.border
            })
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .child(format!(
                                                "{} (v{} · Windows)",
                                                loc_text(
                                                    "版本与自动更新",
                                                    "版本與自動更新",
                                                    "Updates (Windows)"
                                                ),
                                                env!("CARGO_PKG_VERSION")
                                            )),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_size(rem_px(10.))
                                            .text_color(theme.muted_foreground)
                                            .child(self.win_install_kind.label_zh()),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(rem_px(10.5))
                                    .text_color(match &self.win_update_state {
                                        WinUpdateState::Error(_) => sem.danger,
                                        WinUpdateState::ReadyToInstall { .. }
                                        | WinUpdateState::Available { .. } => sem.success,
                                        _ => theme.muted_foreground,
                                    })
                                    .child(status_summary),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .when(!is_downloading && !can_install, |this| {
                                this.child(
                                    Button::new("settings-check-upd")
                                        .xsmall()
                                        .primary()
                                        .disabled(is_checking)
                                        .label(if is_checking {
                                            loc_text("检查中...", "檢查中...", "Checking...")
                                        } else {
                                            loc_text("检查更新", "檢查更新", "Check Updates")
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_windows_update_check(false, cx);
                                        })),
                                )
                            })
                            .when(can_download, |this| {
                                this.child(
                                    Button::new("settings-download-upd")
                                        .xsmall()
                                        .primary()
                                        .label(loc_text(
                                            "下载更新包",
                                            "下載更新包",
                                            "Download Update",
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_windows_update_download(cx);
                                        })),
                                )
                            })
                            .when(is_downloading, |this| {
                                this.child(
                                    Button::new("settings-cancel-upd")
                                        .xsmall()
                                        .ghost()
                                        .label(loc_text("取消下载", "取消下載", "Cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.win_update_cancel.store(true, Ordering::Release);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(can_install, |this| {
                                this.child(
                                    Button::new("settings-install-upd")
                                        .xsmall()
                                        .primary()
                                        .label(loc_text(
                                            "立即退出并安装更新",
                                            "立即退出並安裝更新",
                                            "Restart & Install",
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.install_windows_verified_update(cx);
                                        })),
                                )
                            })
                            .when_some(available_ver_to_skip, |this, ver| {
                                this.child(
                                    Button::new("settings-skip-upd")
                                        .xsmall()
                                        .ghost()
                                        .label(loc_text("跳过此版本", "略過此版本", "Skip"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let v = ver.clone();
                                            this.backend.config.update(|cfg| {
                                                cfg.ignored_update_version = v.clone();
                                            });
                                            this.win_update_state = WinUpdateState::Idle;
                                            this.backend
                                                .notify_info(format!("已跳过静默提醒 v{ver}"));
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("settings-open-release")
                                    .xsmall()
                                    .ghost()
                                    .label(loc_text("发布页", "發布頁", "Releases"))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        open_external_url(crate::updater::GITHUB_RELEASES_URL);
                                        this.backend
                                            .notify_info("正在浏览器中打开 GitHub Release 页面");
                                    })),
                            )
                            .child(
                                Button::new("settings-copy-repo")
                                    .xsmall()
                                    .ghost()
                                    .label(loc_text("复制链接", "複製連結", "Copy URL"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases"
                                                .into(),
                                        ));
                                        this.backend.notify_info("已复制 GitHub Release 地址");
                                    })),
                            ),
                    ),
            )
            // Download progress bar
            .when_some(download_fraction, |this, frac| {
                this.child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(theme.secondary)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(frac.clamp(0.02, 1.0)))
                                .bg(sem.success)
                                .rounded_full(),
                        ),
                )
            })
            // Hardware busy warning before installing
            .when(can_install && active_hw, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(sem.warning.opacity(0.14))
                        .border_1()
                        .border_color(sem.warning.opacity(0.45))
                        .text_size(rem_px(10.5))
                        .text_color(sem.warning)
                        .child("提示：检测到活动串口或 SWD 会话，点击安装后将先安全断开硬件并退出当前进程。"),
                )
            })
            // Release notes preview
            .when_some(available_notes, |this, notes| {
                this.child(
                    div()
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .text_size(rem_px(10.5))
                        .text_color(theme.foreground)
                        .child(notes),
                )
            })
            // Silent check toggle + Optional GitHub download mirror prefix
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("settings-toggle-silent-upd")
                            .xsmall()
                            .ghost()
                            .label(if self.silent_update_check {
                                "✓ 启动静默检查"
                            } else {
                                "○ 启动静默检查"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.silent_update_check = !this.silent_update_check;
                                let enabled = this.silent_update_check;
                                this.backend.config.update(|cfg| {
                                    cfg.silent_update_check = enabled;
                                });
                                this.last_seen_cfg_rev = this.backend.config.revision();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.update_mirror_input).xsmall()),
                    )
                    .child(
                        Button::new("settings-save-mirror")
                            .xsmall()
                            .ghost()
                            .label(loc_text("保存镜像", "儲存鏡像", "Save Mirror"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let raw = this
                                    .update_mirror_input
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_string();
                                if let Err(err) = crate::updater::apply_mirror_prefix(
                                    crate::updater::MANIFEST_URL,
                                    &raw,
                                ) {
                                    this.backend.notify_warn(err);
                                    return;
                                }
                                this.backend.config.update(|cfg| {
                                    cfg.update_mirror_url = raw.clone();
                                });
                                this.last_seen_cfg_rev = this.backend.config.revision();
                                if raw.is_empty() {
                                    this.backend
                                        .notify_success("已恢复为官方直连 GitHub (遵循系统代理)");
                                } else {
                                    this.backend.notify_success(format!(
                                        "已保存下载镜像前缀: {raw}"
                                    ));
                                }
                                cx.notify();
                            })),
                    ),
            )
    }

    #[cfg(not(target_os = "windows"))]
    #[inline(never)]
    fn render_settings_about_and_update_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_0p5()
                            .child(
                                div()
                                    .w_full()
                                    .text_xs()
                                    .font_bold()
                                    .child(format!(
                                        "{} (v{} · Native GPUI)",
                                        loc_text("关于", "關於", "About"),
                                        env!("CARGO_PKG_VERSION")
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(rem_px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child("GitHub: ZenghuiJIA/ingchips_debug_tools · Linux 版本通过系统包管理器 (.deb) / AppImage 独立分发"),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("settings-open-release")
                                    .xsmall()
                                    .ghost()
                                    .label(loc_text("打开发布页", "開啟發布頁", "Open Releases"))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let url = "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/latest";
                                        open_external_url(url);
                                        this.backend.notify_info(
                                            "正在浏览器中打开 GitHub Release 页面",
                                        );
                                    })),
                            )
                            .child(
                                Button::new("settings-copy-repo")
                                    .xsmall()
                                    .ghost()
                                    .label(loc_text("复制仓库", "複製倉庫", "Copy URL"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases"
                                                .into(),
                                        ));
                                        this.backend.notify_info("已复制 GitHub Release 地址");
                                    })),
                            ),
                    ),
            )
    }

    fn render_quick_nav_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let query = self.nav_search_input.read(cx).value().to_lowercase();

        div()
            .id("quick-nav-backdrop")
            .absolute()
            .inset_0()
            .bg(theme.overlay)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.show_quick_nav = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .w(rem_px(840.))
                    .max_w(relative(0.92))
                    .max_h(relative(0.88))
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .gap_3()
                            .justify_between()
                            .items_center()
                            .bg(theme.background)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Icon::new(IconName::LayoutDashboard)
                                            .small()
                                            .text_color(sem.info),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_bold()
                                            .text_color(sem.info)
                                            .child("全功能模块快捷导航"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("({} 个模块)", AppTab::ALL.len())),
                                    ),
                            )
                            .child(
                                div()
                                    .w(rem_px(260.))
                                    .child(Input::new(&self.nav_search_input).small()),
                            )
                            .child(
                                Button::new("close-nav")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_quick_nav = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("quick-nav-scroll")
                            .flex_1()
                            .p_4()
                            .overflow_y_scroll()
                            .child(
                                v_flex().gap_4().children(
                                    TabCategory::ALL.iter().copied().filter_map(|cat| {
                                        let tabs: Vec<AppTab> = AppTab::ALL
                                            .iter()
                                            .copied()
                                            .filter(|t| t.category() == cat)
                                            .filter(|t| {
                                                query.is_empty()
                                                    || tr(self.locale, t.title_key())
                                                        .to_lowercase()
                                                        .contains(&query)
                                                    || tr(self.locale, t.desc_key())
                                                        .to_lowercase()
                                                        .contains(&query)
                                            })
                                            .collect();
                                        if tabs.is_empty() {
                                            return None;
                                        }
                                        Some(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    h_flex()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .w(rem_px(6.))
                                                                .h(rem_px(6.))
                                                                .rounded_full()
                                                                .bg(sem.info),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_bold()
                                                                .text_color(theme.muted_foreground)
                                                                .child(tr(
                                                                    self.locale,
                                                                    cat.title_key(),
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    h_flex().gap_2p5().flex_wrap().children(
                                                        tabs.into_iter().map(|tab| {
                                                            let active = self.current_tab == tab;
                                                            let accent =
                                                                tab.accent_color_themed(is_dark);
                                                            h_flex()
                                                                .id(("qnav-card", tab.index()))
                                                                .w(rem_px(256.))
                                                                .p_2p5()
                                                                .gap_2p5()
                                                                .items_start()
                                                                .rounded_lg()
                                                                .overflow_hidden()
                                                                .cursor_pointer()
                                                                .border_1()
                                                                .border_color(if active {
                                                                    sem.info
                                                                } else {
                                                                    theme.border
                                                                })
                                                                .bg(if active {
                                                                    theme.accent
                                                                } else {
                                                                    theme.background
                                                                })
                                                                .hover(|s| {
                                                                    s.bg(theme.accent.opacity(0.7))
                                                                        .border_color(
                                                                            sem.info.opacity(0.6),
                                                                        )
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.select_tab(tab, cx);
                                                                    },
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .p_1p5()
                                                                        .rounded_md()
                                                                        .bg(theme.secondary)
                                                                        .border_1()
                                                                        .border_color(theme.border)
                                                                        .child(
                                                                            Icon::new(tab.icon())
                                                                                .small()
                                                                                .text_color(accent),
                                                                        ),
                                                                )
                                                                .child(
                                                                    v_flex()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .gap_1()
                                                                        .child(
                                                                            h_flex()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .justify_between()
                                                                                .items_center()
                                                                                .gap_1()
                                                                                .child(
                                                                                    div()
                                                                                        .flex_1()
                                                                                        .min_w_0()
                                                                                        .overflow_hidden()
                                                                                        .truncate()
                                                                                        .text_xs()
                                                                                        .font_bold()
                                                                                        .text_color(
                                                                                            if active {
                                                                                                sem.info
                                                                                            } else {
                                                                                                theme.foreground
                                                                                            },
                                                                                        )
                                                                                        .child(tr(
                                                                                            self.locale,
                                                                                            tab.title_key(),
                                                                                        )),
                                                                                )
                                                                                .when(active, |this| {
                                                                                    this.child(
                                                                                        div()
                                                                                            .flex_shrink_0()
                                                                                            .px_1()
                                                                                            .rounded_sm()
                                                                                            .bg(sem.info.opacity(0.18))
                                                                                            .text_size(rem_px(9.))
                                                                                            .text_color(sem.info)
                                                                                            .child("当前"),
                                                                                    )
                                                                                }),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .overflow_hidden()
                                                                                .text_size(rem_px(10.5))
                                                                                .text_color(
                                                                                    theme.muted_foreground,
                                                                                )
                                                                                .child(tr(
                                                                                    self.locale,
                                                                                    tab.desc_key(),
                                                                                )),
                                                                        ),
                                                                )
                                                        }),
                                                    ),
                                                ),
                                        )
                                    }),
                                ),
                            ),
                    )
                    .child(
                        h_flex()
                            .px_4()
                            .py_2()
                            .justify_between()
                            .items_center()
                            .bg(theme.background)
                            .border_t_1()
                            .border_color(theme.border)
                            .text_size(rem_px(11.))
                            .text_color(theme.muted_foreground)
                            .child("支持随时按 Ctrl+K 呼出模块索引")
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child("按")
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_size(rem_px(10.))
                                            .child("ESC"),
                                    )
                                    .child("关闭"),
                            ),
                    ),
            )
    }

    fn render_toasts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let list: Vec<ToastItem> = self.toasts.lock().unwrap().clone();
        if list.is_empty() {
            return div().into_any_element();
        }
        v_flex()
            .absolute()
            .top(rem_px(56.))
            .right_4()
            .w(rem_px(340.))
            .gap_2()
            .children(list.into_iter().map(|item| {
                let (accent, icon): (Hsla, IconName) = match item.level {
                    ToastLevel::Success => (sem.success, IconName::CircleCheck),
                    ToastLevel::Warning => (sem.warning, IconName::TriangleAlert),
                    ToastLevel::Error => (sem.danger, IconName::TriangleAlert),
                    ToastLevel::Info => (sem.info, IconName::Info),
                };
                let tid = item.id;
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2p5()
                    .gap_2()
                    .items_center()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(accent.opacity(0.6))
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(Icon::new(icon).small().text_color(accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(item.message),
                    )
                    .child(
                        Button::new(("toast-x", tid as usize))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toasts.lock().unwrap().retain(|t| t.id != tid);
                                cx.notify();
                            })),
                    )
            }))
            .into_any_element()
    }

    fn handle_dropped_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in paths.paths() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            let path_str = path.display().to_string();
            if path_str.to_lowercase().ends_with(".hilproj.json") {
                match WorkspaceProfile::load_from_path(path) {
                    Ok(prof) => {
                        let mcu = prof.target_mcu.clone();
                        let clk = prof.swd_clock_khz;
                        let updated = self.backend.config.update(|cfg| {
                            prof.apply_to_config(cfg);
                        });
                        self.last_seen_cfg_rev = self.backend.config.revision();
                        self.backend.workspace.set_target_mcu(mcu);
                        self.backend.workspace.set_swd_clock_khz(clk);
                        self.reload_views_from_config(&updated, cx);
                        self.backend.notify_success(format!(
                            "已拖放导入并热重载工程档案 `{}`",
                            prof.project_name
                        ));
                    }
                    Err(e) => self.backend.notify_error(e),
                }
            } else if ext == "bin" || ext == "hex" {
                self.flasher
                    .update(cx, |f, cx| f.load_firmware_path(path_str.clone(), window, cx));
                self.select_tab(AppTab::Flasher, cx);
            } else if ext == "elf" || ext == "axf" || ext == "out" {
                let _ = self.backend.workspace.load_or_get_elf(path);
                self.flasher
                    .update(cx, |f, cx| f.load_firmware_path(path_str.clone(), window, cx));
                self.memory.update(cx, |m, cx| m.load_elf_file_path(path, cx));
                self.analyzer
                    .update(cx, |a, cx| a.load_file_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Memory, cx);
            } else if ext == "svd" || ext == "pack" {
                if ext == "pack" {
                    self.backend
                        .workspace
                        .set_pack_path(Some(path.to_path_buf()));
                }
                self.svd
                    .update(cx, |s, cx| s.load_svd_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Svd, cx);
            } else if ext == "map" {
                self.analyzer
                    .update(cx, |a, cx| a.load_file_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Analyzer, cx);
            } else if ext == "yaml" || ext == "yml" {
                self.sequencer
                    .update(cx, |s, cx| s.load_plan_path(path, cx));
                self.select_tab(AppTab::Sequencer, cx);
            } else {
                self.backend.notify_info(format!(
                    "已拖入文件: {} (支持自动路由 .bin/.hex/.elf/.axf/.svd/.pack/.map/.yaml/.hilproj.json)",
                    path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                ));
            }
        }
    }
}

impl Render for MainApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_system_dpi_scale = window.scale_factor();
        let theme = cx.theme();
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_action_zoom_in))
            .on_action(cx.listener(Self::on_action_zoom_out))
            .on_action(cx.listener(Self::on_action_zoom_reset))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drop(cx.listener(Self::handle_dropped_files))
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_sm()
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_header(cx))
                    .child(self.render_tab_bar(cx))
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .overflow_hidden()
                            .child(self.render_active_workspace()),
                    )
                    .child(self.render_footer(cx)),
            )
            .when(self.show_settings, |this| {
                this.child(self.render_settings_overlay(cx))
            })
            .when(self.show_quick_nav, |this| {
                this.child(self.render_quick_nav_overlay(cx))
            })
            .child(self.render_toasts(cx))
    }
}

fn open_external_url(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe")
            .arg(url)
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
}
