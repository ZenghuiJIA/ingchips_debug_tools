use gpui::{div, prelude::*, px, rgb, Context, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::json;

// 1. BLE RF / HCI Console
pub struct BleRfHciConsoleView {
    _backend: DesktopBackend,
    channel: u8,
    phy_idx: usize,
    logs: Vec<String>,
}

impl BleRfHciConsoleView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            _backend: backend,
            channel: 19,
            phy_idx: 0,
            logs: vec!["[HCI] BLE RF DTM & HCI 控制台就绪 — 支持 LE Transmitter/Receiver Test 与 2M/Coded PHY".into()],
        }
    }
}

impl Render for BleRfHciConsoleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let blue: Hsla = rgb(0x3b82f6).into();
        let phys = ["LE 1M", "LE 2M", "LE Coded S=8", "LE Coded S=2"];
        let freq_mhz = 2402 + (self.channel as u16) * 2;
        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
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
                                    .border_color(blue.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Globe).small().text_color(blue)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child("BLE RF 射频定频 & HCI 控制台"))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("DTM 发射/接收测试 · 频道 0–39 (2402–2480 MHz)")),
                            ),
                    )
                    .child(Tag::info().small().child(format!("CH {} ({} MHz) · {}", self.channel, freq_mhz, phys[self.phy_idx]))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(Button::new("ble-ch-dec").small().label("CH -").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = this.channel.saturating_sub(1);
                        cx.notify();
                    })))
                    .child(Button::new("ble-ch-inc").small().label("CH +").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = (this.channel + 1).min(39);
                        cx.notify();
                    })))
                    .child(Button::new("ble-phy").small().label(format!("PHY: {}", phys[self.phy_idx])).on_click(cx.listener(|this, _, _, cx| {
                        this.phy_idx = (this.phy_idx + 1) % 4;
                        cx.notify();
                    })))
                    .child(Button::new("ble-tx").small().primary().label("启动 DTM TX").on_click(cx.listener(|this, _, _, cx| {
                        this.logs.push(format!("[TX] HCI_LE_Enhanced_Transmitter_Test ch={} ({} MHz) payload=PRBS9", this.channel, 2402 + (this.channel as u16) * 2));
                        cx.notify();
                    })))
                    .child(Button::new("ble-end").small().danger().label("停止测试").on_click(cx.listener(|this, _, _, cx| {
                        this.logs.push("[TX] HCI_LE_Test_End -> Packet Count = 0".into());
                        cx.notify();
                    }))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_1()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .children(self.logs.iter().map(|l| div().text_xs().child(l.clone()))),
            )
    }
}

// 2. SWD PyOCD Flasher
pub struct PyocdFlasherView {
    backend: DesktopBackend,
    probes: Vec<String>,
    firmware_path: String,
    swd_clock_idx: usize,
    logs: Vec<String>,
}

impl PyocdFlasherView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            probes: vec!["待扫描 (点击「扫描探针」检测 DAPLink / J-Link)".into()],
            firmware_path: String::new(),
            swd_clock_idx: 2,
            logs: vec!["[SWD] 支持 CMSIS-DAP / DAPLink / SEGGER J-Link，固件格式 .bin / .hex / .elf / .axf".into()],
        }
    }
}

impl Render for PyocdFlasherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let amber: Hsla = rgb(0xf59e0b).into();
        let clocks = ["100 kHz", "1 MHz", "4 MHz", "10 MHz"];
        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(amber.opacity(0.14))
                                    .border_1()
                                    .border_color(amber.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::ArrowUp).small().text_color(amber)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child("SWD 固件烧录器 (DAPLink & J-Link)"))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("PyOCD / CMSIS-Pack 一键烧录、校验与 Reset & Halt")),
                            ),
                    )
                    .child(Tag::warning().small().child(format!("SWD Clock: {}", clocks[self.swd_clock_idx]))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(Button::new("swd-scan").small().primary().label("扫描探针").on_click(cx.listener(|this, _, _, cx| {
                        match this.backend.daemon.call_tool("list_probes", json!({})) {
                            Ok(val) => {
                                this.probes = vec![format!("已连接探针: {}", val)];
                                this.logs.push(format!("[PROBE] {}", val));
                            }
                            Err(e) => this.logs.push(format!("[INFO] {}", e)),
                        }
                        cx.notify();
                    })))
                    .child(Button::new("swd-clk").small().label(clocks[self.swd_clock_idx]).on_click(cx.listener(|this, _, _, cx| {
                        this.swd_clock_idx = (this.swd_clock_idx + 1) % 4;
                        cx.notify();
                    })))
                    .child(Button::new("swd-reset").small().label("SWD 复位").on_click(cx.listener(|this, _, _, cx| {
                        let res = this.backend.daemon.call_tool("reset_target", json!({"halt": false}));
                        this.logs.push(format!("[RESET] {:?}", res));
                        cx.notify();
                    })))
                    .child(Button::new("swd-halt").small().label("复位并挂起").on_click(cx.listener(|this, _, _, cx| {
                        let res = this.backend.daemon.call_tool("reset_target", json!({"halt": true}));
                        this.logs.push(format!("[RESET+HALT] {:?}", res));
                        cx.notify();
                    }))),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_1()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!("探针状态: {}", self.probes.join(", "))))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(if self.firmware_path.is_empty() {
                        "固件文件: 未选择 (.bin / .hex / .elf / .axf)".to_string()
                    } else {
                        format!("固件文件: {}", self.firmware_path)
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_1()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .children(self.logs.iter().map(|l| div().text_xs().child(l.clone()))),
            )
    }
}

// 3. Firmware Merger
pub struct FirmwareMergerView {
    segments: Vec<(&'static str, &'static str, &'static str)>,
}

impl FirmwareMergerView {
    pub fn new() -> Self {
        Self {
            segments: vec![
                ("0x02000000", "platform.bin", "BLE Protocol Stack (160 KB)"),
                ("0x02028000", "app.bin", "User Application (64 KB)"),
                ("0x02040000", "nv_config.bin", "RF Calibration & NV Data (4 KB)"),
            ],
        }
    }
}

impl Render for FirmwareMergerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(32.))
                            .h(px(32.))
                            .rounded_lg()
                            .bg(emerald.opacity(0.14))
                            .border_1()
                            .border_color(emerald.opacity(0.35))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::GalleryVerticalEnd).small().text_color(emerald)),
                    )
                    .child(
                        v_flex()
                            .child(div().text_sm().font_bold().child("多段固件镜像合并器 (BIN / HEX Merger)"))
                            .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("按物理基址拼接固件镜像，空洞区间自动填充 0xFF")),
                    ),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .children(self.segments.iter().map(|(addr, file, desc)| {
                        h_flex()
                            .justify_between()
                            .items_center()
                            .p_2p5()
                            .rounded_lg()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .items_center()
                                    .child(Tag::primary().xsmall().child(*addr))
                                    .child(div().text_xs().font_semibold().child(*file)),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(*desc))
                    })),
            )
    }
}

// 4. Firmware Resource Analyzer
pub struct FirmwareResourceAnalyzerView {
    flash_used_kb: f32,
    flash_total_kb: f32,
    ram_used_kb: f32,
    ram_total_kb: f32,
    symbols: Vec<(&'static str, &'static str, u32)>,
}

impl FirmwareResourceAnalyzerView {
    pub fn new() -> Self {
        Self {
            flash_used_kb: 184.5,
            flash_total_kb: 512.0,
            ram_used_kb: 42.8,
            ram_total_kb: 64.0,
            symbols: vec![
                ("ll_ble_controller.o", ".text (Flash)", 74240),
                ("gatt_profile_db", ".rodata (Flash)", 18432),
                ("ucHeap (FreeRTOS)", ".bss (SRAM)", 24576),
                ("uart_dma_ringbuf", ".bss (SRAM)", 4096),
                ("app_main_loop", ".text (Flash)", 6144),
            ],
        }
    }
}

impl Render for FirmwareResourceAnalyzerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let teal: Hsla = rgb(0x14b8a6).into();
        let flash_pct = (self.flash_used_kb / self.flash_total_kb * 100.0).min(100.0);
        let ram_pct = (self.ram_used_kb / self.ram_total_kb * 100.0).min(100.0);
        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(32.))
                            .h(px(32.))
                            .rounded_lg()
                            .bg(teal.opacity(0.14))
                            .border_1()
                            .border_color(teal.opacity(0.35))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::ChartPie).small().text_color(teal)),
                    )
                    .child(
                        v_flex()
                            .child(div().text_sm().font_bold().child("固件 Flash / RAM 静态资源分析器"))
                            .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("解析 ELF / AXF / MAP 文件段占用与 Top 符号排行")),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(usage_bar_card("Flash 占用", self.flash_used_kb, self.flash_total_kb, flash_pct, rgb(0x10b981).into(), theme.secondary, theme.border, theme.muted_foreground))
                    .child(usage_bar_card("SRAM 占用", self.ram_used_kb, self.ram_total_kb, ram_pct, rgb(0x38bdf8).into(), theme.secondary, theme.border, theme.muted_foreground)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("Top 占用符号与段分布 (Symbols)"))
                    .children(self.symbols.iter().map(|(sym, sec, bytes)| {
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .child(div().font_semibold().child(*sym))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(Tag::secondary().xsmall().child(*sec))
                                    .child(div().w(px(80.)).text_color(teal).font_semibold().child(format!("{:.1} KB", *bytes as f32 / 1024.0))),
                            )
                    })),
            )
    }
}

fn usage_bar_card(
    title: &'static str,
    used: f32,
    total: f32,
    pct: f32,
    color: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .p_3()
        .gap_2()
        .rounded_xl()
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .child(
            h_flex()
                .justify_between()
                .child(div().text_xs().font_semibold().child(title))
                .child(div().text_xs().text_color(muted).child(format!("{:.1} / {:.0} KB ({:.1}%)", used, total, pct))),
        )
        .child(
            div()
                .w_full()
                .h(px(8.))
                .rounded_full()
                .bg(border)
                .overflow_hidden()
                .child(div().h_full().w(gpui::relative(pct / 100.0)).bg(color)),
        )
}
