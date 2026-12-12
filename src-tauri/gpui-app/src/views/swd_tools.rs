use gpui::{div, prelude::*, px, rgb, Context, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::json;

fn section_header(
    icon: IconName,
    accent: Hsla,
    title: &'static str,
    subtitle: &'static str,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    h_flex()
        .gap_2p5()
        .items_center()
        .child(
            div()
                .w(px(32.))
                .h(px(32.))
                .rounded_lg()
                .bg(accent.opacity(0.14))
                .border_1()
                .border_color(accent.opacity(0.35))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).small().text_color(accent)),
        )
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_sm().font_bold().child(title))
                .child(div().text_size(px(11.)).text_color(muted).child(subtitle)),
        )
        .bg(card_bg)
        .border_color(border)
}

// 1. SVD Register Inspector
pub struct SvdRegisterInspectorView {
    _backend: DesktopBackend,
    peripherals: Vec<(&'static str, &'static str, Vec<(&'static str, &'static str, &'static str, &'static str)>)>,
    selected_idx: usize,
}

impl SvdRegisterInspectorView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            _backend: backend,
            peripherals: vec![
                (
                    "UART0",
                    "0x40001000",
                    vec![
                        ("DATA", "0x00", "0x00000041", "RW · TX/RX Data FIFO"),
                        ("FR", "0x18", "0x00000090", "RO · TXFE=1, RXFE=1, BUSY=0"),
                        ("IBRD", "0x24", "0x0000000D", "RW · Integer Baud Rate Divisor"),
                        ("LCR_H", "0x2C", "0x00000070", "RW · WLEN=8bit, FEN=1"),
                        ("CR", "0x30", "0x00000301", "RW · UARTEN=1, TXE=1, RXE=1"),
                    ],
                ),
                (
                    "GPIO0",
                    "0x40015000",
                    vec![
                        ("DATA_IN", "0x00", "0x0000A501", "RO · Pin Input Level"),
                        ("DATA_OUT", "0x04", "0x0000000F", "RW · Pin Output Latch"),
                        ("OUT_EN", "0x08", "0x0000000F", "RW · Output Direction Mask"),
                        ("INT_EN", "0x10", "0x00000001", "RW · Edge Interrupt Enable"),
                    ],
                ),
                (
                    "SYSCTRL",
                    "0x40000000",
                    vec![
                        ("PLL_CFG", "0x04", "0x00018020", "RW · PLL Lock=1, 96MHz"),
                        ("CLK_SEL", "0x08", "0x00000003", "RW · HCLK=PLL, PCLK=48MHz"),
                        ("RST_STAT", "0x14", "0x00000001", "RO · POR Reset Flag"),
                    ],
                ),
                (
                    "PWM0",
                    "0x40011000",
                    vec![
                        ("CTRL", "0x00", "0x00000001", "RW · Channel 0 Enabled"),
                        ("PERIOD", "0x04", "0x000003E8", "RW · 1000 ticks (1 kHz)"),
                        ("DUTY", "0x08", "0x000001F4", "RW · 50.0% Duty Cycle"),
                    ],
                ),
            ],
            selected_idx: 0,
        }
    }
}

impl Render for SvdRegisterInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let indigo: Hsla = rgb(0x6366f1).into();
        let (name, base, regs) = &self.peripherals[self.selected_idx];

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Settings2,
                        indigo,
                        "SVD 外设寄存器检视器",
                        "CMSIS-Pack / SVD 树状外设解析与 SWD 实时读写",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(Tag::info().small().child(format!("{} @ {}", name, base))),
            )
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Peripheral list
                    .child(
                        v_flex()
                            .w(px(230.))
                            .p_2p5()
                            .gap_1p5()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("外设总线列表 (Peripherals)"))
                            .children(self.peripherals.iter().enumerate().map(|(i, (p, addr, _))| {
                                let active = i == self.selected_idx;
                                h_flex()
                                    .id(("svd-p", i))
                                    .px_2p5()
                                    .py_2()
                                    .justify_between()
                                    .items_center()
                                    .rounded_lg()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if active { indigo } else { theme.transparent })
                                    .bg(if active { indigo.opacity(0.14) } else { theme.background })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected_idx = i;
                                        cx.notify();
                                    }))
                                    .child(div().text_xs().font_semibold().text_color(if active { indigo } else { theme.foreground }).child(*p))
                                    .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(*addr))
                            })),
                    )
                    // Right: Register table
                    .child(
                        v_flex()
                            .flex_1()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .text_size(px(11.))
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(div().w(px(110.)).child("寄存器"))
                                    .child(div().w(px(70.)).child("偏移"))
                                    .child(div().w(px(120.)).child("当前值 (Hex)"))
                                    .child(div().flex_1().child("位域与说明")),
                            )
                            .children(regs.iter().map(|(rname, off, val, desc)| {
                                h_flex()
                                    .px_2()
                                    .py_2()
                                    .items_center()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(div().w(px(110.)).font_semibold().child(*rname))
                                    .child(div().w(px(70.)).text_color(theme.muted_foreground).child(*off))
                                    .child(div().w(px(120.)).font_semibold().text_color(indigo).child(*val))
                                    .child(div().flex_1().text_color(theme.muted_foreground).child(*desc))
                            })),
                    ),
            )
    }
}

// 2. RTOS Tracer
pub struct RTOSTracerView {
    tasks: Vec<(&'static str, &'static str, u8, u8, &'static str)>,
}

impl RTOSTracerView {
    pub fn new() -> Self {
        Self {
            tasks: vec![
                ("BLE_Host", "Running", 5, 38, "1264 / 2048 B"),
                ("App_Main", "Ready", 3, 52, "984 / 2048 B"),
                ("UART_Rx", "Blocked", 4, 24, "780 / 1024 B"),
                ("Tmr_Svc", "Blocked", 6, 19, "828 / 1024 B"),
                ("IDLE", "Ready", 0, 12, "448 / 512 B"),
            ],
        }
    }
}

impl Render for RTOSTracerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let purple: Hsla = rgb(0xa855f7).into();
        let emerald: Hsla = rgb(0x10b981).into();
        let amber: Hsla = rgb(0xf59e0b).into();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Inspector,
                        purple,
                        "RTOS 任务与栈水位追踪器",
                        "FreeRTOS / Zephyr 任务调度状态、优先级与栈溢出风险监控",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(Tag::info().small().child("FreeRTOS v10.5 · 5 Tasks")),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .text_size(px(11.))
                            .font_bold()
                            .text_color(theme.muted_foreground)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().w(px(140.)).child("任务名称"))
                            .child(div().w(px(100.)).child("状态"))
                            .child(div().w(px(80.)).child("优先级"))
                            .child(div().flex_1().child("栈使用率 (Stack Usage)"))
                            .child(div().w(px(130.)).child("剩余高水位")),
                    )
                    .children(self.tasks.iter().map(|(name, state, prio, stack_pct, hwm)| {
                        let bar_color = if *stack_pct > 75 {
                            rgb(0xf43f5e).into()
                        } else if *stack_pct > 50 {
                            amber
                        } else {
                            emerald
                        };
                        h_flex()
                            .px_2()
                            .py_2()
                            .items_center()
                            .rounded_lg()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .child(div().w(px(140.)).font_semibold().child(*name))
                            .child(div().w(px(100.)).child(if *state == "Running" {
                                Tag::success().xsmall().child(*state)
                            } else {
                                Tag::secondary().xsmall().child(*state)
                            }))
                            .child(div().w(px(80.)).text_color(theme.muted_foreground).child(format!("P{}", prio)))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_2()
                                    .items_center()
                                    .pr_4()
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(theme.border)
                                            .overflow_hidden()
                                            .child(div().h_full().w(gpui::relative(*stack_pct as f32 / 100.0)).bg(bar_color)),
                                    )
                                    .child(div().w(px(36.)).text_color(theme.muted_foreground).child(format!("{}%", stack_pct))),
                            )
                            .child(div().w(px(130.)).text_color(theme.muted_foreground).child(*hwm))
                    })),
            )
    }
}

// 3. LCD Screen Mirror
pub struct LcdScreenMirrorView {
    width: u16,
    height: u16,
    format_idx: usize,
}

impl LcdScreenMirrorView {
    pub fn new() -> Self {
        Self {
            width: 240,
            height: 240,
            format_idx: 0,
        }
    }
}

impl Render for LcdScreenMirrorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let fmts = ["RGB565 (16-bit)", "ARGB8888 (32-bit)", "Mono 1-bit"];

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Frame,
                        cyan,
                        "LCD Framebuffer 实时镜像",
                        "通过 SWD 直接读取 MCU 显存并在 GPU 画布零拷贝渲染",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("lcd-fmt").small().label(fmts[self.format_idx]).on_click(cx.listener(|this, _, _, cx| {
                                this.format_idx = (this.format_idx + 1) % 3;
                                cx.notify();
                            })))
                            .child(Tag::info().small().child(format!("{} × {}", self.width, self.height))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .w(px(280.))
                            .h(px(280.))
                            .rounded_lg()
                            .border_1()
                            .border_color(cyan.opacity(0.45))
                            .bg(theme.background)
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(Icon::new(IconName::Frame).large().text_color(cyan))
                            .child(div().text_xs().font_semibold().child(format!("{} × {} · {}", self.width, self.height, fmts[self.format_idx])))
                            .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("连接 SWD 探针后即可捕获显存帧")),
                    ),
            )
    }
}

// 4. HardFault Inspector
pub struct HardFaultInspectorView {
    backend: DesktopBackend,
    report: String,
}

impl HardFaultInspectorView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            report: "诊断结论：PRECISERR + BFARVALID — 精确数据总线故障，访问非法外设地址 0x4002101C。\n排查建议：\n1. 确认目标外设时钟门控 (SYSCTRL CLK_EN) 已开启；\n2. 检查指针解引用前是否完成初始化或发生栈溢出 (PSP=0x200021A0)。".into(),
        }
    }
}

impl Render for HardFaultInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rose: Hsla = rgb(0xf43f5e).into();
        let amber: Hsla = rgb(0xf59e0b).into();

        let core_regs = [
            ("R0", "0x20001040"), ("R1", "0x00000001"), ("R2", "0x40021000"), ("R3", "0x0000001C"),
            ("R4", "0x00000000"), ("R12", "0x02004110"), ("SP", "0x200021A0"), ("LR", "0xFFFFFFFD"),
            ("PC", "0x02008E12"), ("xPSR", "0x61000000"), ("MSP", "0x20004FB0"), ("PSP", "0x200021A0"),
        ];
        let scb_flags = [
            ("PRECISERR", true),
            ("BFARVALID", true),
            ("FORCED", true),
            ("IMPRECISERR", false),
            ("INVSTATE", false),
            ("DIVBYZERO", false),
            ("UNALIGNED", false),
        ];

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::TriangleAlert,
                        rose,
                        "ARM Cortex-M HardFault 智能现场诊断",
                        "一键抓取核心寄存器与 SCB 故障状态字 (CFSR / HFSR / BFAR / MMFAR)",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(Button::new("hf-diag").small().danger().label("一键抓取并诊断").on_click(cx.listener(|this, _, _, cx| {
                        match this.backend.daemon.call_tool("diagnose_hardfault", json!({})) {
                            Ok(v) => this.report = serde_json::to_string_pretty(&v).unwrap_or_default(),
                            Err(e) => this.report = format!("诊断调用返回: {}", e),
                        }
                        cx.notify();
                    }))),
            )
            // SCB Fault Flags Strip
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("SCB 故障标志位:"))
                    .children(scb_flags.into_iter().map(|(flag, active)| {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(if active { rose } else { theme.border })
                            .bg(if active { rose.opacity(0.18) } else { theme.background })
                            .text_size(px(10.5))
                            .font_semibold()
                            .text_color(if active { rose } else { theme.muted_foreground })
                            .child(flag)
                    }))
                    .child(div().flex_1())
                    .child(Tag::warning().xsmall().child("BFAR: 0x4002101C")),
            )
            // Core Registers Grid
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(core_regs.into_iter().map(|(k, v)| {
                        let highlight = k == "PC" || k == "LR";
                        v_flex()
                            .w(px(145.))
                            .p_2()
                            .gap_0p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(if highlight { rose.opacity(0.6) } else { theme.border })
                            .bg(theme.secondary)
                            .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(k))
                            .child(div().text_xs().font_bold().text_color(if highlight { rose } else { amber }).child(v))
                    })),
            )
            // Diagnostic Report Card
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().font_bold().text_color(rose).child("崩溃根因分析与修复建议"))
                    .child(div().text_xs().child(self.report.clone())),
            )
    }
}

// 5. Memory Inspector
pub struct MemoryInspectorView {
    base_addr: u32,
    sample_bytes: Vec<u8>,
}

impl MemoryInspectorView {
    pub fn new() -> Self {
        let sample_bytes: Vec<u8> = (0u8..192).collect();
        Self {
            base_addr: 0x2000_0000,
            sample_bytes,
        }
    }
}

impl Render for MemoryInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        let cyan: Hsla = rgb(0x06b6d4).into();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::BookOpen,
                        emerald,
                        "内存实时检视 & Dump Diff",
                        "16 字节对齐 Hex + ASCII 视图，支持 SRAM / Flash / 外设区间快速跳转",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(Button::new("mem-sram").xsmall().label("SRAM 0x20000000").on_click(cx.listener(|this, _, _, cx| {
                                this.base_addr = 0x2000_0000;
                                cx.notify();
                            })))
                            .child(Button::new("mem-flash").xsmall().label("Flash 0x02000000").on_click(cx.listener(|this, _, _, cx| {
                                this.base_addr = 0x0200_0000;
                                cx.notify();
                            })))
                            .child(Button::new("mem-periph").xsmall().label("Periph 0x40000000").on_click(cx.listener(|this, _, _, cx| {
                                this.base_addr = 0x4000_0000;
                                cx.notify();
                            })))
                            .child(Button::new("mem-prev").xsmall().label("-128B").on_click(cx.listener(|this, _, _, cx| {
                                this.base_addr = this.base_addr.saturating_sub(128);
                                cx.notify();
                            })))
                            .child(Button::new("mem-next").xsmall().label("+128B").on_click(cx.listener(|this, _, _, cx| {
                                this.base_addr = this.base_addr.wrapping_add(128);
                                cx.notify();
                            }))),
                    ),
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
                    .child(
                        h_flex()
                            .pb_1()
                            .mb_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .text_size(px(11.))
                            .font_bold()
                            .text_color(theme.muted_foreground)
                            .child(div().w(px(110.)).child("Address"))
                            .child(div().flex_1().child("00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F"))
                            .child(div().w(px(150.)).child("ASCII")),
                    )
                    .children(self.sample_bytes.chunks(16).enumerate().map(|(i, chunk)| {
                        let addr = self.base_addr.wrapping_add((i as u32) * 16);
                        let hex: String = chunk
                            .iter()
                            .enumerate()
                            .map(|(j, b)| if j == 7 { format!("{:02X}  ", b) } else { format!("{:02X} ", b) })
                            .collect();
                        let ascii: String = chunk
                            .iter()
                            .map(|&b| if b.is_ascii_graphic() { b as char } else { '.' })
                            .collect();
                        h_flex()
                            .py_0p5()
                            .text_xs()
                            .child(div().w(px(110.)).font_semibold().text_color(emerald).child(format!("0x{:08X}", addr)))
                            .child(div().flex_1().child(hex))
                            .child(div().w(px(150.)).text_color(cyan).child(ascii))
                    })),
            )
    }
}

// 6. MCU Profiler
pub struct McuProfilerView {
    sampling: bool,
    hotspots: Vec<(&'static str, f32, u32)>,
}

impl McuProfilerView {
    pub fn new() -> Self {
        Self {
            sampling: false,
            hotspots: vec![
                ("ll_isr_handler", 34.2, 1368),
                ("prvIdleTask", 28.5, 1140),
                ("uart_dma_flush", 18.7, 748),
                ("dsp_fir_filter", 12.1, 484),
                ("ble_adv_scheduler", 6.5, 260),
            ],
        }
    }
}

impl Render for McuProfilerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let amber: Hsla = rgb(0xf59e0b).into();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Map,
                        amber,
                        "MCU PC 采样热点剖析",
                        "基于 SWD PC Trace 的无侵入函数耗时与 CPU 占比分析",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        Button::new("prof-toggle")
                            .small()
                            .primary()
                            .label(if self.sampling { "停止 PC 采样" } else { "开始 1kHz 采样" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sampling = !this.sampling;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .children(self.hotspots.iter().map(|(func, pct, hits)| {
                        v_flex()
                            .p_2()
                            .gap_1p5()
                            .rounded_lg()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().font_semibold().child(*func))
                                    .child(
                                        h_flex()
                                            .gap_3()
                                            .child(div().text_color(theme.muted_foreground).child(format!("{} samples", hits)))
                                            .child(div().font_bold().text_color(amber).child(format!("{:.1}%", pct))),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.border)
                                    .overflow_hidden()
                                    .child(div().h_full().w(gpui::relative(*pct / 100.0)).bg(amber)),
                            )
                    })),
            )
    }
}
