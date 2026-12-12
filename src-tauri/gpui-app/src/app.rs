use crate::{
    i18n::{tr, Locale},
    tabs::{AppTab, TabCategory},
    theme::{apply_theme_preset, ThemePreset},
    views::{
        AiCopilotView, BleRfHciConsoleView, FirmwareMergerView, FirmwareResourceAnalyzerView,
        HardFaultInspectorView, HilTestSequencerView, LcdScreenMirrorView, McuProfilerView,
        MemoryInspectorView, PyocdFlasherView, RTOSTracerView, RadixCalculatorView,
        SerialTerminalView, SvdRegisterInspectorView, WaveformPlotterView,
    },
};
use gpui::{
    div, img, prelude::*, px, rgb, Context, Entity, FocusHandle, Focusable, Hsla, KeyDownEvent,
    Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;

pub struct MainApp {
    pub backend: DesktopBackend,
    pub current_tab: AppTab,
    pub theme_preset: ThemePreset,
    pub locale: Locale,
    pub font_size_px: u8,
    pub show_settings: bool,
    pub show_quick_nav: bool,
    pub rss_mb: f64,
    pub trim_notice: Option<String>,
    nav_search_input: Entity<InputState>,
    focus_handle: FocusHandle,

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

impl Focusable for MainApp {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MainApp {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let locale = Locale::ZhCn;
        let theme_preset = ThemePreset::DarkSlate;
        apply_theme_preset(theme_preset, Some(window), cx);

        let metrics = backend.collect_metrics();
        let nav_search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模块名称或功能..."));

        let terminal = cx.new(|cx| SerialTerminalView::new(backend.clone(), locale, window, cx));
        let plotter = cx.new(|cx| WaveformPlotterView::new(backend.clone(), locale, cx));
        let ble_rf = cx.new(|_| BleRfHciConsoleView::new(backend.clone()));
        let flasher = cx.new(|_| PyocdFlasherView::new(backend.clone()));
        let merger = cx.new(|_| FirmwareMergerView::new());
        let analyzer = cx.new(|_| FirmwareResourceAnalyzerView::new());
        let svd = cx.new(|_| SvdRegisterInspectorView::new(backend.clone()));
        let rtos = cx.new(|_| RTOSTracerView::new());
        let lcd = cx.new(|_| LcdScreenMirrorView::new());
        let hardfault = cx.new(|_| HardFaultInspectorView::new(backend.clone()));
        let memory = cx.new(|_| MemoryInspectorView::new());
        let profiler = cx.new(|_| McuProfilerView::new());
        let sequencer = cx.new(|_| HilTestSequencerView::new());
        let calculator = cx.new(|cx| RadixCalculatorView::new(window, cx));
        let ai = cx.new(|_| AiCopilotView::new(backend.clone()));

        Self {
            backend,
            current_tab: AppTab::Terminal,
            theme_preset,
            locale,
            font_size_px: 13,
            show_settings: false,
            show_quick_nav: false,
            rss_mb: metrics.total_rss_mb,
            trim_notice: None,
            nav_search_input,
            focus_handle: cx.focus_handle(),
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

    pub fn select_tab(&mut self, tab: AppTab, cx: &mut Context<Self>) {
        self.current_tab = tab;
        self.show_quick_nav = false;
        cx.notify();
    }

    pub fn set_theme(&mut self, preset: ThemePreset, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_preset = preset;
        apply_theme_preset(preset, Some(window), cx);
        cx.notify();
    }

    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        self.locale = locale;
        self.terminal.update(cx, |v, cx| {
            v.set_locale(locale);
            cx.notify();
        });
        self.plotter.update(cx, |v, cx| {
            v.set_locale(locale);
            cx.notify();
        });
        cx.notify();
    }

    pub fn refresh_metrics(&mut self, cx: &mut Context<Self>) {
        self.rss_mb = self.backend.collect_metrics().total_rss_mb;
        self.trim_notice = Some("已刷新".into());
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        if (ks.modifiers.control || ks.modifiers.platform) && ks.key.eq_ignore_ascii_case("k") {
            self.show_quick_nav = !self.show_quick_nav;
            cx.notify();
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
        let active_count = self.backend.serial.active_ports().len();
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
                                            .child(div().text_sm().font_bold().child(tr(self.locale, "app_title")))
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(theme.accent)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .text_color(emerald)
                                                    .text_size(px(10.))
                                                    .font_semibold()
                                                    .child("GPUI NATIVE"),
                                            ),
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
                    ),
            )
            // Center: Hardware Safety Notice Pill
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded_full()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(emerald))
                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(self.locale, "pin_notice"))),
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
                            .px_3()
                            .py_2()
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .border_b_2()
                            .border_color(if active { accent } else { theme.transparent })
                            .bg(if active { theme.accent } else { theme.transparent })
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_quick_nav = !this.show_quick_nav;
                                cx.notify();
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
                    .child("AI-HIL v1.3.12 (GPUI)")
                    .child("•")
                    .child("PyOCD / J-Link SWD")
                    .child("•")
                    .child("MCP stdio RPC 2.0"),
            )
            .child(div().child(tr(self.locale, "footer_truth")))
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
            .absolute()
            .inset_0()
            .bg(Hsla::from(rgb(0x000000)).opacity(0.65))
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(580.))
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_hidden()
                    // Modal Header
                    .child(
                        h_flex()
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
                                            .child(div().text_sm().font_semibold().child("全局设置与外观定制"))
                                            .child(div().text_xs().text_color(theme.muted_foreground).child("语言 / 9 套深浅色现代主题 / 界面字号")),
                                    ),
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
                    )
                    // Modal Body
                    .child(
                        v_flex()
                            .p_5()
                            .gap_4()
                            // 1. Language 3-column selector
                            .child(
                                v_flex()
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
                                                    .child(
                                                        Button::new("mode-dark")
                                                            .xsmall()
                                                            .icon(IconName::Moon)
                                                            .label("深色")
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                if !this.theme_preset.palette().is_dark {
                                                                    this.set_theme(ThemePreset::DarkSlate, window, cx);
                                                                }
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new("mode-light")
                                                            .xsmall()
                                                            .icon(IconName::Sun)
                                                            .label("浅色")
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                if this.theme_preset.palette().is_dark {
                                                                    this.set_theme(ThemePreset::LightWhite, window, cx);
                                                                }
                                                            })),
                                                    )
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
                                                this.font_size_px = this.font_size_px.saturating_sub(1).max(11);
                                                cx.notify();
                                            })))
                                            .child(Button::new("font-inc").xsmall().label("A+").on_click(cx.listener(|this, _, _, cx| {
                                                this.font_size_px = (this.font_size_px + 1).min(18);
                                                cx.notify();
                                            }))),
                                    ),
                            ),
                    )
                    // Modal Footer
                    .child(
                        h_flex()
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
                                        this.font_size_px = 13;
                                        this.set_locale(Locale::ZhCn, cx);
                                        this.set_theme(ThemePreset::DarkSlate, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("close-settings")
                                    .small()
                                    .primary()
                                    .label(tr(self.locale, "close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_settings = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn render_quick_nav_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let query = self.nav_search_input.read(cx).value().to_lowercase();

        div()
            .absolute()
            .inset_0()
            .bg(Hsla::from(rgb(0x000000)).opacity(0.72))
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(780.))
                    .max_h(px(620.))
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_hidden()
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
                                                                .w(px(238.))
                                                                .p_2p5()
                                                                .gap_2p5()
                                                                .items_start()
                                                                .rounded_lg()
                                                                .cursor_pointer()
                                                                .border_1()
                                                                .border_color(if active { cyan } else { theme.border })
                                                                .bg(if active { theme.accent } else { theme.background })
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.select_tab(tab, cx);
                                                                }))
                                                                .child(
                                                                    div()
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
                                                                        .gap_1()
                                                                        .child(
                                                                            h_flex()
                                                                                .justify_between()
                                                                                .items_center()
                                                                                .child(
                                                                                    div()
                                                                                        .text_xs()
                                                                                        .font_bold()
                                                                                        .text_color(if active { cyan } else { theme.foreground })
                                                                                        .child(tr(self.locale, tab.title_key())),
                                                                                )
                                                                                .when(active, |this| {
                                                                                    this.child(
                                                                                        div()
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
}

impl Render for MainApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .bg(theme.background)
            .text_color(theme.foreground)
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
    }
}
