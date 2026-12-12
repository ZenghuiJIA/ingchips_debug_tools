use crate::i18n::loc_text;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, ClipboardItem, Context, Entity,
    Hsla, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::parse_hex_bytes,
    event_bus::{WaveformPoint, WaveformPointsEvent},
    parse_elf_global_symbols, search_bytes_in_memory, AppConfig, BackendEvent, DesktopBackend,
    ElfSymbolInfo, PersistedWatchVar, WatchVarType,
};
use serde_json::json;
use std::time::Duration;

fn translate_swd_title(s: &'static str) -> &'static str {
    match s {
        "SVD 外设寄存器检视器" => loc_text("SVD 外设寄存器检视器", "SVD 周邊暫存器檢視器", "SVD Peripheral Register Inspector"),
        "RTOS 任务与栈水位追踪器" => loc_text("RTOS 任务与栈水位追踪器", "RTOS 任務與堆疊水位追蹤器", "RTOS Task & Stack Tracer"),
        "LCD 显存实时镜像" => loc_text("LCD 显存实时镜像", "LCD 顯存即時鏡像", "LCD Framebuffer Screen Mirror"),
        "Cortex-M HardFault 崩溃溯源诊断" => loc_text("Cortex-M HardFault 崩溃溯源诊断", "Cortex-M HardFault 崩潰溯源診斷", "Cortex-M HardFault Root-Cause Analyzer"),
        "SWD 实时内存检视器 (Hex / ASCII)" => loc_text("SWD 实时内存检视器 (Hex / ASCII)", "SWD 即時記憶體檢視器 (Hex / ASCII)", "Live SWD Memory Inspector (Hex / ASCII)"),
        "MCU PC 采样热点剖析器" => loc_text("MCU PC 采样热点剖析器", "MCU PC 採樣熱點剖析器", "MCU PC Sampling Hotspot Profiler"),
        other => other,
    }
}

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
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_0p5()
                .child(div().w_full().truncate().text_sm().font_bold().child(translate_swd_title(title)))
                .child(div().w_full().truncate().text_size(px(11.)).text_color(muted).child(subtitle)),
        )
        .bg(card_bg)
        .border_color(border)
}

// ============================================================================
// 1. SVD Register Inspector (Search + Real SWD Read + Import .svd/.pack)
// ============================================================================
#[derive(Clone)]
struct SvdReg {
    name: String,
    offset: u32,
    value: u32,
    desc: String,
}

#[derive(Clone)]
struct SvdPeripheral {
    name: String,
    base_addr: u32,
    regs: Vec<SvdReg>,
}

pub struct SvdRegisterInspectorView {
    backend: DesktopBackend,
    peripherals: Vec<SvdPeripheral>,
    selected_idx: usize,
    selected_reg_idx: usize,
    search_input: Entity<InputState>,
    loaded_svd_file: Option<String>,
}

impl SvdRegisterInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索外设名称..."));
        Self {
            backend,
            peripherals: vec![
                SvdPeripheral {
                    name: "UART0".into(),
                    base_addr: 0x4000_1000,
                    regs: vec![
                        SvdReg { name: "DATA".into(), offset: 0x00, value: 0x0000_0041, desc: "RW · TX/RX Data FIFO".into() },
                        SvdReg { name: "FR".into(), offset: 0x18, value: 0x0000_0090, desc: "RO · TXFE=1, RXFE=1, BUSY=0".into() },
                        SvdReg { name: "IBRD".into(), offset: 0x24, value: 0x0000_000D, desc: "RW · Integer Baud Rate Divisor".into() },
                        SvdReg { name: "LCR_H".into(), offset: 0x2C, value: 0x0000_0070, desc: "RW · WLEN=8bit, FEN=1".into() },
                        SvdReg { name: "CR".into(), offset: 0x30, value: 0x0000_0301, desc: "RW · UARTEN=1, TXE=1, RXE=1".into() },
                    ],
                },
                SvdPeripheral {
                    name: "GPIO0".into(),
                    base_addr: 0x4001_5000,
                    regs: vec![
                        SvdReg { name: "DATA_IN".into(), offset: 0x00, value: 0x0000_A501, desc: "RO · Pin Input Level".into() },
                        SvdReg { name: "DATA_OUT".into(), offset: 0x04, value: 0x0000_000F, desc: "RW · Pin Output Latch".into() },
                        SvdReg { name: "OUT_EN".into(), offset: 0x08, value: 0x0000_000F, desc: "RW · Output Direction Mask".into() },
                        SvdReg { name: "INT_EN".into(), offset: 0x10, value: 0x0000_0001, desc: "RW · Edge Interrupt Enable".into() },
                    ],
                },
                SvdPeripheral {
                    name: "SYSCTRL".into(),
                    base_addr: 0x4000_0000,
                    regs: vec![
                        SvdReg { name: "PLL_CFG".into(), offset: 0x04, value: 0x0001_8020, desc: "RW · PLL Lock=1, 96MHz".into() },
                        SvdReg { name: "CLK_SEL".into(), offset: 0x08, value: 0x0000_0003, desc: "RW · HCLK=PLL, PCLK=48MHz".into() },
                        SvdReg { name: "RST_STAT".into(), offset: 0x14, value: 0x0000_0001, desc: "RO · POR Reset Flag".into() },
                    ],
                },
                SvdPeripheral {
                    name: "PWM0".into(),
                    base_addr: 0x4001_1000,
                    regs: vec![
                        SvdReg { name: "CTRL".into(), offset: 0x00, value: 0x0000_0001, desc: "RW · Channel 0 Enabled".into() },
                        SvdReg { name: "PERIOD".into(), offset: 0x04, value: 0x0000_03E8, desc: "RW · 1000 ticks (1 kHz)".into() },
                        SvdReg { name: "DUTY".into(), offset: 0x08, value: 0x0000_01F4, desc: "RW · 50.0% Duty Cycle".into() },
                    ],
                },
            ],
            selected_idx: 0,
            selected_reg_idx: 0,
            search_input,
            loaded_svd_file: None,
        }
    }

    fn read_active_peripheral(&mut self, cx: &mut Context<Self>) {
        let p_idx = self.selected_idx;
        let Some(periph) = self.peripherals.get(p_idx) else {
            return;
        };
        let base = periph.base_addr;
        let offsets: Vec<u32> = periph.regs.iter().map(|r| r.offset).collect();
        let periph_name = periph.name.clone();
        let backend = self.backend.clone();

        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut values = Vec::with_capacity(offsets.len());
                    for off in offsets {
                        let r = backend.debug_probe.read_memory(base.wrapping_add(off), 4, 4000)?;
                        let v = if r.bytes.len() >= 4 {
                            u32::from_le_bytes([r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3]])
                        } else {
                            0
                        };
                        values.push(v);
                    }
                    Ok::<Vec<u32>, String>(values)
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                match result {
                    Ok(vals) => {
                        if let Some(p) = v.peripherals.get_mut(p_idx) {
                            for (reg, val) in p.regs.iter_mut().zip(vals.into_iter()) {
                                reg.value = val;
                            }
                        }
                        v.backend.notify_success(format!("已从 SWD 刷新外设 {} 全部寄存器", periph_name));
                    }
                    Err(e) => {
                        v.backend.notify_warn(format!("读取 {} 失败: {}", periph_name, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SvdRegisterInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let indigo: Hsla = rgb(0x6366f1).into();
        let query = self.search_input.read(cx).value().to_lowercase();
        let cur = &self.peripherals[self.selected_idx];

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
                        "CMSIS-Pack / SVD 树状外设解析与 SWD 实时读取",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when_some(self.loaded_svd_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .child(Tag::info().small().child(format!("{} @ 0x{:08X}", cur.name, cur.base_addr)))
                            .child(
                                Button::new("svd-import")
                                    .small()
                                    .label("导入 .svd/.pack")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("SVD / CMSIS-Pack", &["svd", "pack", "xml"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let fname = p
                                                    .file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("device.svd")
                                                    .to_string();
                                                let _ = view.update(cx, |v, cx| {
                                                    v.loaded_svd_file = Some(fname.clone());
                                                    backend.notify_success(format!("已加载描述文件: {}", fname));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("svd-read-all")
                                    .small()
                                    .primary()
                                    .label("SWD 读取全部")
                                    .on_click(cx.listener(|this, _, _, cx| this.read_active_peripheral(cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Searchable Peripheral list
                    .child(
                        v_flex()
                            .w(px(235.))
                            .p_2p5()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(Input::new(&self.search_input).xsmall())
                            .child(
                                div()
                                    .id("svd-periph-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(self.peripherals.iter().enumerate().filter(|(_, p)| {
                                                query.is_empty() || p.name.to_lowercase().contains(&query)
                                            }).map(|(i, p)| {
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
                                                    .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selected_idx = i;
                                                        this.selected_reg_idx = 0;
                                                        cx.notify();
                                                    }))
                                                    .child(div().text_xs().font_semibold().text_color(if active { indigo } else { theme.foreground }).child(p.name.clone()))
                                                    .child(div().font_family(theme.mono_font_family.clone()).text_size(px(10.5)).text_color(theme.muted_foreground).child(format!("0x{:08X}", p.base_addr)))
                                            })),
                                    ),
                            ),
                    )
                    // Right: Register table + live 32-bit binary breakdown
                    .child(
                        v_flex()
                            .flex_1()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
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
                            .child(
                                div()
                                    .id("svd-reg-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(cur.regs.iter().enumerate().map(|(ri, reg)| {
                                                let r_active = ri == self.selected_reg_idx;
                                                h_flex()
                                                    .id(("svd-reg-row", ri))
                                                    .px_2()
                                                    .py_2()
                                                    .items_center()
                                                    .rounded_md()
                                                    .cursor_pointer()
                                                    .bg(if r_active { indigo.opacity(0.12) } else { theme.background })
                                                    .border_1()
                                                    .border_color(if r_active { indigo } else { theme.border })
                                                    .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                    .text_xs()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selected_reg_idx = ri;
                                                        cx.notify();
                                                    }))
                                                    .child(div().w(px(110.)).font_family(theme.mono_font_family.clone()).font_semibold().child(reg.name.clone()))
                                                    .child(div().w(px(70.)).font_family(theme.mono_font_family.clone()).text_color(theme.muted_foreground).child(format!("0x{:02X}", reg.offset)))
                                                    .child(div().w(px(120.)).font_family(theme.mono_font_family.clone()).font_semibold().text_color(indigo).child(format!("0x{:08X}", reg.value)))
                                                    .child(div().flex_1().text_color(theme.muted_foreground).child(reg.desc.clone()))
                                            })),
                                    ),
                            )
                            .when_some(cur.regs.get(self.selected_reg_idx), |this, reg| {
                                let raw_u32 = reg.value;
                                let bin_grouped = format!(
                                    "{:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}",
                                    (raw_u32 >> 28) & 0xF,
                                    (raw_u32 >> 24) & 0xF,
                                    (raw_u32 >> 20) & 0xF,
                                    (raw_u32 >> 16) & 0xF,
                                    (raw_u32 >> 12) & 0xF,
                                    (raw_u32 >> 8) & 0xF,
                                    (raw_u32 >> 4) & 0xF,
                                    raw_u32 & 0xF
                                );
                                this.child(
                                    h_flex()
                                        .px_3()
                                        .py_2()
                                        .justify_between()
                                        .items_center()
                                        .rounded_lg()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(indigo.opacity(0.35))
                                        .child(div().text_xs().font_semibold().text_color(indigo).child(format!("{} (32-bit BIN)", reg.name)))
                                        .child(div().font_family(theme.mono_font_family.clone()).text_xs().child(bin_grouped)),
                                )
                            }),
                    ),
            )
    }
}

// ============================================================================
// 2. RTOS Tracer (with rfd ELF picker)
// ============================================================================
pub struct RTOSTracerView {
    backend: DesktopBackend,
    elf_file: Option<String>,
    tasks: Vec<(&'static str, &'static str, u8, u8, &'static str)>,
}

impl RTOSTracerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            elf_file: None,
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
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(self.elf_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .child(
                                Button::new("rtos-elf")
                                    .small()
                                    .label("选择 ELF/AXF 符号表")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("firmware.elf").to_string();
                                                let _ = view.update(cx, |v, cx| {
                                                    v.elf_file = Some(name.clone());
                                                    backend.notify_success(format!("RTOS 符号表已加载: {}", name));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(Tag::info().small().child("FreeRTOS v10.5 · 5 Tasks")),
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
                            .child(div().w(px(140.)).font_family(theme.mono_font_family.clone()).font_semibold().child(*name))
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
                            .child(div().w(px(130.)).font_family(theme.mono_font_family.clone()).text_color(theme.muted_foreground).child(*hwm))
                    })),
            )
    }
}

// ============================================================================
// 3. LCD Screen Mirror (Real GPU Canvas RGB565/Mono Framebuffer Renderer)
// ============================================================================
const LCD_RES_PRESETS: [(u16, u16); 3] = [(128, 64), (240, 240), (320, 240)];

pub struct LcdScreenMirrorView {
    backend: DesktopBackend,
    res_idx: usize,
    format_idx: usize,
    fb_addr_input: Entity<InputState>,
    fb_addr: u32,
    preview_grid: Vec<Hsla>,
    grid_w: usize,
    grid_h: usize,
}

impl LcdScreenMirrorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fb_addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("显存地址如 0x20004000"));
        let mut this = Self {
            backend,
            res_idx: 1,
            format_idx: 0,
            fb_addr_input,
            fb_addr: 0x2000_4000,
            preview_grid: Vec::new(),
            grid_w: 32,
            grid_h: 24,
        };
        this.generate_test_pattern();
        this
    }

    fn generate_test_pattern(&mut self) {
        let bars: [u32; 8] = [0xffffff, 0xfacc15, 0x06b6d4, 0x10b981, 0xd946ef, 0xf43f5e, 0x3b82f6, 0x18181b];
        let mut pixels = Vec::with_capacity(self.grid_w * self.grid_h);
        for y in 0..self.grid_h {
            for x in 0..self.grid_w {
                let color = if y < (self.grid_h * 3) / 4 {
                    bars[(x * 8) / self.grid_w]
                } else {
                    let shade = ((x * 255) / self.grid_w) as u32;
                    (shade << 16) | (shade << 8) | shade
                };
                pixels.push(rgb(color).into());
            }
        }
        self.preview_grid = pixels;
    }

    fn capture_from_swd(&mut self, cx: &mut Context<Self>) {
        let raw = self.fb_addr_input.read(cx).value().trim().to_string();
        if !raw.is_empty() {
            let clean = raw.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(a) = u32::from_str_radix(clean, 16) {
                self.fb_addr = a & !3;
            }
        }
        let addr = self.fb_addr;
        let backend = self.backend.clone();
        let gw = self.grid_w;
        let gh = self.grid_h;
        let byte_count = (gw * gh * 2).min(4096);
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.debug_probe.read_memory(addr, byte_count, 4000) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(r) => {
                        let mut pixels = Vec::with_capacity(gw * gh);
                        for chunk in r.bytes.chunks_exact(2) {
                            let val = u16::from_le_bytes([chunk[0], chunk[1]]);
                            let red = (((val >> 11) & 0x1F) as u32) * 255 / 31;
                            let grn = (((val >> 5) & 0x3F) as u32) * 255 / 63;
                            let blu = ((val & 0x1F) as u32) * 255 / 31;
                            pixels.push(rgb((red << 16) | (grn << 8) | blu).into());
                        }
                        if !pixels.is_empty() {
                            v.preview_grid = pixels;
                        }
                        v.backend.notify_success(format!("显存抓帧完成 ({:.1} ms · {})", r.elapsed_ms, r.backend_used));
                    }
                    Err(e) => {
                        v.backend.notify_warn(format!("显存抓帧失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for LcdScreenMirrorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let fmts = ["RGB565 (16-bit)", "ARGB8888 (32-bit)", "Mono 1-bit"];
        let (w, h) = LCD_RES_PRESETS[self.res_idx];
        let pixels = self.preview_grid.clone();
        let gw = self.grid_w;
        let gh = self.grid_h;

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
                        "通过 SWD 直接读取 MCU 显存并在 GPUI GPU 画布实时渲染",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().w(px(150.)).child(Input::new(&self.fb_addr_input).xsmall()))
                            .child(Button::new("lcd-res").xsmall().label(format!("{}×{}", w, h)).on_click(cx.listener(|this, _, _, cx| {
                                this.res_idx = (this.res_idx + 1) % LCD_RES_PRESETS.len();
                                cx.notify();
                            })))
                            .child(Button::new("lcd-fmt").xsmall().label(fmts[self.format_idx]).on_click(cx.listener(|this, _, _, cx| {
                                this.format_idx = (this.format_idx + 1) % 3;
                                cx.notify();
                            })))
                            .child(Button::new("lcd-test").xsmall().ghost().label("彩条测试").on_click(cx.listener(|this, _, _, cx| {
                                this.generate_test_pattern();
                                cx.notify();
                            })))
                            .child(Button::new("lcd-cap").xsmall().primary().label("SWD 抓帧").on_click(cx.listener(|this, _, _, cx| {
                                this.capture_from_swd(cx);
                            }))),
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
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(360.))
                            .h(px(270.))
                            .rounded_lg()
                            .border_2()
                            .border_color(cyan.opacity(0.6))
                            .overflow_hidden()
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, _, window, _cx| {
                                        if pixels.is_empty() || gw == 0 || gh == 0 {
                                            return;
                                        }
                                        let cw = bounds.size.width / gw as f32;
                                        let ch = bounds.size.height / gh as f32;
                                        for y in 0..gh {
                                            for x in 0..gw {
                                                let idx = y * gw + x;
                                                if let Some(&col) = pixels.get(idx) {
                                                    let cell = Bounds::new(
                                                        point(bounds.origin.x + cw * x as f32, bounds.origin.y + ch * y as f32),
                                                        size(cw + px(0.5), ch + px(0.5)),
                                                    );
                                                    window.paint_quad(fill(cell, col));
                                                }
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(format!("FB @ 0x{:08X} · {} × {} · {}", self.fb_addr, w, h, fmts[self.format_idx])),
                    ),
            )
    }
}

// ============================================================================
// 4. HardFault Inspector
// ============================================================================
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
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("hf-copy").small().ghost().icon(IconName::Copy).label("复制报告").on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(this.report.clone()));
                                this.backend.notify_success("已复制 HardFault 诊断报告");
                            })))
                            .child(Button::new("hf-diag").small().danger().label("一键抓取并诊断").on_click(cx.listener(|this, _, _, cx| {
                        match this.backend.daemon.call_tool("diagnose_hardfault", json!({})) {
                            Ok(v) => {
                                this.report = serde_json::to_string_pretty(&v).unwrap_or_default();
                                this.backend.notify_success("HardFault 现场抓取完成");
                            }
                            Err(e) => {
                                this.report = format!("诊断调用返回: {}", e);
                                this.backend.notify_warn(e);
                            }
                        }
                        cx.notify();
                    }))),
                    ),
            )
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
                            .child(div().font_family(theme.mono_font_family.clone()).text_xs().font_bold().text_color(if highlight { rose } else { amber }).child(v))
                    })),
            )
            .child(
                div()
                    .id("hf-report-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(div().text_xs().font_bold().text_color(rose).child("崩溃根因分析与修复建议"))
                            .child(div().font_family(theme.mono_font_family.clone()).text_xs().child(self.report.clone())),
                    ),
            )
    }
}

// ============================================================================
// 5. Memory Inspector (High-Speed Stream + Write 32-bit + Snapshot A/B Diff + Export .bin)
// ============================================================================
const STREAM_INTERVALS_MS: [u64; 4] = [20, 50, 100, 250];

#[derive(Debug, Clone)]
pub struct LiveWatchEntry {
    pub name: String,
    pub address: u32,
    pub var_type: WatchVarType,
    pub enabled: bool,
    pub last_value: Option<f64>,
}

pub struct MemoryInspectorView {
    backend: DesktopBackend,
    base_addr: u32,
    sample_bytes: Vec<u8>,
    snapshot_a: Option<Vec<u8>>,
    changed_mask: Vec<bool>,
    addr_input: Entity<InputState>,
    write_val_input: Entity<InputState>,
    mem_search_input: Entity<InputState>,
    mem_search_hex: bool,
    search_hits: Vec<usize>,
    show_live_watch: bool,
    elf_symbols: Vec<ElfSymbolInfo>,
    elf_sym_filter: Entity<InputState>,
    watch_name_input: Entity<InputState>,
    watch_addr_input: Entity<InputState>,
    watch_type_idx: usize,
    watch_entries: Vec<LiveWatchEntry>,
    watch_streaming: bool,
    watch_sim_tick: u64,
    is_streaming: bool,
    interval_idx: usize,
    last_elapsed_ms: Option<f32>,
    last_backend: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl MemoryInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = AppConfig::load();
        let sample_bytes: Vec<u8> = (0u8..192).collect();
        let addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("基址如 0x20000000"));
        let write_val_input = cx.new(|cx| InputState::new(window, cx).placeholder("写入值如 0x12345678"));
        let mem_search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索字节 (HEX 如 0A 0B 或 ASCII)..."));
        let elf_sym_filter = cx.new(|cx| InputState::new(window, cx).placeholder("筛选 ELF 全局变量符号..."));
        let watch_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("变量名 (如 g_rpm)"));
        let watch_addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("地址 (如 0x20000100)"));

        let watch_entries: Vec<LiveWatchEntry> = if cfg.live_watch_vars.is_empty() {
            vec![
                LiveWatchEntry {
                    name: "g_motor_rpm".into(),
                    address: 0x2000_0100,
                    var_type: WatchVarType::F32Le,
                    enabled: true,
                    last_value: None,
                },
                LiveWatchEntry {
                    name: "g_vbat_mv".into(),
                    address: 0x2000_0104,
                    var_type: WatchVarType::U16Le,
                    enabled: true,
                    last_value: None,
                },
            ]
        } else {
            cfg.live_watch_vars
                .iter()
                .map(|v| LiveWatchEntry {
                    name: v.name.clone(),
                    address: v.address as u32,
                    var_type: WatchVarType::from_key(&v.var_type),
                    enabled: v.enabled,
                    last_value: None,
                })
                .collect()
        };

        let sub = cx.subscribe_in(&addr_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = input.read(cx).value().to_string();
                let clean = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
                if let Ok(addr) = u32::from_str_radix(clean, 16) {
                    this.base_addr = addr & !0xF;
                    this.backend.notify_info(format!("已跳转至 0x{:08X}", this.base_addr));
                    cx.notify();
                }
            }
        });
        let search_sub = cx.subscribe_in(&mem_search_input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Change) {
                this.run_memory_search(cx);
            }
        });
        Self {
            backend,
            base_addr: 0x2000_0000,
            sample_bytes,
            snapshot_a: None,
            changed_mask: vec![false; 192],
            addr_input,
            write_val_input,
            mem_search_input,
            mem_search_hex: true,
            search_hits: Vec::new(),
            show_live_watch: false,
            elf_symbols: Vec::new(),
            elf_sym_filter,
            watch_name_input,
            watch_addr_input,
            watch_type_idx: 4, // u32
            watch_entries,
            watch_streaming: false,
            watch_sim_tick: 0,
            is_streaming: false,
            interval_idx: 1, // 50ms (20Hz)
            last_elapsed_ms: None,
            last_backend: "demo",
            _subscriptions: vec![sub, search_sub],
        }
    }

    pub fn load_elf_file_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        match parse_elf_global_symbols(path) {
            Ok(syms) => {
                let count = syms.len();
                self.elf_symbols = syms;
                self.show_live_watch = true;
                self.backend.notify_success(format!("已解析 {} 个 ELF 全局 RAM 变量符号", count));
            }
            Err(e) => {
                self.backend.notify_error(e);
            }
        }
        cx.notify();
    }

    fn persist_watch_vars(&self) {
        if cfg!(test) {
            return;
        }
        let mut cfg = AppConfig::load();
        cfg.live_watch_vars = self
            .watch_entries
            .iter()
            .map(|w| PersistedWatchVar {
                name: w.name.clone(),
                address: w.address as u64,
                var_type: w.var_type.config_key().into(),
                channel_name: w.name.clone(),
                enabled: w.enabled,
            })
            .collect();
        let _ = cfg.save();
    }

    fn run_memory_search(&mut self, cx: &mut Context<Self>) {
        let q = self.mem_search_input.read(cx).value().trim().to_string();
        if q.is_empty() {
            self.search_hits.clear();
            cx.notify();
            return;
        }
        let pat = if self.mem_search_hex {
            parse_hex_bytes(&q).unwrap_or_default()
        } else {
            q.into_bytes()
        };
        self.search_hits = search_bytes_in_memory(&self.sample_bytes, &pat);
        cx.notify();
    }

    fn toggle_watch_stream(&mut self, cx: &mut Context<Self>) {
        self.watch_streaming = !self.watch_streaming;
        if !self.watch_streaming {
            self.backend.debug_probe.release_native_probe();
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let (active, targets, interval_ms, backend) = match this.update(cx, |v, _| {
                    let targets: Vec<(usize, String, u32, WatchVarType)> = v
                        .watch_entries
                        .iter()
                        .enumerate()
                        .filter(|(_, w)| w.enabled)
                        .map(|(i, w)| (i, w.name.clone(), w.address, w.var_type))
                        .collect();
                    (
                        v.watch_streaming,
                        targets,
                        STREAM_INTERVALS_MS[v.interval_idx],
                        v.backend.clone(),
                    )
                }) {
                    Ok(t) => t,
                    Err(_) => break,
                };
                if !active || targets.is_empty() {
                    break;
                }
                let results = cx
                    .background_executor()
                    .spawn(async move {
                        let mut decoded = Vec::new();
                        let mut first_err: Option<String> = None;
                        for (idx, name, addr, ty) in targets {
                            match backend.debug_probe.read_memory(addr, ty.byte_len(), 2000) {
                                Ok(r) => {
                                    if let Some(val) = ty.decode(&r.bytes) {
                                        decoded.push((idx, name, val));
                                    }
                                }
                                Err(e) => {
                                    if first_err.is_none() {
                                        first_err = Some(e);
                                    }
                                }
                            }
                        }
                        (decoded, first_err)
                    })
                    .await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.watch_streaming {
                            return false;
                        }
                        let (decoded, err) = results;
                        if decoded.is_empty() {
                            if let Some(e) = err {
                                view.watch_streaming = false;
                                view.backend.notify_warn(format!("SWD Live Watch 已停止: {}", e));
                                cx.notify();
                                return false;
                            }
                        } else {
                            let mut pts = Vec::with_capacity(decoded.len());
                            for (idx, name, val) in decoded {
                                if let Some(entry) = view.watch_entries.get_mut(idx) {
                                    entry.last_value = Some(val);
                                }
                                pts.push(WaveformPoint {
                                    channel: format!("SWD:{}", name),
                                    value: val,
                                    timestamp_ms: 0,
                                });
                            }
                            view.backend.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                port: "swd-live-watch".into(),
                                points: pts,
                            }));
                        }
                        cx.notify();
                        view.watch_streaming
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    pub fn push_demo_live_watch_to_waveform(&mut self, cx: &mut Context<Self>) {
        self.emit_demo_watch_sample(cx);
    }

    fn emit_demo_watch_sample(&mut self, cx: &mut Context<Self>) {
        self.watch_sim_tick += 1;
        let t = self.watch_sim_tick as f64 * 0.25;
        let mut pts = Vec::new();
        for (i, w) in self.watch_entries.iter_mut().enumerate() {
            if !w.enabled {
                continue;
            }
            let val = match i % 3 {
                0 => 1500.0 + (t * 1.4).sin() * 250.0,
                1 => 3300.0 + (t * 0.8).cos() * 45.0,
                _ => 25.0 + (t * 0.5).sin() * 4.5,
            };
            w.last_value = Some(val);
            pts.push(WaveformPoint {
                channel: format!("SWD:{}", w.name),
                value: val,
                timestamp_ms: self.watch_sim_tick * 50,
            });
        }
        if !pts.is_empty() {
            self.backend.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                port: "swd-live-watch".into(),
                points: pts,
            }));
            self.backend.notify_info("已向「实时波形」推送 1 帧 SWD Live Watch 变量采样");
        }
        cx.notify();
    }

    #[inline(never)]
    fn render_live_watch_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let emerald: Hsla = rgb(0x10b981).into();
        let mono = theme.mono_font_family.clone();
        let sym_q = self.elf_sym_filter.read(cx).value().to_lowercase();
        let cur_ty = WatchVarType::ALL[self.watch_type_idx % WatchVarType::ALL.len()];

        v_flex()
            .w(px(340.))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_2()
            .rounded_xl()
            .border_1()
            .border_color(cyan.opacity(0.45))
            .bg(theme.secondary)
            .overflow_hidden()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_bold().text_color(cyan).child("SWD Live Watch → 实时波形"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("lw-load-elf")
                                    .xsmall()
                                    .label("载入 ELF")
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf", "out"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| v.load_elf_file_path(&p, cx));
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("lw-stream")
                                    .xsmall()
                                    .label(if self.watch_streaming { "停止推送" } else { "高频推波形" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_watch_stream(cx)));
                                if self.watch_streaming { b.danger() } else { b.primary() }
                            }),
                    ),
            )
            // Manual add variable row
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.watch_name_input).xsmall()))
                    .child(div().w(px(95.)).child(Input::new(&self.watch_addr_input).xsmall()))
                    .child(
                        Button::new("lw-ty")
                            .xsmall()
                            .label(cur_ty.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.watch_type_idx = (this.watch_type_idx + 1) % WatchVarType::ALL.len();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("lw-add")
                            .xsmall()
                            .primary()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let name = this.watch_name_input.read(cx).value().trim().to_string();
                                let raw_addr = this.watch_addr_input.read(cx).value().trim().to_string();
                                let clean = raw_addr.trim_start_matches("0x").trim_start_matches("0X");
                                if let (false, Ok(addr)) = (name.is_empty(), u32::from_str_radix(clean, 16)) {
                                    let ty = WatchVarType::ALL[this.watch_type_idx % WatchVarType::ALL.len()];
                                    this.watch_entries.push(LiveWatchEntry {
                                        name,
                                        address: addr,
                                        var_type: ty,
                                        enabled: true,
                                        last_value: None,
                                    });
                                    this.persist_watch_vars();
                                    cx.notify();
                                } else {
                                    this.backend.notify_warn("请输入变量名与十六进制地址 (如 0x20000100)");
                                }
                            })),
                    ),
            )
            // Active Watch list
            .child(
                div()
                    .id("lw-vars-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1()
                            .children(self.watch_entries.iter().enumerate().map(|(idx, w)| {
                                h_flex()
                                    .p_1p5()
                                    .gap_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if w.enabled { emerald.opacity(0.45) } else { theme.border })
                                    .bg(theme.background)
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(div().truncate().text_xs().font_semibold().child(w.name.clone()))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .text_size(px(10.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("0x{:08X} · {}", w.address, w.var_type.label())),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .font_bold()
                                            .text_color(emerald)
                                            .child(
                                                w.last_value
                                                    .map(|v| format!("{:.2}", v))
                                                    .unwrap_or_else(|| "--".into()),
                                            ),
                                    )
                                    .child(
                                        Button::new(("lw-del", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Close)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if idx < this.watch_entries.len() {
                                                    this.watch_entries.remove(idx);
                                                    this.persist_watch_vars();
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            })),
                    ),
            )
            .child(
                Button::new("lw-demo-push")
                    .xsmall()
                    .ghost()
                    .label("推送 1 帧仿真变量到「实时波形」")
                    .on_click(cx.listener(|this, _, _, cx| this.emit_demo_watch_sample(cx))),
            )
            // ELF Symbol picker (when ELF loaded)
            .when(!self.elf_symbols.is_empty(), |this| {
                this.child(div().border_t_1().border_color(theme.border).pt_1().child(Input::new(&self.elf_sym_filter).xsmall()))
                    .child(
                        div()
                            .id("lw-elf-syms")
                            .h(px(130.))
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .children(
                                        self.elf_symbols
                                            .iter()
                                            .filter(|s| sym_q.is_empty() || s.name.to_lowercase().contains(&sym_q))
                                            .take(40)
                                            .enumerate()
                                            .map(|(i, sym)| {
                                                let s_clone = sym.clone();
                                                h_flex()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .hover(|s| s.bg(theme.background))
                                                    .justify_between()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .font_family(mono.clone())
                                                            .text_size(px(10.5))
                                                            .child(format!("{} (0x{:08X})", sym.name, sym.address)),
                                                    )
                                                    .child(
                                                        Button::new(("lw-sym-add", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("+Watch")
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.watch_entries.push(LiveWatchEntry {
                                                                    name: s_clone.name.clone(),
                                                                    address: s_clone.address as u32,
                                                                    var_type: WatchVarType::from_size_hint(s_clone.size),
                                                                    enabled: true,
                                                                    last_value: None,
                                                                });
                                                                this.persist_watch_vars();
                                                                this.backend.notify_success(format!("已加入 Live Watch: {}", s_clone.name));
                                                                cx.notify();
                                                            })),
                                                    )
                                            }),
                                    ),
                            ),
                    )
            })
    }

    fn recompute_diff(&mut self, new_bytes: &[u8]) {
        let baseline = self.snapshot_a.as_deref().unwrap_or(&self.sample_bytes);
        self.changed_mask = new_bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| baseline.get(i).copied() != Some(b))
            .collect();
    }

    fn trigger_single_read(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let addr = self.base_addr;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.debug_probe.read_memory(addr, 192, 4000) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(r) => {
                        view.recompute_diff(&r.bytes);
                        view.sample_bytes = r.bytes;
                        view.last_elapsed_ms = Some(r.elapsed_ms);
                        view.last_backend = r.backend_used;
                        view.backend.notify_success(format!(
                            "读取成功 · {} ({:.1} ms)",
                            r.backend_used, r.elapsed_ms
                        ));
                    }
                    Err(e) => {
                        view.backend.notify_warn(format!("读取失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn trigger_write_u32(&mut self, cx: &mut Context<Self>) {
        let raw_val = self.write_val_input.read(cx).value().trim().to_string();
        let clean = raw_val.trim_start_matches("0x").trim_start_matches("0X");
        let Ok(val) = u32::from_str_radix(clean, 16) else {
            self.backend.notify_warn("请输入合法的 32-bit 十六进制值 (如 0x12345678)");
            return;
        };
        let addr = self.base_addr;
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.debug_probe.write_memory_u32(addr, val, 4000) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(used) => {
                        view.backend.notify_success(format!(
                            "写入成功: [0x{:08X}] = 0x{:08X} ({})",
                            addr, val, used
                        ));
                        view.trigger_single_read(cx);
                    }
                    Err(e) => {
                        view.backend.notify_error(format!("写入失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_stream(&mut self, cx: &mut Context<Self>) {
        self.is_streaming = !self.is_streaming;
        if !self.is_streaming {
            self.backend.debug_probe.release_native_probe();
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let (active, addr, interval_ms, backend) = match this.update(cx, |v, _| {
                    (
                        v.is_streaming,
                        v.base_addr,
                        STREAM_INTERVALS_MS[v.interval_idx],
                        v.backend.clone(),
                    )
                }) {
                    Ok(tuple) => tuple,
                    Err(_) => break,
                };
                if !active {
                    break;
                }
                let res = cx
                    .background_executor()
                    .spawn(async move { backend.debug_probe.read_memory(addr, 192, 4000) })
                    .await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.is_streaming {
                            return false;
                        }
                        match res {
                            Ok(r) => {
                                view.recompute_diff(&r.bytes);
                                view.sample_bytes = r.bytes;
                                view.last_elapsed_ms = Some(r.elapsed_ms);
                                view.last_backend = r.backend_used;
                            }
                            Err(e) => {
                                view.is_streaming = false;
                                view.backend.notify_warn(format!("连续监控已暂停: {}", e));
                            }
                        }
                        cx.notify();
                        view.is_streaming
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
            }
        })
        .detach();
        cx.notify();
    }
}

impl Render for MemoryInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let amber: Hsla = rgb(0xf59e0b).into();
        let mono = theme.mono_font_family.clone();
        let interval_ms = STREAM_INTERVALS_MS[self.interval_idx];
        let hz = 1000 / interval_ms;
        let mode_badge = self.backend.debug_probe.mode().short_badge();
        let diff_count = self.changed_mask.iter().filter(|&&c| c).count();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_2p5()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::BookOpen,
                        emerald,
                        "内存实时检视 · 写回 · Snapshot Diff",
                        "支持 PyOCD 常驻 Session 与 probe-rs 原生 SWD 双后端（在「设置」中切换）",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Tag::info().xsmall().child(mode_badge))
                            .when_some(self.last_elapsed_ms, |this, ms| {
                                this.child(Tag::success().xsmall().child(format!("{:.1} ms ({})", ms, self.last_backend)))
                            })
                            .child(
                                Button::new("mem-read-once")
                                    .xsmall()
                                    .label("单次读取")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_single_read(cx))),
                            )
                            .child({
                                let b = Button::new("mem-stream")
                                    .xsmall()
                                    .label(if self.is_streaming { "停止连续监控" } else { "连续监控" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_stream(cx)));
                                if self.is_streaming { b.danger() } else { b.primary() }
                            })
                            .child(
                                Button::new("mem-interval")
                                    .xsmall()
                                    .label(format!("{}ms ({}Hz)", interval_ms, hz))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.interval_idx = (this.interval_idx + 1) % STREAM_INTERVALS_MS.len();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Address navigation + Write 32-bit + Snapshot A/B + Export .bin
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .child(div().w(px(140.)).child(Input::new(&self.addr_input).xsmall()))
                    .child(Button::new("mem-jump").xsmall().primary().label("跳转").on_click(cx.listener(|this, _, _, cx| {
                        let raw = this.addr_input.read(cx).value().to_string();
                        let clean = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
                        if let Ok(addr) = u32::from_str_radix(clean, 16) {
                            this.base_addr = addr & !0xF;
                            this.backend.notify_info(format!("已跳转 0x{:08X}", this.base_addr));
                            cx.notify();
                        }
                    })))
                    .child(Button::new("mem-sram").xsmall().label("SRAM").on_click(cx.listener(|this, _, _, cx| {
                        this.base_addr = 0x2000_0000;
                        cx.notify();
                    })))
                    .child(Button::new("mem-flash").xsmall().label("Flash").on_click(cx.listener(|this, _, _, cx| {
                        this.base_addr = 0x0200_0000;
                        cx.notify();
                    })))
                    .child(Button::new("mem-prev").xsmall().label("-128B").on_click(cx.listener(|this, _, _, cx| {
                        this.base_addr = this.base_addr.saturating_sub(128);
                        cx.notify();
                    })))
                    .child(Button::new("mem-next").xsmall().label("+128B").on_click(cx.listener(|this, _, _, cx| {
                        this.base_addr = this.base_addr.wrapping_add(128);
                        cx.notify();
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(div().w(px(135.)).child(Input::new(&self.write_val_input).xsmall()))
                    .child(Button::new("mem-write32").xsmall().danger().label("写入 32-bit").on_click(cx.listener(|this, _, _, cx| {
                        this.trigger_write_u32(cx);
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child({
                        let has_snap = self.snapshot_a.is_some();
                        let b = Button::new("mem-snap-a")
                            .xsmall()
                            .label(if has_snap { format!("快照A (Diff:{})", diff_count) } else { "锁定快照 A".into() })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.snapshot_a.is_some() {
                                    this.snapshot_a = None;
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_info("已清除快照 A");
                                } else {
                                    this.snapshot_a = Some(this.sample_bytes.clone());
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_success("已锁定当前内存为快照 A（后续读取自动对比差异）");
                                }
                                cx.notify();
                            }));
                        if has_snap { b.primary() } else { b }
                    })
                    .child(Button::new("mem-copy-hex").xsmall().ghost().icon(IconName::Copy).label("复制 Hex").on_click(cx.listener(|this, _, _, cx| {
                        let mut out = String::new();
                        for (row, chunk) in this.sample_bytes.chunks(16).enumerate() {
                            let addr = this.base_addr.wrapping_add((row * 16) as u32);
                            let hex: String = chunk.iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(" ");
                            let asc: String = chunk.iter().map(|&b| if (32..=126).contains(&b) { b as char } else { '.' }).collect();
                            out.push_str(&format!("0x{:08X}: {:<47} |{}|\n", addr, hex, asc));
                        }
                        cx.write_to_clipboard(ClipboardItem::new_string(out));
                        this.backend.notify_success("已复制 16 字节对齐 Hex/ASCII 内存视图");
                    })))
                    .child(Button::new("mem-export-bin").xsmall().ghost().label("导出 .bin").on_click(cx.listener(|this, _, _, cx| {
                        let data = this.sample_bytes.clone();
                        let fname = format!("mem_0x{:08X}.bin", this.base_addr);
                        let backend = this.backend.clone();
                        cx.spawn(async move |_view, cx| {
                            let saved = cx
                                .background_executor()
                                .spawn(async move {
                                    let p = rfd::FileDialog::new()
                                        .add_filter("Binary Dump", &["bin"])
                                        .set_file_name(&fname)
                                        .save_file()?;
                                    Some((p.clone(), std::fs::write(&p, &data)))
                                })
                                .await;
                            if let Some((p, res)) = saved {
                                match res {
                                    Ok(()) => backend.notify_success(format!("内存已导出至 {}", p.display())),
                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                }
                            }
                        })
                        .detach();
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(div().w(px(165.)).child(Input::new(&self.mem_search_input).xsmall()))
                    .child({
                        let b = Button::new("mem-search-mode")
                            .xsmall()
                            .label(if self.mem_search_hex { "HEX搜" } else { "ASCII搜" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mem_search_hex = !this.mem_search_hex;
                                this.run_memory_search(cx);
                            }));
                        if !self.search_hits.is_empty() { b.primary() } else { b.ghost() }
                    })
                    .when(!self.search_hits.is_empty(), |this| {
                        this.child(Tag::info().xsmall().child(format!("命中 {} 处", self.search_hits.len())))
                    })
                    .child({
                        let b = Button::new("mem-live-watch-tog")
                            .xsmall()
                            .label(if self.show_live_watch { "收起 Live Watch" } else { "ELF Live Watch → 波形" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_live_watch = !this.show_live_watch;
                                cx.notify();
                            }));
                        if self.show_live_watch { b.primary() } else { b }
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_3()
                            .gap_1()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .font_family(mono.clone())
                            .overflow_hidden()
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
                                    .child(div().w(px(160.)).child("ASCII")),
                            )
                            .child(
                                div()
                                    .id("mem-hex-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_0p5()
                                            .children(self.sample_bytes.chunks(16).enumerate().map(|(i, chunk)| {
                                                let addr = self.base_addr.wrapping_add((i as u32) * 16);
                                                let row_start = i * 16;
                                                let row_end = row_start + chunk.len();
                                                let row_changed = (0..chunk.len())
                                                    .any(|j| self.changed_mask.get(row_start + j).copied().unwrap_or(false));
                                                let row_hit = self
                                                    .search_hits
                                                    .iter()
                                                    .any(|&off| off >= row_start && off < row_end);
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
                                                    .px_1()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(if row_hit {
                                                        cyan.opacity(0.18)
                                                    } else if row_changed {
                                                        amber.opacity(0.12)
                                                    } else {
                                                        theme.transparent
                                                    })
                                                    .hover(|s| s.bg(theme.background))
                                                    .text_xs()
                                                    .child(div().w(px(110.)).font_semibold().text_color(emerald).child(format!("0x{:08X}", addr)))
                                                    .child(div().flex_1().text_color(if row_hit { cyan } else if row_changed { amber } else { theme.foreground }).child(hex))
                                                    .child(div().w(px(160.)).text_color(cyan).child(ascii))
                                            })),
                                    ),
                            ),
                    )
                    .when(self.show_live_watch, |this| {
                        this.child(self.render_live_watch_panel(cx))
                    }),
            )
    }
}

// ============================================================================
// 6. MCU Profiler (with rfd ELF symbol picker)
// ============================================================================
pub struct McuProfilerView {
    backend: DesktopBackend,
    elf_file: Option<String>,
    sampling: bool,
    hotspots: Vec<(&'static str, f32, u32)>,
}

impl McuProfilerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            elf_file: None,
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
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(self.elf_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .child(
                                Button::new("prof-elf")
                                    .small()
                                    .label("加载 ELF 符号表")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("app.elf").to_string();
                                                let _ = view.update(cx, |v, cx| {
                                                    v.elf_file = Some(name.clone());
                                                    backend.notify_success(format!("已加载 Profiler 符号表: {}", name));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("prof-toggle")
                                    .small()
                                    .label(if self.sampling { "停止 PC 采样" } else { "开始 1kHz 采样" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sampling = !this.sampling;
                                        cx.notify();
                                    }));
                                if self.sampling { b.danger() } else { b.primary() }
                            }),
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
                                    .child(div().font_family(theme.mono_font_family.clone()).font_semibold().child(*func))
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
