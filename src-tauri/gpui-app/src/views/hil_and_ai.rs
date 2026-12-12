use gpui::{div, prelude::*, px, rgb, ClipboardItem, Context, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::json;

// 1. HIL Test Sequencer
pub struct HilTestSequencerView {
    steps: Vec<(&'static str, &'static str)>,
    completed_steps: usize,
    running: bool,
}

impl HilTestSequencerView {
    pub fn new() -> Self {
        Self {
            steps: vec![
                ("Step 1 · 校验 HIL YAML 测试计划", "validate_hiltest"),
                ("Step 2 · 串口打开与波特率同步 (115200)", "serial.open"),
                ("Step 3 · DAPLink 硬件复位并等待 Boot Banner", "serial.reset"),
                ("Step 4 · 发送 AT+SELFTEST 并断言 OK", "serial.expect"),
                ("Step 5 · 导出 JUnit / HTML 自动化测试报告", "report.export"),
            ],
            completed_steps: 0,
            running: false,
        }
    }
}

impl Render for HilTestSequencerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let blue: Hsla = rgb(0x3b82f6).into();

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
                                    .child(Icon::new(IconName::Redo2).small().text_color(blue)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child("HIL 硬件在环自动化测试编排器"))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("UI / CLI / MCP 共用 hil-runtime 原生执行引擎")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("hil-step")
                                    .small()
                                    .label("单步推进")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.completed_steps < this.steps.len() {
                                            this.completed_steps += 1;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("hil-run")
                                    .small()
                                    .primary()
                                    .label(if self.running { "停止序列" } else { "运行全部" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.running = !this.running;
                                        if this.running {
                                            this.completed_steps = this.steps.len();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("hil-reset")
                                    .small()
                                    .ghost()
                                    .label("重置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.running = false;
                                        this.completed_steps = 0;
                                        cx.notify();
                                    })),
                            ),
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
                    .children(self.steps.iter().enumerate().map(|(i, (title, action))| {
                        let status_tag = if i < self.completed_steps {
                            Tag::success().xsmall().child("PASS")
                        } else if self.running && i == self.completed_steps {
                            Tag::warning().xsmall().child("RUNNING")
                        } else {
                            Tag::secondary().xsmall().child("READY")
                        };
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
                                    .gap_2()
                                    .items_center()
                                    .child(div().text_xs().font_semibold().child(*title))
                                    .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(*action)),
                            )
                            .child(status_tag)
                    })),
            )
    }
}

// 2. AI Copilot / MCP Console
pub struct AiCopilotView {
    backend: DesktopBackend,
    last_tool: &'static str,
    last_response: String,
}

impl AiCopilotView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            last_tool: "ready",
            last_response: "MCP (Model Context Protocol) JSON-RPC 2.0 硬件工具台就绪。\n点击左侧任意硬件工具即可通过 stdio RPC 直接调用并返回结构化结果。".into(),
        }
    }
}

impl Render for AiCopilotView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fuchsia: Hsla = rgb(0xd946ef).into();
        let tools = [
            ("list_probes", "扫描总线上的 DAPLink / J-Link 硬件探针"),
            ("read_core_registers", "读取 ARM Cortex-M 核心寄存器现场"),
            ("read_memory", "按地址读取目标 MCU 内存/外设寄存器"),
            ("write_memory", "免编译直接修改内存变量或外设寄存器"),
            ("flash_firmware", "通过 SWD 烧录 .bin / .hex / .elf 固件"),
            ("reset_target", "触发 SWD 硬件复位或 Reset & Halt"),
            ("diagnose_hardfault", "抓取 SCB 故障寄存器并输出根因诊断"),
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
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(fuchsia.opacity(0.14))
                                    .border_1()
                                    .border_color(fuchsia.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Bot).small().text_color(fuchsia)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child("AI Copilot & 原生 MCP 工具控制台"))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("stdio JSON-RPC 2.0 · 支持 Claude / Cursor / Antigravity / Codex")),
                            ),
                    )
                    .child(Tag::primary().small().child("7 MCP Tools")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Scrollable Tool catalog cards
                    .child(
                        div()
                            .id("mcp-tools-scroll")
                            .w(px(320.))
                            .p_2p5()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .children(tools.into_iter().enumerate().map(|(i, (tool, desc))| {
                                        let selected = self.last_tool == tool;
                                        h_flex()
                                            .id(("mcp-card", i))
                                            .p_2()
                                            .justify_between()
                                            .items_center()
                                            .rounded_lg()
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(if selected { fuchsia } else { theme.border })
                                            .bg(if selected { fuchsia.opacity(0.12) } else { theme.background })
                                            .hover(|s| s.border_color(fuchsia.opacity(0.65)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.last_tool = tool;
                                                match this.backend.daemon.call_tool(tool, json!({})) {
                                                    Ok(v) => this.last_response = serde_json::to_string_pretty(&v).unwrap_or_default(),
                                                    Err(e) => this.last_response = format!("[MCP {}]\n{}", tool, e),
                                                }
                                                cx.notify();
                                            }))
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(div().font_family(theme.mono_font_family.clone()).text_xs().font_semibold().text_color(fuchsia).child(tool))
                                                    .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(desc)),
                                            )
                                    })),
                            ),
                    )
                    // Right: Scrollable Monospace JSON Response Inspector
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
                                    .justify_between()
                                    .items_center()
                                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child(format!("JSON-RPC 响应视图 ({})", self.last_tool)))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                Button::new("mcp-copy-resp")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Copy)
                                                    .label("复制响应")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.write_to_clipboard(ClipboardItem::new_string(this.last_response.clone()));
                                                    })),
                                            )
                                            .child(Tag::secondary().xsmall().child("JSON-RPC 2.0")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("mcp-resp-scroll")
                                    .flex_1()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .font_family(theme.mono_font_family.clone())
                                    .overflow_y_scroll()
                                    .text_xs()
                                    .child(self.last_response.clone()),
                            ),
                    ),
            )
    }
}
