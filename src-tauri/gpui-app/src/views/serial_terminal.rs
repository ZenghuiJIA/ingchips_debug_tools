use crate::i18n::{tr, Locale};
use gpui::{
    div, prelude::*, px, rgb, Context, Entity, Hsla, SharedString, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    modbus::{build_ascii_request, build_rtu_request, ModbusFunction},
    serial::{encode_command, DeviceKind, LineEnding, PortInfo},
    BackendEvent, DesktopBackend,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const MAX_LOG_LINES: usize = 1500;
const BAUD_RATES: [u32; 6] = [9600, 38400, 115200, 230400, 460800, 921600];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightDrawer {
    None,
    CommandGroup,
    Triggers,
    Modbus,
    IngFlash,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub direction: &'static str, // "RX", "TX", "SYS", "ERR"
    pub text: String,
    pub raw: Vec<u8>,
    pub timestamp_ms: u64,
}

pub struct SerialTerminalView {
    backend: DesktopBackend,
    pub locale: Locale,
    ports: Vec<PortInfo>,
    selected_port_idx: usize,
    baud_idx: usize,
    is_connected: bool,
    dtr: bool,
    rts: bool,
    hex_mode: bool,
    show_timestamp: bool,
    auto_scroll: bool,
    line_ending: LineEnding,
    checksum_algo: ChecksumAlgo,
    drawer: RightDrawer,
    rx_bytes: usize,
    tx_bytes: usize,
    logs: Arc<Mutex<VecDeque<LogEntry>>>,
    cmd_input: Entity<InputState>,
    filter_input: Entity<InputState>,
    modbus_slave: u8,
    modbus_func: ModbusFunction,
    modbus_addr: u16,
    modbus_qty: u16,
    modbus_preview: String,
    status_msg: Option<String>,
    _sub_id: u64,
}

impl SerialTerminalView {
    pub fn new(backend: DesktopBackend, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ports = backend.serial.list_ports();
        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(256)));
        logs.lock().unwrap().push_back(LogEntry {
            direction: "SYS",
            text: "AI-HIL Native GPUI 串口终端就绪 — 零 WebView2 零 IPC 序列化，支持最高 921600 bps 无损直通".into(),
            raw: Vec::new(),
            timestamp_ms: 0,
        });

        let logs_ref = Arc::clone(&logs);
        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::SerialRx(rx) = ev {
                let mut q = logs_ref.lock().unwrap();
                if q.len() >= MAX_LOG_LINES {
                    q.pop_front();
                }
                let text = String::from_utf8_lossy(&rx.data).to_string();
                q.push_back(LogEntry {
                    direction: "RX",
                    text,
                    raw: rx.data.clone(),
                    timestamp_ms: rx.timestamp_ms,
                });
            }
        });

        let cmd_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入发送指令 (支持文本或 HEX 如 AA 55 01)..."));
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("过滤日志关键字..."));
        let rtu = build_rtu_request(1, ModbusFunction::ReadHoldingRegisters, 0, 2);
        let modbus_preview = format!("RTU: {}", format_hex_bytes(&rtu));

        Self {
            backend,
            locale,
            ports,
            selected_port_idx: 0,
            baud_idx: 2, // 115200
            is_connected: false,
            dtr: false,
            rts: false,
            hex_mode: false,
            show_timestamp: true,
            auto_scroll: true,
            line_ending: LineEnding::Crlf,
            checksum_algo: ChecksumAlgo::None,
            drawer: RightDrawer::CommandGroup,
            rx_bytes: 0,
            tx_bytes: 0,
            logs,
            cmd_input,
            filter_input,
            modbus_slave: 1,
            modbus_func: ModbusFunction::ReadHoldingRegisters,
            modbus_addr: 0,
            modbus_qty: 2,
            modbus_preview,
            status_msg: None,
            _sub_id: sub_id,
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn is_connected(&self) -> bool {
        self.is_connected
    }

    pub fn log_count(&self) -> usize {
        self.logs.lock().unwrap().len()
    }

    pub fn refresh_ports(&mut self, cx: &mut Context<Self>) {
        self.ports = self.backend.serial.list_ports();
        if self.selected_port_idx >= self.ports.len() {
            self.selected_port_idx = 0;
        }
        self.push_sys_log(format!("串口扫描完成：发现 {} 个可用设备", self.ports.len()));
        cx.notify();
    }

    pub fn push_sys_log(&mut self, msg: impl Into<String>) {
        let mut q = self.logs.lock().unwrap();
        if q.len() >= MAX_LOG_LINES {
            q.pop_front();
        }
        q.push_back(LogEntry {
            direction: "SYS",
            text: msg.into(),
            raw: Vec::new(),
            timestamp_ms: 0,
        });
    }

    pub fn send_payload(&mut self, text: &str, cx: &mut Context<Self>) {
        match encode_command(text, self.line_ending, self.checksum_algo) {
            Ok(bytes) => {
                self.tx_bytes += bytes.len();
                let port = self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone());
                if self.is_connected {
                    if let Some(p) = port {
                        if let Err(e) = self.backend.serial.send(&p, &bytes) {
                            self.status_msg = Some(e.clone());
                            self.push_sys_log(format!("发送失败: {}", e));
                        }
                    }
                }
                let mut q = self.logs.lock().unwrap();
                if q.len() >= MAX_LOG_LINES {
                    q.pop_front();
                }
                q.push_back(LogEntry {
                    direction: "TX",
                    text: format!(
                        "{}  [{} · {}]",
                        text,
                        self.line_ending.label(),
                        self.checksum_algo.label()
                    ),
                    raw: bytes,
                    timestamp_ms: 0,
                });
                cx.notify();
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(format!("编码错误: {}", e));
                cx.notify();
            }
        }
    }

    pub fn inject_demo_rx(&mut self, cx: &mut Context<Self>) {
        let demo_bytes = b"[INFO] ING9188xx Boot OK | Vbat=3.31V | roll:12.4, pitch:-3.2, yaw:0.8\r\n".to_vec();
        self.rx_bytes += demo_bytes.len();
        self.backend.events.emit(BackendEvent::SerialRx(hil_desktop_core::event_bus::SerialRxEvent {
            port: "SIM0".into(),
            data: demo_bytes,
            timestamp_ms: 1024,
        }));
        cx.notify();
    }

    fn toggle_connection(&mut self, cx: &mut Context<Self>) {
        if self.is_connected {
            if let Some(p) = self.ports.get(self.selected_port_idx) {
                self.backend.serial.close(&p.port_name);
            }
            self.is_connected = false;
            self.push_sys_log("串口会话已断开");
            cx.notify();
            return;
        }
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("当前未检测到物理串口，可点击「注入仿真日志」体验实时日志与遥测波形");
            cx.notify();
            return;
        };
        let baud = BAUD_RATES[self.baud_idx];
        match self.backend.serial.open(&port.port_name, baud, port.is_daplink) {
            Ok(()) => {
                self.is_connected = true;
                self.push_sys_log(format!("已连接 {} @ {} bps", port.port_name, baud));
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(e);
            }
        }
        cx.notify();
    }

    fn trigger_reset(&mut self, bootloader: bool, cx: &mut Context<Self>) {
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("未选择串口");
            cx.notify();
            return;
        };
        if !port.is_daplink {
            self.push_sys_log("安全拦截：仅 DAPLink 设备支持硬件 RTS/DTR 复位时序");
            cx.notify();
            return;
        }
        match self.backend.serial.execute_reset_sequence(&port.port_name, bootloader) {
            Ok(()) => self.push_sys_log(if bootloader {
                "已执行 DAPLink ISP Bootloader 复位序列 (RTS=1 → 500ms → DTR 脉冲)"
            } else {
                "已执行 DAPLink 普通硬件复位序列 (RTS=0 → 50ms → DTR 脉冲)"
            }),
            Err(e) => self.push_sys_log(e),
        }
        cx.notify();
    }

    fn render_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;

        match self.drawer {
            RightDrawer::None => div().into_any_element(),
            RightDrawer::CommandGroup => {
                let presets = [
                    ("查询固件版本", "AT+VER", "ASCII"),
                    ("系统运行状态", "AT+STAT?", "ASCII"),
                    ("查看 CLI 帮助", "help", "ASCII"),
                    ("软复位重启", "reboot", "ASCII"),
                    ("IMU 二进制请求", "AA 55 01 00", "HEX"),
                ];
                v_flex()
                    .w(px(290.))
                    .h_full()
                    .border_l_1()
                    .border_color(border)
                    .bg(card_bg)
                    .p_3()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_xs().font_bold().text_color(theme.primary).child("命令组 (Command Groups)"))
                            .child(Tag::secondary().xsmall().child("5 条预设")),
                    )
                    .children(presets.into_iter().enumerate().map(|(i, (title, cmd, kind))| {
                        let cmd_owned = cmd.to_string();
                        h_flex()
                            .justify_between()
                            .items_center()
                            .p_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(border)
                            .bg(theme.background)
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().text_xs().font_semibold().child(title))
                                            .child(div().text_size(px(9.5)).text_color(muted_fg).child(kind)),
                                    )
                                    .child(div().text_xs().text_color(muted_fg).child(cmd)),
                            )
                            .child(
                                Button::new(("preset-send", i))
                                    .xsmall()
                                    .primary()
                                    .label(tr(self.locale, "send"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_payload(&cmd_owned, cx);
                                    })),
                            )
                    }))
                    .into_any_element()
            }
            RightDrawer::Triggers => v_flex()
                .w(px(290.))
                .h_full()
                .border_l_1()
                .border_color(border)
                .bg(card_bg)
                .p_3()
                .gap_2p5()
                .child(div().text_xs().font_bold().text_color(rgb(0xf59e0b)).child("智能触发器 (Smart RX Triggers)"))
                .child(
                    v_flex()
                        .p_2p5()
                        .gap_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .child(h_flex().justify_between().child(div().text_xs().font_semibold().child("规则 #1 · 启动握手")).child(Tag::success().xsmall().child("ACTIVE")))
                        .child(div().text_xs().text_color(muted_fg).child("Contains(\"READY\") → 自动回复 \"AT+START\" (延时 50ms)")),
                )
                .child(
                    v_flex()
                        .p_2p5()
                        .gap_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .child(h_flex().justify_between().child(div().text_xs().font_semibold().child("规则 #2 · 异常捕获")).child(Tag::warning().xsmall().child("REGEX")))
                        .child(div().text_xs().text_color(muted_fg).child("Regex(\"ERR:0x[0-9A-F]+\") → 标记告警并记录时间戳")),
                )
                .into_any_element(),
            RightDrawer::Modbus => v_flex()
                .w(px(290.))
                .h_full()
                .border_l_1()
                .border_color(border)
                .bg(card_bg)
                .p_3()
                .gap_2p5()
                .child(div().text_xs().font_bold().text_color(rgb(0x38bdf8)).child("Modbus RTU / ASCII 构造器"))
                .child(
                    v_flex()
                        .p_2p5()
                        .gap_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .child(div().text_xs().text_color(muted_fg).child(format!("Slave ID: 0x{:02X} | Addr: 0x{:04X} | Qty: {}", self.modbus_slave, self.modbus_addr, self.modbus_qty)))
                        .child(div().text_xs().font_semibold().child(self.modbus_func.label())),
                )
                .child(
                    div()
                        .p_2p5()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .text_xs()
                        .text_color(rgb(0x10b981))
                        .child(self.modbus_preview.clone()),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("modbus-rtu")
                                .xsmall()
                                .primary()
                                .label("发送 RTU 帧")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let frame = build_rtu_request(
                                        this.modbus_slave,
                                        this.modbus_func,
                                        this.modbus_addr,
                                        this.modbus_qty,
                                    );
                                    let hex = format_hex_bytes(&frame);
                                    this.modbus_preview = format!("RTU: {}", hex);
                                    this.line_ending = LineEnding::Hex;
                                    this.send_payload(&hex, cx);
                                })),
                        )
                        .child(
                            Button::new("modbus-ascii")
                                .xsmall()
                                .label("发送 ASCII 帧")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let ascii = build_ascii_request(
                                        this.modbus_slave,
                                        this.modbus_func,
                                        this.modbus_addr,
                                        this.modbus_qty,
                                    );
                                    this.modbus_preview = format!("ASCII: {}", ascii.trim());
                                    this.line_ending = LineEnding::Raw;
                                    this.send_payload(&ascii, cx);
                                })),
                        ),
                )
                .into_any_element(),
            RightDrawer::IngFlash => v_flex()
                .w(px(290.))
                .h_full()
                .border_l_1()
                .border_color(border)
                .bg(card_bg)
                .p_3()
                .gap_2p5()
                .child(div().text_xs().font_bold().text_color(rgb(0x10b981)).child("INGChips 串口烧录器 (ING918/916)"))
                .child(
                    div()
                        .p_2p5()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .text_xs()
                        .text_color(muted_fg)
                        .child("自动解析 flash_download.ini，烧录期间安全暂停串口终端并在完成后自动恢复监听。"),
                )
                .child(
                    Button::new("ing-pick-ini")
                        .small()
                        .primary()
                        .label("导入 INI 烧录配置")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.push_sys_log("ING 原生烧录引擎已就绪 (hil-runtime::ing)");
                            cx.notify();
                        })),
                )
                .into_any_element(),
        }
    }
}

impl Render for SerialTerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let emerald: Hsla = rgb(0x10b981).into();

        let current_port_label: SharedString = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.display_label().into())
            .unwrap_or_else(|| "无物理串口 (可点击仿真日志)".into());
        let current_is_dap = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.is_daplink)
            .unwrap_or(false);
        let current_baud = BAUD_RATES[self.baud_idx];

        let filter_q = self.filter_input.read(cx).value().to_lowercase();
        let logs_snapshot: Vec<LogEntry> = self
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|e| filter_q.is_empty() || e.text.to_lowercase().contains(&filter_q))
            .cloned()
            .collect();

        let quick_capsules = ["AT", "AT+VER", "AT+STAT?", "help", "reboot", "AA 55 01"];

        v_flex()
            .size_full()
            .bg(bg)
            // Row 1: Primary Connection & Hardware Control Bar
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(card_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("port-cycle")
                                    .small()
                                    .label(current_port_label)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !this.ports.is_empty() {
                                            this.selected_port_idx = (this.selected_port_idx + 1) % this.ports.len();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("port-refresh")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Redo2)
                                    .label(tr(self.locale, "refresh"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_ports(cx))),
                            )
                            .child(
                                Button::new("baud-cycle")
                                    .small()
                                    .label(format!("{} bps", current_baud))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.baud_idx = (this.baud_idx + 1) % BAUD_RATES.len();
                                        cx.notify();
                                    })),
                            )
                            .child(if self.is_connected {
                                Button::new("serial-toggle")
                                    .small()
                                    .danger()
                                    .label(tr(self.locale, "disconnect"))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                            } else {
                                Button::new("serial-toggle")
                                    .small()
                                    .primary()
                                    .label(tr(self.locale, "connect"))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                            })
                            .child(div().w(px(1.)).h(px(18.)).bg(border))
                            .child(
                                Button::new("btn-dtr")
                                    .xsmall()
                                    .label(if self.dtr { "DTR:1" } else { "DTR:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dtr = !this.dtr;
                                        if let Some(p) = this.ports.get(this.selected_port_idx) {
                                            let _ = this.backend.serial.set_dtr(&p.port_name, this.dtr);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("btn-rts")
                                    .xsmall()
                                    .label(if self.rts { "RTS:1" } else { "RTS:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rts = !this.rts;
                                        if let Some(p) = this.ports.get(this.selected_port_idx) {
                                            let _ = this.backend.serial.set_rts(&p.port_name, this.rts);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("btn-reset")
                                    .xsmall()
                                    .disabled(!current_is_dap)
                                    .label("硬件复位")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_reset(false, cx))),
                            )
                            .child(
                                Button::new("btn-boot")
                                    .xsmall()
                                    .disabled(!current_is_dap)
                                    .label("进入 BOOT")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_reset(true, cx))),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("drawer-cmd")
                                    .xsmall()
                                    .label("命令组")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.drawer = if this.drawer == RightDrawer::CommandGroup { RightDrawer::None } else { RightDrawer::CommandGroup };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("drawer-trig")
                                    .xsmall()
                                    .label("触发器")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.drawer = if this.drawer == RightDrawer::Triggers { RightDrawer::None } else { RightDrawer::Triggers };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("drawer-modbus")
                                    .xsmall()
                                    .label("Modbus")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.drawer = if this.drawer == RightDrawer::Modbus { RightDrawer::None } else { RightDrawer::Modbus };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("drawer-ing")
                                    .xsmall()
                                    .label("ING 烧录")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.drawer = if this.drawer == RightDrawer::IngFlash { RightDrawer::None } else { RightDrawer::IngFlash };
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Row 2: Search Filter & Display Controls
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(220.)).child(Input::new(&self.filter_input).xsmall()))
                            .child(
                                Button::new("toggle-hex")
                                    .xsmall()
                                    .label(if self.hex_mode { "HEX:开" } else { "HEX:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.hex_mode = !this.hex_mode;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("toggle-ts")
                                    .xsmall()
                                    .label(if self.show_timestamp { "时间戳:开" } else { "时间戳:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_timestamp = !this.show_timestamp;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("toggle-scroll")
                                    .xsmall()
                                    .label(if self.auto_scroll { "自动滚动:开" } else { "自动滚动:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.auto_scroll = !this.auto_scroll;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("inject-demo")
                                    .xsmall()
                                    .label("注入仿真日志")
                                    .on_click(cx.listener(|this, _, _, cx| this.inject_demo_rx(cx))),
                            )
                            .child(
                                Button::new("clear-logs")
                                    .xsmall()
                                    .ghost()
                                    .label(tr(self.locale, "clear"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.lock().unwrap().clear();
                                        this.rx_bytes = 0;
                                        this.tx_bytes = 0;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Main body: Terminal Viewport + Right Drawer
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("serial-log-scroll")
                                    .flex_1()
                                    .w_full()
                                    .p_3()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .children(logs_snapshot.into_iter().enumerate().map(|(line_no, entry)| {
                                                let badge_color: Hsla = match entry.direction {
                                                    "RX" => emerald,
                                                    "TX" => rgb(0x38bdf8).into(),
                                                    "ERR" => rgb(0xf43f5e).into(),
                                                    _ => rgb(0xa1a1aa).into(),
                                                };
                                                let body = if self.hex_mode && !entry.raw.is_empty() {
                                                    format_hex_bytes(&entry.raw)
                                                } else {
                                                    entry.text
                                                };
                                                h_flex()
                                                    .gap_2()
                                                    .items_start()
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .w(px(30.))
                                                            .text_size(px(10.5))
                                                            .text_color(muted_fg)
                                                            .child(format!("{:03}", line_no + 1)),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .rounded_sm()
                                                            .bg(badge_color.opacity(0.18))
                                                            .text_color(badge_color)
                                                            .font_semibold()
                                                            .child(entry.direction),
                                                    )
                                                    .when(self.show_timestamp && entry.timestamp_ms > 0, |this| {
                                                        this.child(
                                                            div()
                                                                .text_color(muted_fg)
                                                                .child(format!("[{}ms]", entry.timestamp_ms % 100_000)),
                                                        )
                                                    })
                                                    .child(div().flex_1().child(body))
                                            })),
                                    ),
                            )
                            // Bottom Quick Command Capsules + Command Input
                            .child(
                                v_flex()
                                    .w_full()
                                    .border_t_1()
                                    .border_color(border)
                                    .bg(card_bg)
                                    .p_2p5()
                                    .gap_2()
                                    // Quick Command Capsule Bar
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().text_size(px(10.5)).text_color(muted_fg).child("快捷胶囊:"))
                                            .children(quick_capsules.into_iter().enumerate().map(|(i, cap)| {
                                                let cap_s = cap.to_string();
                                                div()
                                                    .id(("quick-cap", i))
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(bg)
                                                    .border_1()
                                                    .border_color(border)
                                                    .text_size(px(10.5))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.send_payload(&cap_s, cx);
                                                    }))
                                                    .child(cap)
                                            })),
                                    )
                                    // Command Input Row
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(div().flex_1().child(Input::new(&self.cmd_input).small()))
                                            .child(
                                                Button::new("mode-cycle")
                                                    .small()
                                                    .label(self.line_ending.label())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.line_ending = match this.line_ending {
                                                            LineEnding::Crlf => LineEnding::Lf,
                                                            LineEnding::Lf => LineEnding::Cr,
                                                            LineEnding::Cr => LineEnding::Raw,
                                                            LineEnding::Raw => LineEnding::Hex,
                                                            LineEnding::Hex => LineEnding::Crlf,
                                                        };
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("crc-cycle")
                                                    .small()
                                                    .label(self.checksum_algo.label())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.checksum_algo = match this.checksum_algo {
                                                            ChecksumAlgo::None => ChecksumAlgo::Sum8,
                                                            ChecksumAlgo::Sum8 => ChecksumAlgo::Xor8,
                                                            ChecksumAlgo::Xor8 => ChecksumAlgo::Crc16Modbus,
                                                            ChecksumAlgo::Crc16Modbus => ChecksumAlgo::Crc16Ccitt,
                                                            ChecksumAlgo::Crc16Ccitt => ChecksumAlgo::Crc32,
                                                            ChecksumAlgo::Crc32 => ChecksumAlgo::None,
                                                        };
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("send-cmd")
                                                    .small()
                                                    .primary()
                                                    .label(tr(self.locale, "send"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        let val = this.cmd_input.read(cx).value().to_string();
                                                        if !val.trim().is_empty() {
                                                            this.send_payload(&val, cx);
                                                        }
                                                    })),
                                            ),
                                    )
                                    // Status Counters Row
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(Tag::secondary().xsmall().child(format!("RX: {} B", self.rx_bytes)))
                                                    .child(Tag::secondary().xsmall().child(format!("TX: {} B", self.tx_bytes)))
                                                    .when_some(self.ports.get(self.selected_port_idx), |this, p| {
                                                        let kind_str = match p.device_kind {
                                                            DeviceKind::Daplink => "DAPLink",
                                                            DeviceKind::JLink => "J-Link",
                                                            DeviceKind::Generic => "UART",
                                                        };
                                                        this.child(Tag::info().xsmall().child(kind_str))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(muted_fg)
                                                    .child(format!("{} 条日志", self.log_count())),
                                            ),
                                    ),
                            ),
                    )
                    .child(self.render_drawer(cx)),
            )
    }
}
