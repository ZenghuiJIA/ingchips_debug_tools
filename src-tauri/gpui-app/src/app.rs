use crate::{
    i18n::{loc_text, set_current_locale, tr, Locale},
    tabs::{AppTab, TabCategory},
    theme::{apply_font_size, apply_theme_preset, ThemePreset},
    views::{
        AiCopilotView, BleRfHciConsoleView, FirmwareMergerView, FirmwareResourceAnalyzerView,
        HardFaultInspectorView, HilTestSequencerView, LcdScreenMirrorView, McuProfilerView,
        MemoryInspectorView, PyocdFlasherView, RTOSTracerView, RadixCalculatorView,
        SerialTerminalView, SvdRegisterInspectorView, WaveformPlotterView,
    },
};
use gpui::{
    div, img, prelude::*, px, relative, rgb, Context, Entity, ExternalPaths, FocusHandle,
    Focusable, Hsla, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent, Subscription,
    Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    AppConfig, BackendEvent, DebugBackendMode, DesktopBackend, ToastLevel, WorkspaceProfile,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct ToastItem {
    id: u64,
    level: ToastLevel,
    message: String,
    created_at: Instant,
}

pub struct MainApp {
    pub backend: DesktopBackend,
    pub current_tab: AppTab,
    pub theme_preset: ThemePreset,
    pub locale: Locale,
    pub font_size_px: u8,
    pub show_settings: bool,
    pub show_quick_nav: bool,
    settings_w: f32,
    settings_h: f32,
    is_resizing_settings: bool,
    saved_win_size: (f32, f32),
    pending_win_size: Option<(f32, f32, Instant)>,
    last_exclusive_op: Option<String>,
    pub rss_mb: f64,
    pub trim_notice: Option<String>,
    update_status: Option<String>,
    update_checking: bool,
    nav_search_input: Entity<InputState>,
    focus_handle: FocusHandle,
    toasts: Arc<Mutex<Vec<ToastItem>>>,
    toast_dirty: Arc<AtomicBool>,
    _toast_sub_id: u64,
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
        self.backend.events.unsubscribe(self._toast_sub_id);
        if let Some((vw, vh, _)) = self.pending_win_size.take() {
            if vw >= 960.0 && vh >= 640.0 {
                let _ = AppConfig::update(|cfg| {
                    cfg.window_width = vw;
                    cfg.window_height = vh;
                });
            }
        }
    }
}

impl Focusable for MainApp {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MainApp {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = if cfg!(test) {
            AppConfig::default()
        } else {
            AppConfig::load()
        };
        let locale = Locale::from_id(&cfg.locale_id);
        set_current_locale(locale);
        let theme_preset = ThemePreset::from_id(&cfg.theme_id);
        let font_size_px = cfg.font_size_px.clamp(11, 18);
        backend.debug_probe.set_mode(cfg.debug_backend);
        apply_theme_preset(theme_preset, Some(window), cx);
        apply_font_size(font_size_px, cx);

        let metrics = backend.collect_metrics();
        let nav_search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模块名称或功能 (回车直达)..."));

        // Global Toast subscription
        let toasts: Arc<Mutex<Vec<ToastItem>>> = Arc::new(Mutex::new(Vec::new()));
        let toast_dirty = Arc::new(AtomicBool::new(false));
        let toast_id_seq = Arc::new(AtomicU64::new(1));
        let toasts_ref = Arc::clone(&toasts);
        let toast_dirty_ref = Arc::clone(&toast_dirty);
        let toast_sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::Toast { level, message } = ev {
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
        });

        let nav_sub = cx.subscribe_in(&nav_search_input, window, |this, input, ev: &InputEvent, _window, cx| {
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
        });

        let terminal = cx.new(|cx| SerialTerminalView::new(backend.clone(), locale, window, cx));
        let plotter = cx.new(|cx| WaveformPlotterView::new(backend.clone(), locale, window, cx));
        let ble_rf = cx.new(|cx| BleRfHciConsoleView::new(backend.clone(), cx));
        let flasher = cx.new(|cx| PyocdFlasherView::new(backend.clone(), window, cx));
        let merger = cx.new(|cx| FirmwareMergerView::new(backend.clone(), window, cx));
        let analyzer = cx.new(|_| FirmwareResourceAnalyzerView::new(backend.clone()));
        let svd = cx.new(|cx| SvdRegisterInspectorView::new(backend.clone(), window, cx));
        let rtos = cx.new(|_| RTOSTracerView::new(backend.clone()));
        let lcd = cx.new(|cx| LcdScreenMirrorView::new(backend.clone(), window, cx));
        let hardfault = cx.new(|_| HardFaultInspectorView::new(backend.clone()));
        let memory = cx.new(|cx| MemoryInspectorView::new(backend.clone(), window, cx));
        let profiler = cx.new(|_| McuProfilerView::new(backend.clone()));
        let sequencer = cx.new(|cx| HilTestSequencerView::new(backend.clone(), window, cx));
        let calculator = cx.new(|cx| RadixCalculatorView::new(window, cx));
        let ai = cx.new(|cx| AiCopilotView::new(backend.clone(), window, cx));

        // Lightweight toast expiry + RAM refresh loop
        cx.spawn(async move |this, cx| {
            let mut ticks: u32 = 0;
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                ticks = ticks.wrapping_add(1);
                let ok = this
                    .update(cx, |app, cx| {
                        let mut changed = app.toast_dirty.swap(false, Ordering::AcqRel);
                        {
                            let mut list = app.toasts.lock().unwrap();
                            let before = list.len();
                            list.retain(|t| t.created_at.elapsed() < Duration::from_millis(3400));
                            if list.len() != before {
                                changed = true;
                            }
                        }
                        // Debounced window-size persistence on background thread (never in render)
                        if let Some((vw, vh, ts)) = app.pending_win_size {
                            if ts.elapsed() >= Duration::from_secs(1) {
                                app.pending_win_size = None;
                                std::thread::spawn(move || {
                                    let _ = AppConfig::update(|cfg| {
                                        cfg.window_width = vw;
                                        cfg.window_height = vh;
                                    });
                                });
                            }
                        }
                        let cur_exclusive = app.backend.debug_probe.active_exclusive_operation();
                        if cur_exclusive != app.last_exclusive_op {
                            app.last_exclusive_op = cur_exclusive;
                            changed = true;
                        }
                        // Refresh RAM every ~5s (42 * 120ms)
                        if ticks % 42 == 0 {
                            app.rss_mb = app.backend.collect_metrics().total_rss_mb;
                            app.trim_notice = None;
                            changed = true;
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

        Self {
            backend,
            current_tab: AppTab::Terminal,
            theme_preset,
            locale,
            font_size_px,
            show_settings: false,
            show_quick_nav: false,
            settings_w: 720.0,
            settings_h: 640.0,
            is_resizing_settings: false,
            saved_win_size: (cfg.window_width, cfg.window_height),
            pending_win_size: None,
            last_exclusive_op: None,
            rss_mb: metrics.total_rss_mb,
            trim_notice: None,
            update_status: None,
            update_checking: false,
            nav_search_input,
            focus_handle: cx.focus_handle(),
            toasts,
            toast_dirty,
            _toast_sub_id: toast_sub_id,
            _subscriptions: vec![nav_sub],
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

    fn persist_config(&self) {
        if cfg!(test) {
            return;
        }
        let theme_id = self.theme_preset.as_id().to_string();
        let locale_id = self.locale.as_id().to_string();
        let font_size_px = self.font_size_px;
        let debug_backend = self.backend.debug_probe.mode();
        let (win_w, win_h) = self.saved_win_size;
        std::thread::spawn(move || {
            let _ = AppConfig::update(|cfg| {
                cfg.theme_id = theme_id;
                cfg.locale_id = locale_id;
                cfg.font_size_px = font_size_px;
                cfg.debug_backend = debug_backend;
                if win_w >= 960.0 && win_h >= 640.0 {
                    cfg.window_width = win_w;
                    cfg.window_height = win_h;
                }
            });
        });
    }

    fn reload_views_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        self.terminal.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        self.flasher.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        self.memory.update(cx, |v, cx| v.reload_from_config(cfg, cx));
        cx.notify();
    }

    pub fn select_tab(&mut self, tab: AppTab, cx: &mut Context<Self>) {
        self.current_tab = tab;
        self.show_quick_nav = false;
        self.plotter.update(cx, |p, cx| {
            p.set_visible(tab == AppTab::Plotter);
            cx.notify();
        });
        cx.notify();
    }

    pub fn set_theme(&mut self, preset: ThemePreset, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_preset = preset;
        apply_theme_preset(preset, Some(window), cx);
        self.persist_config();
        cx.notify();
    }

    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        self.locale = locale;
        set_current_locale(locale);
        self.terminal.update(cx, |v, cx| {
            v.set_locale(locale, cx);
            cx.notify();
        });
        self.plotter.update(cx, |v, cx| {
            v.set_locale(locale);
            cx.notify();
        });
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
        self.persist_config();
        cx.notify();
    }

    pub fn refresh_metrics(&mut self, cx: &mut Context<Self>) {
        self.rss_mb = self.backend.collect_metrics().total_rss_mb;
        self.trim_notice = Some("已刷新".into());
        cx.notify();
    }

    pub fn set_font_size(&mut self, size_px: u8, cx: &mut Context<Self>) {
        self.font_size_px = size_px.clamp(11, 18);
        apply_font_size(self.font_size_px, cx);
        self.persist_config();
        cx.notify();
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
        } else if ctrl && ks.key.eq_ignore_ascii_case("f") && self.current_tab == AppTab::Terminal {
            self.terminal.update(cx, |v, cx| v.focus_active_search(window, cx));
        } else if ctrl && ks.key.len() == 1 {
            if let Some(digit) = ks.key.chars().next().and_then(|c| c.to_digit(10)) {
                if (1..=9).contains(&digit) {
                    if let Some(&tab) = AppTab::ALL.get((digit - 1) as usize) {
                        self.select_tab(tab, cx);
                    }
                }
            }
        } else if ks.key == "escape" {
            if self.show_quick_nav || self.show_settings {
                self.show_quick_nav = false;
                self.show_settings = false;
                cx.notify();
            }
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let active_count = self
            .terminal
            .read(cx)
            .active_connection_count()
            .max(self.backend.serial.active_ports().len() + self.backend.network.active_count());
        let under_budget = self.rss_mb < 100.0;
        let emerald: Hsla = rgb(0x10b981).into();
        let amber: Hsla = rgb(0xf59e0b).into();
        let cyan: Hsla = rgb(0x06b6d4).into();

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
            // Left: Brand + Live Hardware Status + Memory Budget Pill
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                img("brand/logo.png")
                                    .w(px(34.))
                                    .h(px(34.))
                                    .rounded_lg(),
                            )
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().text_sm().font_bold().child(tr(self.locale, "app_title"))),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(6.))
                                                    .h(px(6.))
                                                    .rounded_full()
                                                    .bg(if active_count > 0 { emerald } else { theme.muted_foreground }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(if active_count > 0 {
                                                        format!("{} · {} 串口已连接", tr(self.locale, "hardware_online"), active_count)
                                                    } else {
                                                        tr(self.locale, "waiting_hardware").to_string()
                                                    }),
                                            ),
                                    ),
                            ),
                    )
                    // Vertical Divider + Live Memory Budget Pill (< 100MB constraint)
                    .child(div().w(px(1.)).h(px(22.)).bg(theme.border))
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
                                    .w(px(7.))
                                    .h(px(7.))
                                    .rounded_full()
                                    .bg(if under_budget { emerald } else { amber }),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child("RAM:"))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(if under_budget { emerald } else { amber })
                                    .child(format!("{:.1} MB", self.rss_mb)),
                            )
                            .child(div().text_size(px(10.)).text_color(theme.muted_foreground).child("/ 100MB"))
                            .when_some(self.trim_notice.clone(), |this, note| {
                                this.child(div().text_size(px(10.)).text_color(cyan).child(format!("({})", note)))
                            }),
                    )
                    .when_some(self.backend.debug_probe.active_exclusive_operation(), |this, op| {
                        this.child(
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_1()
                                .items_center()
                                .rounded_md()
                                .bg(amber.opacity(0.14))
                                .border_1()
                                .border_color(amber.opacity(0.45))
                                .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(amber))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(amber)
                                        .child(format!("SWD 独占: {}", op)),
                                ),
                        )
                    }),
            )
            // Right: Active Connections + Theme + Locale + Settings
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(if active_count > 0 {
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .bg(emerald.opacity(0.14))
                            .border_1()
                            .border_color(emerald.opacity(0.4))
                            .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(emerald))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(emerald)
                                    .child(format!("{} 会话在线", active_count)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child("无活动连接")
                            .into_any_element()
                    })
                    .child(
                        Button::new("hdr-theme")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Palette)
                            .label(self.theme_preset.palette().name)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = this.theme_preset.next();
                                this.set_theme(next, window, cx);
                            })),
                    )
                    .child(
                        Button::new("hdr-locale")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Globe)
                            .label(self.locale.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = this.locale.next();
                                this.set_locale(next, cx);
                            })),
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
        let cyan: Hsla = rgb(0x06b6d4).into();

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
                        let accent = tab.accent_color();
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
                            .bg(if active { theme.accent } else { theme.transparent })
                            .hover(|s| s.bg(theme.accent.opacity(0.65)))
                            .text_xs()
                            .font_semibold()
                            .text_color(if active { accent } else { theme.muted_foreground })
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
                            .child(Icon::new(IconName::LayoutDashboard).xsmall().text_color(cyan))
                            .child(div().text_xs().font_semibold().text_color(cyan).child(tr(self.locale, "quick_nav")))
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_size(px(9.5))
                                    .text_color(theme.muted_foreground)
                                    .child("Ctrl+K"),
                            ),
                    )
                    .child(
                        div()
                            .pr_1()
                            .text_size(px(10.5))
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
                if self.backend.bridge.is_mcp_shared() { "共享" } else { "独占锁定" }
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
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(os_arch)
                    .child("•")
                    .child(concat!("AI-HIL v", env!("CARGO_PKG_VERSION"), " (GPUI)"))
                    .child("•")
                    .child(format!("SWD: {}", self.backend.debug_probe.mode().short_badge()))
                    .child("•")
                    .child(format!("串口: {} · 网络: {}", active_serials, active_net))
                    .child("•")
                    .child(bridge_label),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.muted_foreground)
                    .child("Ctrl+K 导航 · Ctrl+, 设置 · Ctrl+1~9 切页"),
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
        let theme = cx.theme();
        let blue: Hsla = rgb(0x3b82f6).into();
        let emerald: Hsla = rgb(0x10b981).into();
        let is_dark = self.theme_preset.palette().is_dark;

        div()
            .id("settings-backdrop")
            .absolute()
            .inset_0()
            .bg(Hsla::from(rgb(0x000000)).opacity(0.65))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if !this.is_resizing_settings {
                    return;
                }
                let vp = window.viewport_size();
                let vw: f32 = vp.width.into();
                let vh: f32 = vp.height.into();
                let mx: f32 = ev.position.x.into();
                let my: f32 = ev.position.y.into();
                // Centered modal: width = 2 * (mx - vw/2), height = 2 * (my - vh/2)
                this.settings_w = ((mx - vw * 0.5) * 2.0).clamp(520.0, (vw * 0.94).max(520.0));
                this.settings_h = ((my - vh * 0.5) * 2.0).clamp(420.0, (vh * 0.92).max(420.0));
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
                    .w(px(self.settings_w))
                    .h(px(self.settings_h))
                    .max_w(relative(0.94))
                    .max_h(relative(0.92))
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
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
                            .bg(theme.background)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(32.))
                                            .h(px(32.))
                                            .rounded_lg()
                                            .bg(blue.opacity(0.14))
                                            .border_1()
                                            .border_color(blue.opacity(0.3))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(Icon::new(IconName::Settings).small().text_color(blue)),
                                    )
                                    .child(
                                        v_flex()
                                            .child(div().text_sm().font_semibold().child("全局设置与高级引擎配置"))
                                            .child(div().text_xs().text_color(theme.muted_foreground).child("拖动右下角 ↘ 可自由调整窗口大小 · 语言 / 主题 / 字号 / Debug 后端")),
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
                                            .label(if self.settings_w > 820.0 { "标准尺寸" } else { "宽屏展开" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.settings_w > 820.0 {
                                                    this.settings_w = 720.0;
                                                    this.settings_h = 640.0;
                                                } else {
                                                    this.settings_w = 960.0;
                                                    this.settings_h = 760.0;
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
                    // Modal Body (proper scroll wrapper so sections never squash/overlap)
                    .child(
                        div()
                            .id("settings-body-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .p_5()
                                    .gap_4()
                                    // 1. Language 3-column selector
                                    .child(
                                        v_flex()
                                            .flex_shrink_0()
                                            .gap_2()
                                            .child(div().text_xs().font_semibold().text_color(theme.muted_foreground).child("界面语言 (Language)"))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .children([Locale::ZhCn, Locale::ZhTw, Locale::En].into_iter().enumerate().map(|(i, loc)| {
                                                let active = self.locale == loc;
                                                h_flex()
                                                    .id(("lang-opt", i))
                                                    .flex_1()
                                                    .py_2()
                                                    .justify_center()
                                                    .items_center()
                                                    .rounded_lg()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if active { blue } else { theme.border })
                                                    .bg(if active { blue.opacity(0.16) } else { theme.background })
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(if active { blue } else { theme.foreground })
                                                    .on_click(cx.listener(move |this, _, _, cx| this.set_locale(loc, cx)))
                                                    .child(loc.native_name())
                                            })),
                                    ),
                            )
                            // 2. Dark / Light quick toggle + 9 Theme Swatch Cards
                            .child(
                                v_flex()
                                    .gap_2p5()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(div().text_xs().font_semibold().text_color(theme.muted_foreground).child("外观模式与主题预设 (9 套)"))
                                            .child(
                                                h_flex()
                                                    .p_0p5()
                                                    .gap_1()
                                                    .rounded_lg()
                                                    .bg(theme.background)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .child({
                                                        let b = Button::new("mode-dark")
                                                            .xsmall()
                                                            .icon(IconName::Moon)
                                                            .label("深色")
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                if !this.theme_preset.palette().is_dark {
                                                                    this.set_theme(ThemePreset::DarkSlate, window, cx);
                                                                }
                                                            }));
                                                        if is_dark { b.primary() } else { b.ghost() }
                                                    })
                                                    .child({
                                                        let b = Button::new("mode-light")
                                                            .xsmall()
                                                            .icon(IconName::Sun)
                                                            .label("浅色")
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                if this.theme_preset.palette().is_dark {
                                                                    this.set_theme(ThemePreset::LightWhite, window, cx);
                                                                }
                                                            }));
                                                        if !is_dark { b.primary() } else { b.ghost() }
                                                    })
                                                    .child(div().px_1().text_size(px(10.)).text_color(theme.muted_foreground).child(if is_dark { "DARK" } else { "LIGHT" })),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .flex_wrap()
                                            .children(ThemePreset::ALL.iter().copied().enumerate().map(|(i, preset)| {
                                                let pal = preset.palette();
                                                let selected = self.theme_preset == preset;
                                                v_flex()
                                                    .id(("theme-swatch", i))
                                                    .w(px(172.))
                                                    .p_2p5()
                                                    .gap_2()
                                                    .rounded_lg()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if selected { emerald } else { theme.border })
                                                    .bg(if selected { theme.accent } else { theme.background })
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.set_theme(preset, window, cx);
                                                    }))
                                                    // Triple color swatch strip
                                                    .child(
                                                        h_flex()
                                                            .w_full()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .child(div().w(px(14.)).h(px(14.)).rounded_full().bg(rgb(pal.accent)))
                                                            .child(div().w(px(12.)).h(px(12.)).rounded_sm().border_1().border_color(theme.border).bg(rgb(pal.card_bg)))
                                                            .child(div().w(px(12.)).h(px(12.)).rounded_sm().border_1().border_color(theme.border).bg(rgb(pal.bg)))
                                                            .child(div().flex_1())
                                                            .child(
                                                                div()
                                                                    .px_1()
                                                                    .rounded_sm()
                                                                    .bg(theme.secondary)
                                                                    .text_size(px(9.))
                                                                    .text_color(theme.muted_foreground)
                                                                    .child(if pal.is_dark { "DARK" } else { "LIGHT" }),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .items_center()
                                                            .child(div().text_xs().font_medium().child(pal.name))
                                                            .when(selected, |this| this.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(emerald))),
                                                    )
                                            })),
                                    ),
                            )
                            // 3. Font Size stepper
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .p_2p5()
                                    .rounded_lg()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(div().text_xs().font_medium().child(format!("界面基础字号: {}px", self.font_size_px)))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(Button::new("font-dec").xsmall().label("A-").on_click(cx.listener(|this, _, _, cx| {
                                                let next = this.font_size_px.saturating_sub(1).max(11);
                                                this.set_font_size(next, cx);
                                            })))
                                            .child(Button::new("font-inc").xsmall().label("A+").on_click(cx.listener(|this, _, _, cx| {
                                                let next = (this.font_size_px + 1).min(18);
                                                this.set_font_size(next, cx);
                                            }))),
                                    ),
                            )
                            // 4. Advanced Settings: Debug Probe Backend Engine (PyOCD vs probe-rs Hybrid)
                            .child({
                                let cur_mode = self.backend.debug_probe.mode();
                                let amber: Hsla = rgb(0xf59e0b).into();
                                v_flex()
                                    .flex_shrink_0()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1()
                                            .child(div().text_xs().font_semibold().text_color(theme.muted_foreground).child("高级设置 · Debug 探针后端引擎"))
                                            .child(div().text_size(px(10.5)).text_color(amber).child("probe-rs 模式下 Flash 烧录自动回退 PyOCD")),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_2()
                                            .children([DebugBackendMode::PyOcd, DebugBackendMode::ProbeRsHybrid].into_iter().enumerate().map(|(i, mode)| {
                                                let active = cur_mode == mode;
                                                h_flex()
                                                    .id(("dbg-backend-opt", i))
                                                    .flex_shrink_0()
                                                    .w_full()
                                                    .p_3()
                                                    .gap_3()
                                                    .items_center()
                                                    .justify_between()
                                                    .rounded_lg()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if active { emerald } else { theme.border })
                                                    .bg(if active { emerald.opacity(0.12) } else { theme.background })
                                                    .hover(|s| s.border_color(emerald.opacity(0.65)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.backend.debug_probe.set_mode(mode);
                                                        this.persist_config();
                                                        this.backend.notify_success(format!("已切换 Debug 探针后端: {}", mode.label()));
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .gap_1()
                                                            .child(div().w_full().text_xs().font_bold().text_color(if active { emerald } else { theme.foreground }).child(mode.label()))
                                                            .child(div().w_full().text_size(px(11.)).text_color(theme.muted_foreground).child(mode.description())),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_2p5()
                                                            .py_1()
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(if active { emerald } else { theme.border })
                                                            .bg(if active { emerald.opacity(0.18) } else { theme.secondary })
                                                            .text_size(px(11.))
                                                            .font_semibold()
                                                            .text_color(if active { emerald } else { theme.muted_foreground })
                                                            .child(if active { "● 已启用" } else { "○ 启用" }),
                                                    )
                                            })),
                                    )
                            })
                            // 5. About & Update Checker (UpdateManager)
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
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .gap_0p5()
                                                    .child(div().w_full().text_xs().font_bold().child(format!(
                                                        "{} (v{} · Native GPUI)",
                                                        loc_text("关于与版本更新", "關於與版本更新", "About & Updates"),
                                                        env!("CARGO_PKG_VERSION")
                                                    )))
                                                    .child(div().w_full().truncate().text_size(px(10.5)).text_color(theme.muted_foreground).child(
                                                        self.update_status
                                                            .clone()
                                                            .unwrap_or_else(|| "GitHub: ZenghuiJIA/ingchips_debug_tools".into()),
                                                    )),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(
                                                        Button::new("settings-check-upd")
                                                            .xsmall()
                                                            .primary()
                                                            .disabled(self.update_checking)
                                                            .label(if self.update_checking {
                                                                loc_text("检查中...", "檢查中...", "Checking...")
                                                            } else {
                                                                loc_text("检查更新", "檢查更新", "Check Updates")
                                                            })
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                if this.update_checking {
                                                                    return;
                                                                }
                                                                this.update_checking = true;
                                                                this.update_status = Some("正在检查 GitHub 最新 Release...".into());
                                                                let backend = this.backend.clone();
                                                                cx.notify();
                                                                cx.spawn(async move |view, cx| {
                                                                    let result: Result<String, String> = cx
                                                                        .background_executor()
                                                                        .spawn(async move {
                                                                            let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
                                                                            let mut cmd = std::process::Command::new(curl_bin);
                                                                            cmd.args([
                                                                                "-fsSL",
                                                                                "--max-time",
                                                                                "5",
                                                                                "-H",
                                                                                "User-Agent: ai-hil-debugger",
                                                                                "https://api.github.com/repos/ZenghuiJIA/ingchips_debug_tools/releases/latest",
                                                                            ]);
                                                                            #[cfg(windows)]
                                                                            {
                                                                                use std::os::windows::process::CommandExt;
                                                                                cmd.creation_flags(0x0800_0000);
                                                                            }
                                                                            let out = cmd.output();
                                                                            let current_ver = env!("CARGO_PKG_VERSION");
                                                                            match out {
                                                                                Ok(o) if o.status.success() => {
                                                                                    let body = String::from_utf8_lossy(&o.stdout);
                                                                                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) {
                                                                                        if let Some(tag) = val.get("tag_name").and_then(|v| v.as_str()) {
                                                                                            match (parse_semver_tuple(tag), parse_semver_tuple(current_ver)) {
                                                                                                (Some(remote), Some(local)) if remote > local => {
                                                                                                    return Ok(format!("发现新版本: {} (当前 v{})", tag, current_ver));
                                                                                                }
                                                                                                (Some(remote), Some(local)) if remote == local => {
                                                                                                    return Ok(format!("当前已是最新版本 ({})", tag));
                                                                                                }
                                                                                                (Some(remote), Some(local)) if remote < local => {
                                                                                                    return Ok(format!("当前版本 v{} 已领先于远端发布 ({})", current_ver, tag));
                                                                                                }
                                                                                                _ => {
                                                                                                    if tag.trim_start_matches('v') == current_ver {
                                                                                                        return Ok(format!("当前已是最新版本 ({})", tag));
                                                                                                    }
                                                                                                    return Ok(format!("远端发布版本: {} (当前 v{})", tag, current_ver));
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                    Ok(format!("当前版本 v{} (未发布更新标签)", current_ver))
                                                                                }
                                                                                _ => Err("无法连接 GitHub API，请检查网络或手动访问仓库 Release".into()),
                                                                            }
                                                                        })
                                                                        .await;
                                                                    let _ = view.update(cx, |app, cx| {
                                                                        app.update_checking = false;
                                                                        match result {
                                                                            Ok(msg) => {
                                                                                app.update_status = Some(msg.clone());
                                                                                backend.notify_success(msg);
                                                                            }
                                                                            Err(err) => {
                                                                                app.update_status = Some(err.clone());
                                                                                backend.notify_warn(err);
                                                                            }
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                })
                                                                .detach();
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new("settings-open-release")
                                                            .xsmall()
                                                            .ghost()
                                                            .label(loc_text("打开发布页", "開啟發布頁", "Open Releases"))
                                                            .on_click(cx.listener(|this, _, _, _| {
                                                                let url = "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/latest";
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
                                                                this.backend.notify_info("正在浏览器中打开 GitHub Release 页面");
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new("settings-copy-repo")
                                                            .xsmall()
                                                            .ghost()
                                                            .label(loc_text("复制仓库", "複製倉庫", "Copy URL"))
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                                    "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases".into(),
                                                                ));
                                                                this.backend.notify_info("已复制 GitHub Release 地址");
                                                            })),
                                                    ),
                                            ),
                                    ),
                            )
                            // 6. Portable Workspace Profile (.hilproj.json) Import / Export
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
                                                    .child(div().w_full().text_xs().font_bold().child("板级工程档案 (.hilproj.json)"))
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .truncate()
                                                            .text_size(px(10.5))
                                                            .text_color(theme.muted_foreground)
                                                            .child("一键导出/导入串口参数、历史指令、高亮规则、最近固件与 Live Watch 变量"),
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
                                                                let cfg = AppConfig::load();
                                                                let prof = WorkspaceProfile::from_config(&cfg, "AI-HIL-Board", "ing9188xx");
                                                                let backend = this.backend.clone();
                                                                cx.spawn(async move |_view, cx| {
                                                                    let res = cx
                                                                        .background_executor()
                                                                        .spawn(async move {
                                                                            let p = rfd::FileDialog::new()
                                                                                .add_filter("HIL Workspace Profile", &["json"])
                                                                                .set_file_name("board.hilproj.json")
                                                                                .save_file()?;
                                                                            Some((p.clone(), prof.save_to_path(&p)))
                                                                        })
                                                                        .await;
                                                                    if let Some((p, r)) = res {
                                                                        match r {
                                                                            Ok(()) => backend.notify_success(format!("工程档案已导出: {}", p.display())),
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
                                                                    let res = cx
                                                                        .background_executor()
                                                                        .spawn(async move {
                                                                            let p = rfd::FileDialog::new()
                                                                                .add_filter("HIL Workspace Profile", &["json"])
                                                                                .pick_file()?;
                                                                            let prof = WorkspaceProfile::load_from_path(&p);
                                                                            Some((p, prof))
                                                                        })
                                                                        .await;
                                                                    if let Some((p, r)) = res {
                                                                        match r {
                                                                            Ok(prof) => {
                                                                                let mut cfg = AppConfig::load();
                                                                                prof.apply_to_config(&mut cfg);
                                                                                let _ = cfg.save();
                                                                                let _ = view.update(cx, |app, cx| {
                                                                                    app.reload_views_from_config(&cfg, cx);
                                                                                });
                                                                                backend.notify_success(format!(
                                                                                    "已导入工程 `{}` ({}) 并热重载至所有页面",
                                                                                    prof.project_name,
                                                                                    p.file_name().and_then(|s| s.to_str()).unwrap_or("profile")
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
                            ),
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
                            .bg(theme.background)
                            .border_t_1()
                            .border_color(theme.border)
                            .child(
                                Button::new("settings-reset")
                                    .xsmall()
                                    .ghost()
                                    .label("恢复默认设置")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.backend.debug_probe.set_mode(DebugBackendMode::PyOcd);
                                        this.set_font_size(13, cx);
                                        this.set_locale(Locale::ZhCn, cx);
                                        this.set_theme(ThemePreset::DarkSlate, window, cx);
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
                                            .text_color(theme.muted_foreground)
                                            .hover(|s| s.text_color(theme.primary).bg(theme.accent))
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

    fn render_quick_nav_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let query = self.nav_search_input.read(cx).value().to_lowercase();

        div()
            .id("quick-nav-backdrop")
            .absolute()
            .inset_0()
            .bg(Hsla::from(rgb(0x000000)).opacity(0.72))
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
                    .w(px(840.))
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
                    // Modal Header with Search Filter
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
                                    .child(Icon::new(IconName::LayoutDashboard).small().text_color(cyan))
                                    .child(div().text_sm().font_bold().text_color(cyan).child("全功能模块快捷导航"))
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!("({} 个模块)", AppTab::ALL.len()))),
                            )
                            .child(div().w(px(260.)).child(Input::new(&self.nav_search_input).small()))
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
                    // Categorized 3-column Card Grid
                    .child(
                        div()
                            .id("quick-nav-scroll")
                            .flex_1()
                            .p_4()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_4()
                                    .children(TabCategory::ALL.iter().copied().filter_map(|cat| {
                                        let tabs: Vec<AppTab> = AppTab::ALL
                                            .iter()
                                            .copied()
                                            .filter(|t| t.category() == cat)
                                            .filter(|t| {
                                                query.is_empty()
                                                    || tr(self.locale, t.title_key()).to_lowercase().contains(&query)
                                                    || tr(self.locale, t.desc_key()).to_lowercase().contains(&query)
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
                                                        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(cyan))
                                                        .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child(tr(self.locale, cat.title_key()))),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2p5()
                                                        .flex_wrap()
                                                        .children(tabs.into_iter().map(|tab| {
                                                            let active = self.current_tab == tab;
                                                            let accent = tab.accent_color();
                                                            h_flex()
                                                                .id(("qnav-card", tab.index()))
                                                                .w(px(256.))
                                                                .p_2p5()
                                                                .gap_2p5()
                                                                .items_start()
                                                                .rounded_lg()
                                                                .overflow_hidden()
                                                                .cursor_pointer()
                                                                .border_1()
                                                                .border_color(if active { cyan } else { theme.border })
                                                                .bg(if active { theme.accent } else { theme.background })
                                                                .hover(|s| s.bg(theme.accent.opacity(0.7)).border_color(cyan.opacity(0.6)))
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.select_tab(tab, cx);
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .p_1p5()
                                                                        .rounded_md()
                                                                        .bg(theme.secondary)
                                                                        .border_1()
                                                                        .border_color(theme.border)
                                                                        .child(Icon::new(tab.icon()).small().text_color(accent)),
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
                                                                                        .text_color(if active { cyan } else { theme.foreground })
                                                                                        .child(tr(self.locale, tab.title_key())),
                                                                                )
                                                                                .when(active, |this| {
                                                                                    this.child(
                                                                                        div()
                                                                                            .flex_shrink_0()
                                                                                            .px_1()
                                                                                            .rounded_sm()
                                                                                            .bg(cyan.opacity(0.18))
                                                                                            .text_size(px(9.))
                                                                                            .text_color(cyan)
                                                                                            .child("当前"),
                                                                                    )
                                                                                }),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .overflow_hidden()
                                                                                .text_size(px(10.5))
                                                                                .text_color(theme.muted_foreground)
                                                                                .child(tr(self.locale, tab.desc_key())),
                                                                        ),
                                                                )
                                                        })),
                                                ),
                                        )
                                    })),
                            ),
                    )
                    // Footer Hint
                    .child(
                        h_flex()
                            .px_4()
                            .py_2()
                            .justify_between()
                            .items_center()
                            .bg(theme.background)
                            .border_t_1()
                            .border_color(theme.border)
                            .text_size(px(11.))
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
                                            .text_size(px(10.))
                                            .child("ESC"),
                                    )
                                    .child("关闭"),
                            ),
                    ),
            )
    }
    fn render_toasts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let list: Vec<ToastItem> = self.toasts.lock().unwrap().clone();
        if list.is_empty() {
            return div().into_any_element();
        }
        v_flex()
            .absolute()
            .top(px(56.))
            .right_4()
            .w(px(340.))
            .gap_2()
            .children(list.into_iter().map(|item| {
                let (accent, icon): (Hsla, IconName) = match item.level {
                    ToastLevel::Success => (rgb(0x10b981).into(), IconName::CircleCheck),
                    ToastLevel::Warning => (rgb(0xf59e0b).into(), IconName::TriangleAlert),
                    ToastLevel::Error => (rgb(0xf43f5e).into(), IconName::TriangleAlert),
                    ToastLevel::Info => (rgb(0x38bdf8).into(), IconName::Info),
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
                    .child(div().flex_shrink_0().child(Icon::new(icon).small().text_color(accent)))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_xs().text_color(theme.foreground).child(item.message))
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
    fn handle_dropped_files(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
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
                        let mut cfg = AppConfig::load();
                        prof.apply_to_config(&mut cfg);
                        let _ = cfg.save();
                        self.reload_views_from_config(&cfg, cx);
                        self.backend.notify_success(format!("已拖放导入并热重载工程档案 `{}`", prof.project_name));
                    }
                    Err(e) => self.backend.notify_error(e),
                }
            } else if ext == "bin" || ext == "hex" {
                self.flasher.update(cx, |f, cx| f.load_firmware_path(path_str.clone(), window, cx));
                self.select_tab(AppTab::Flasher, cx);
            } else if ext == "elf" || ext == "axf" || ext == "out" {
                self.flasher.update(cx, |f, cx| f.load_firmware_path(path_str.clone(), window, cx));
                self.memory.update(cx, |m, cx| m.load_elf_file_path(path, cx));
                self.analyzer.update(cx, |a, cx| a.load_file_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Memory, cx);
            } else if ext == "svd" || ext == "pack" {
                self.svd.update(cx, |s, cx| s.load_svd_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Svd, cx);
            } else if ext == "map" {
                self.analyzer.update(cx, |a, cx| a.load_file_path(path.to_path_buf(), cx));
                self.select_tab(AppTab::Analyzer, cx);
            } else if ext == "yaml" || ext == "yml" {
                self.sequencer.update(cx, |s, cx| s.load_plan_path(path, cx));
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
        let theme = cx.theme();
        let vp = window.viewport_size();
        if !cfg!(test) {
            let vw = f32::from(vp.width);
            let vh = f32::from(vp.height);
            if vw >= 960.0
                && vh >= 640.0
                && ((self.saved_win_size.0 - vw).abs() > 24.0
                    || (self.saved_win_size.1 - vh).abs() > 24.0)
            {
                self.saved_win_size = (vw, vh);
                self.pending_win_size = Some((vw, vh, Instant::now()));
            }
        }
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drop(cx.listener(Self::handle_dropped_files))
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(self.font_size_px as f32))
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_header(cx))
                    .child(self.render_tab_bar(cx))
                    .child(div().flex_1().w_full().overflow_hidden().child(self.render_active_workspace()))
                    .child(self.render_footer(cx)),
            )
            .when(self.show_settings, |this| this.child(self.render_settings_overlay(cx)))
            .when(self.show_quick_nav, |this| this.child(self.render_quick_nav_overlay(cx)))
            .child(self.render_toasts(cx))
    }
}

fn parse_semver_tuple(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}
