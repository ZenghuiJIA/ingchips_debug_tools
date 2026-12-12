use crate::i18n::{tr, Locale};
use gpui::{
    div, prelude::*, px, relative, rgb, uniform_list, ClipboardItem, Context, Entity, Hsla,
    MouseButton, MouseMoveEvent, MouseUpEvent, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_LOG_LINES: usize = 2000;
const BAUD_RATES: [u32; 6] = [9600, 38400, 115200, 230400, 460800, 921600];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    Single,
    Horizontal, // Left / Right side-by-side
    Vertical,   // Top / Bottom stacked
}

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
    pub text: SharedString,
    pub raw: Arc<[u8]>,
    pub timestamp_ms: u64,
}

// ============================================================================
// Independent Serial Session Pane (one per Tab)
// ============================================================================
pub struct SerialSessionPane {
    tab_id: usize,
    backend: DesktopBackend,
    pub locale: Locale,
    ports: Vec<PortInfo>,
    selected_port_idx: usize,
    active_port_filter: Arc<Mutex<Option<String>>>,
    baud_idx: usize,
    is_connected: Arc<AtomicBool>,
    dtr: bool,
    rts: bool,
    hex_mode: bool,
    show_timestamp: bool,
    auto_scroll: bool,
    keep_input: bool,
    line_ending: LineEnding,
    checksum_algo: ChecksumAlgo,
    drawer: RightDrawer,
    rx_bytes: Arc<AtomicUsize>,
    rx_dirty: Arc<AtomicBool>,
    tx_bytes: usize,
    logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
    log_scroll_handle: UniformListScrollHandle,
    cmd_input: Entity<InputState>,
    filter_input: Entity<InputState>,
    cmd_history: Vec<String>,
    custom_presets: Vec<(String, String, &'static str)>,
    trigger_1_enabled: Arc<AtomicBool>,
    trigger_2_enabled: Arc<AtomicBool>,
    modbus_slave: u8,
    modbus_func: ModbusFunction,
    modbus_addr: u16,
    modbus_qty: u16,
    modbus_preview: String,
    status_msg: Option<String>,
    sub_id: u64,
    _subscriptions: Vec<Subscription>,
}

impl Drop for SerialSessionPane {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self.sub_id);
    }
}

impl SerialSessionPane {
    pub fn new(
        tab_id: usize,
        backend: DesktopBackend,
        locale: Locale,
        preferred_port_idx: usize,
        default_drawer: RightDrawer,
        is_connected: Arc<AtomicBool>,
        logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ports = backend.serial.list_ports();
        let selected_port_idx = if ports.is_empty() {
            0
        } else {
            preferred_port_idx % ports.len()
        };
        let initial_port_name = ports.get(selected_port_idx).map(|p| p.port_name.clone());
        let active_port_filter = Arc::new(Mutex::new(initial_port_name));

        logs.lock().unwrap().push_back(Arc::new(LogEntry {
            direction: "SYS",
            text: format!(
                "会话 #{} 就绪 — GPUI 虚拟滚动终端，支持多标签并发与分屏监控",
                tab_id
            )
            .into(),
            raw: Arc::from(&[][..]),
            timestamp_ms: 0,
        }));

        let rx_bytes = Arc::new(AtomicUsize::new(0));
        let rx_dirty = Arc::new(AtomicBool::new(false));
        let trigger_1_enabled = Arc::new(AtomicBool::new(true));
        let trigger_2_enabled = Arc::new(AtomicBool::new(true));

        let logs_ref = Arc::clone(&logs);
        let rx_bytes_ref = Arc::clone(&rx_bytes);
        let rx_dirty_ref = Arc::clone(&rx_dirty);
        let port_filter_ref = Arc::clone(&active_port_filter);
        let trig1_ref = Arc::clone(&trigger_1_enabled);
        let trig2_ref = Arc::clone(&trigger_2_enabled);
        let sim_port_tag = format!("SIM{}", tab_id);

        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::SerialRx(rx) = ev {
                let target_port = port_filter_ref.lock().unwrap().clone();
                let matches_port = rx.port.as_ref() == sim_port_tag
                    || target_port.as_deref() == Some(rx.port.as_ref());
                if !matches_port {
                    return;
                }
                rx_bytes_ref.fetch_add(rx.data.len(), Ordering::Relaxed);
                let text_owned = String::from_utf8_lossy(&rx.data).into_owned();
                let mut q = logs_ref.lock().unwrap();
                if q.len() >= MAX_LOG_LINES {
                    q.pop_front();
                }
                q.push_back(Arc::new(LogEntry {
                    direction: "RX",
                    text: text_owned.clone().into(),
                    raw: Arc::clone(&rx.data),
                    timestamp_ms: rx.timestamp_ms,
                }));
                if trig1_ref.load(Ordering::Relaxed) && text_owned.contains("READY") {
                    q.push_back(Arc::new(LogEntry {
                        direction: "SYS",
                        text: "[Trigger #1] 命中 READY → 建议回复 AT+START".into(),
                        raw: Arc::from(&[][..]),
                        timestamp_ms: rx.timestamp_ms,
                    }));
                }
                if trig2_ref.load(Ordering::Relaxed) && text_owned.contains("ERR:") {
                    q.push_back(Arc::new(LogEntry {
                        direction: "ERR",
                        text: format!("[Trigger #2] 捕获异常帧: {}", text_owned.trim()).into(),
                        raw: Arc::from(&[][..]),
                        timestamp_ms: rx.timestamp_ms,
                    }));
                }
                rx_dirty_ref.store(true, Ordering::Release);
            }
        });

        let cmd_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入发送指令后按 Enter 发送 (支持文本或 HEX 如 AA 55 01)...")
        });
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("过滤当前会话日志..."));

        let cmd_sub = cx.subscribe_in(&cmd_input, window, |this, input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let val = input.read(cx).value().to_string();
                if !val.trim().is_empty() {
                    this.send_payload(&val, cx);
                    if !this.keep_input {
                        input.update(cx, |st, cx| st.set_value("", window, cx));
                    }
                }
            }
        });

        // Lightweight RX UI wake-up loop (60ms)
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if view.rx_dirty.swap(false, Ordering::AcqRel) {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();

        let rtu = build_rtu_request(1, ModbusFunction::ReadHoldingRegisters, 0, 2);
        let modbus_preview = format!("RTU: {}", format_hex_bytes(&rtu));

        Self {
            tab_id,
            backend,
            locale,
            ports,
            selected_port_idx,
            active_port_filter,
            baud_idx: 2, // 115200
            is_connected,
            dtr: false,
            rts: false,
            hex_mode: false,
            show_timestamp: true,
            auto_scroll: true,
            keep_input: false,
            line_ending: LineEnding::Crlf,
            checksum_algo: ChecksumAlgo::None,
            drawer: default_drawer,
            rx_bytes,
            rx_dirty,
            tx_bytes: 0,
            logs,
            log_scroll_handle: UniformListScrollHandle::new(),
            cmd_input,
            filter_input,
            cmd_history: Vec::new(),
            custom_presets: vec![
                ("查询固件版本".into(), "AT+VER".into(), "ASCII"),
                ("系统运行状态".into(), "AT+STAT?".into(), "ASCII"),
                ("查看 CLI 帮助".into(), "help".into(), "ASCII"),
                ("软复位重启".into(), "reboot".into(), "ASCII"),
                ("IMU 二进制请求".into(), "AA 55 01 00".into(), "HEX"),
            ],
            trigger_1_enabled,
            trigger_2_enabled,
            modbus_slave: 1,
            modbus_func: ModbusFunction::ReadHoldingRegisters,
            modbus_addr: 0,
            modbus_qty: 2,
            modbus_preview,
            status_msg: None,
            sub_id,
            _subscriptions: vec![cmd_sub],
        }
    }

    pub fn tab_label(&self) -> String {
        if let Some(p) = self.ports.get(self.selected_port_idx) {
            format!("{} @ {}", p.port_name, BAUD_RATES[self.baud_idx])
        } else {
            format!("会话 #{} (未选串口)", self.tab_id)
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn disconnect_if_open(&mut self) {
        if self.is_connected.load(Ordering::Relaxed) {
            if let Some(p) = self.ports.get(self.selected_port_idx) {
                self.backend.serial.close(&p.port_name);
            }
            self.is_connected.store(false, Ordering::Relaxed);
        }
    }

    pub fn refresh_ports(&mut self, cx: &mut Context<Self>) {
        self.ports = self.backend.serial.list_ports();
        if self.selected_port_idx >= self.ports.len() {
            self.selected_port_idx = 0;
        }
        *self.active_port_filter.lock().unwrap() =
            self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone());
        self.push_sys_log(format!("串口扫描完成：发现 {} 个可用设备", self.ports.len()));
        cx.notify();
    }

    pub fn push_sys_log(&mut self, msg: impl Into<String>) {
        let mut q = self.logs.lock().unwrap();
        if q.len() >= MAX_LOG_LINES {
            q.pop_front();
        }
        q.push_back(Arc::new(LogEntry {
            direction: "SYS",
            text: msg.into().into(),
            raw: Arc::from(&[][..]),
            timestamp_ms: 0,
        }));
    }

    pub fn send_payload(&mut self, text: &str, cx: &mut Context<Self>) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && self.cmd_history.last().map(|s| s.as_str()) != Some(trimmed) {
            self.cmd_history.push(trimmed.to_string());
            if self.cmd_history.len() > 16 {
                self.cmd_history.remove(0);
            }
        }
        match encode_command(text, self.line_ending, self.checksum_algo) {
            Ok(bytes) => {
                self.tx_bytes += bytes.len();
                let port = self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone());
                if self.is_connected.load(Ordering::Relaxed) {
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
                q.push_back(Arc::new(LogEntry {
                    direction: "TX",
                    text: format!(
                        "{}  [{} · {}]",
                        text,
                        self.line_ending.label(),
                        self.checksum_algo.label()
                    )
                    .into(),
                    raw: Arc::from(bytes.into_boxed_slice()),
                    timestamp_ms: 0,
                }));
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
        let demo_bytes: Arc<[u8]> = Arc::from(
            format!(
                "[INFO] [Tab#{}] ING9188xx Boot OK | Vbat=3.31V | roll:12.4, pitch:-3.2, yaw:0.8\r\n",
                self.tab_id
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        self.backend
            .events
            .emit(BackendEvent::SerialRx(hil_desktop_core::event_bus::SerialRxEvent {
                port: Arc::from(format!("SIM{}", self.tab_id)),
                data: demo_bytes,
                timestamp_ms: 1024,
            }));
        cx.notify();
    }

    fn refresh_modbus_preview(&mut self) {
        let frame = build_rtu_request(
            self.modbus_slave,
            self.modbus_func,
            self.modbus_addr,
            self.modbus_qty,
        );
        self.modbus_preview = format!("RTU: {}", format_hex_bytes(&frame));
    }

    fn toggle_connection(&mut self, cx: &mut Context<Self>) {
        if self.is_connected.load(Ordering::Relaxed) {
            if let Some(p) = self.ports.get(self.selected_port_idx) {
                self.backend.serial.close(&p.port_name);
            }
            self.is_connected.store(false, Ordering::Relaxed);
            self.push_sys_log("串口会话已断开");
            cx.notify();
            return;
        }
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("当前未检测到物理串口，可点击「仿真日志」体验实时多标签分屏与遥测波形");
            cx.notify();
            return;
        };
        let baud = BAUD_RATES[self.baud_idx];
        match self.backend.serial.open(&port.port_name, baud, port.is_daplink) {
            Ok(()) => {
                *self.active_port_filter.lock().unwrap() = Some(port.port_name.clone());
                self.is_connected.store(true, Ordering::Relaxed);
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
        let id_base = self.tab_id * 100;

        match self.drawer {
            RightDrawer::None => div().into_any_element(),
            RightDrawer::CommandGroup => {
                let preset_count = self.custom_presets.len();
                v_flex()
                    .w(px(270.))
                    .h_full()
                    .border_l_1()
                    .border_color(border)
                    .bg(card_bg)
                    .p_2p5()
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_xs().font_bold().text_color(theme.primary).child("命令组 (Command Groups)"))
                            .child(Tag::secondary().xsmall().child(format!("{} 条预设", preset_count))),
                    )
                    .child(
                        Button::new(("preset-add-cur", id_base))
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("保存当前输入到命令组")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let val = this.cmd_input.read(cx).value().trim().to_string();
                                if val.is_empty() {
                                    this.backend.notify_warn("请先在底部输入框输入指令内容");
                                } else {
                                    let kind = if this.line_ending == LineEnding::Hex { "HEX" } else { "ASCII" };
                                    let idx = this.custom_presets.len() + 1;
                                    this.custom_presets.push((format!("自定义 #{}", idx), val.clone(), kind));
                                    this.backend.notify_success(format!("已添加到命令组: {}", val));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .id(("preset-scroll", id_base))
                            .flex_1()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .children(self.custom_presets.iter().enumerate().map(|(i, (title, cmd, kind))| {
                                        let cmd_owned = cmd.clone();
                                        let cmd_fill = cmd.clone();
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .p_2()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(border)
                                            .bg(theme.background)
                                            .hover(|s| s.border_color(theme.primary.opacity(0.6)))
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(div().text_xs().font_semibold().child(title.clone()))
                                                            .child(div().text_size(px(9.5)).text_color(muted_fg).child(*kind)),
                                                    )
                                                    .child(div().text_xs().font_family(theme.mono_font_family.clone()).text_color(muted_fg).child(cmd.clone())),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new(("preset-fill", id_base + i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("填入")
                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                let s = cmd_fill.clone();
                                                                this.cmd_input.update(cx, |st, cx| {
                                                                    st.set_value(s, window, cx);
                                                                    st.focus(window, cx);
                                                                });
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new(("preset-send", id_base + i))
                                                            .xsmall()
                                                            .primary()
                                                            .label(tr(self.locale, "send"))
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.send_payload(&cmd_owned, cx);
                                                            })),
                                                    ),
                                            )
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            RightDrawer::Triggers => {
                let t1 = self.trigger_1_enabled.load(Ordering::Relaxed);
                let t2 = self.trigger_2_enabled.load(Ordering::Relaxed);
                v_flex()
                    .w(px(270.))
                    .h_full()
                    .border_l_1()
                    .border_color(border)
                    .bg(card_bg)
                    .p_2p5()
                    .gap_2()
                    .child(div().text_xs().font_bold().text_color(rgb(0xf59e0b)).child("智能触发器 (点击启停)"))
                    .child(
                        v_flex()
                            .id(("trig-1", id_base))
                            .p_2p5()
                            .gap_1()
                            .rounded_lg()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if t1 { Hsla::from(rgb(0x10b981)).opacity(0.6) } else { border })
                            .bg(theme.background)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let prev = this.trigger_1_enabled.load(Ordering::Relaxed);
                                this.trigger_1_enabled.store(!prev, Ordering::Relaxed);
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().text_xs().font_semibold().child("规则 #1 · 启动握手"))
                                    .child(if t1 { Tag::success().xsmall().child("ACTIVE") } else { Tag::secondary().xsmall().child("PAUSED") }),
                            )
                            .child(div().text_xs().text_color(muted_fg).child("Contains(\"READY\") → 自动提示/回复 AT+START")),
                    )
                    .child(
                        v_flex()
                            .id(("trig-2", id_base))
                            .p_2p5()
                            .gap_1()
                            .rounded_lg()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if t2 { Hsla::from(rgb(0xf59e0b)).opacity(0.6) } else { border })
                            .bg(theme.background)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let prev = this.trigger_2_enabled.load(Ordering::Relaxed);
                                this.trigger_2_enabled.store(!prev, Ordering::Relaxed);
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().text_xs().font_semibold().child("规则 #2 · 异常捕获"))
                                    .child(if t2 { Tag::warning().xsmall().child("ERR") } else { Tag::secondary().xsmall().child("PAUSED") }),
                            )
                            .child(div().text_xs().text_color(muted_fg).child("Contains(\"ERR:\") → 高亮告警并标记时间戳")),
                    )
                    .child(
                        Button::new(("trig-test", id_base))
                            .xsmall()
                            .label("模拟触发握手")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.push_sys_log("触发器模拟命中: Contains(\"READY\") → 发送 AT+START");
                                this.send_payload("AT+START", cx);
                            })),
                    )
                    .into_any_element()
            }
            RightDrawer::Modbus => v_flex()
                .w(px(270.))
                .h_full()
                .border_l_1()
                .border_color(border)
                .bg(card_bg)
                .p_2p5()
                .gap_2()
                .child(div().text_xs().font_bold().text_color(rgb(0x38bdf8)).child("Modbus RTU / ASCII 构造器"))
                .child(
                    v_flex()
                        .p_2p5()
                        .gap_1p5()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(muted_fg).child(format!("Slave: 0x{:02X}", self.modbus_slave)))
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(Button::new(("mb-s-", id_base)).xsmall().label("-").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_slave = this.modbus_slave.saturating_sub(1).max(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-s+", id_base)).xsmall().label("+").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_slave = this.modbus_slave.saturating_add(1).min(247);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(muted_fg).child(format!("Addr: 0x{:04X}", self.modbus_addr)))
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(Button::new(("mb-a-", id_base)).xsmall().label("-").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_sub(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-a+", id_base)).xsmall().label("+").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_add(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(muted_fg).child(format!("Qty: {}", self.modbus_qty)))
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(Button::new(("mb-q-", id_base)).xsmall().label("-").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_sub(1).max(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-q+", id_base)).xsmall().label("+").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_add(1).min(64);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                ),
                        )
                        .child(
                            Button::new(("mb-fn", id_base))
                                .xsmall()
                                .label(format!("功能码: {}", self.modbus_func.label()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.modbus_func = match this.modbus_func {
                                        ModbusFunction::ReadCoils => ModbusFunction::ReadDiscreteInputs,
                                        ModbusFunction::ReadDiscreteInputs => ModbusFunction::ReadHoldingRegisters,
                                        ModbusFunction::ReadHoldingRegisters => ModbusFunction::ReadInputRegisters,
                                        ModbusFunction::ReadInputRegisters => ModbusFunction::WriteSingleCoil,
                                        ModbusFunction::WriteSingleCoil => ModbusFunction::WriteSingleRegister,
                                        ModbusFunction::WriteSingleRegister => ModbusFunction::ReadCoils,
                                    };
                                    this.refresh_modbus_preview();
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(theme.background)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(rgb(0x10b981))
                        .child(self.modbus_preview.clone()),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new(("mb-rtu", id_base))
                                .xsmall()
                                .primary()
                                .label("发 RTU")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let frame = build_rtu_request(this.modbus_slave, this.modbus_func, this.modbus_addr, this.modbus_qty);
                                    let hex = format_hex_bytes(&frame);
                                    this.modbus_preview = format!("RTU: {}", hex);
                                    this.line_ending = LineEnding::Hex;
                                    this.send_payload(&hex, cx);
                                })),
                        )
                        .child(
                            Button::new(("mb-asc", id_base))
                                .xsmall()
                                .label("发 ASCII")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let ascii = build_ascii_request(this.modbus_slave, this.modbus_func, this.modbus_addr, this.modbus_qty);
                                    this.modbus_preview = format!("ASCII: {}", ascii.trim());
                                    this.line_ending = LineEnding::Raw;
                                    this.send_payload(&ascii, cx);
                                })),
                        ),
                )
                .into_any_element(),
            RightDrawer::IngFlash => v_flex()
                .w(px(270.))
                .h_full()
                .border_l_1()
                .border_color(border)
                .bg(card_bg)
                .p_2p5()
                .gap_2()
                .child(div().text_xs().font_bold().text_color(rgb(0x10b981)).child("INGChips 串口烧录 (ING918/916)"))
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
                    Button::new(("ing-ini", id_base))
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

impl Render for SerialSessionPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let emerald: Hsla = rgb(0x10b981).into();
        let id_base = self.tab_id * 100;
        let connected = self.is_connected.load(Ordering::Relaxed);

        let current_port_label: SharedString = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.display_label().into())
            .unwrap_or_else(|| "无物理串口".into());
        let current_is_dap = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.is_daplink)
            .unwrap_or(false);
        let current_baud = BAUD_RATES[self.baud_idx];

        let filter_q = self.filter_input.read(cx).value().to_lowercase();
        let logs_snapshot: Vec<Arc<LogEntry>> = self
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter(|e| filter_q.is_empty() || e.text.to_lowercase().contains(&filter_q))
            .cloned()
            .collect();
        let visible_count = logs_snapshot.len();
        if self.auto_scroll && visible_count > 0 {
            self.log_scroll_handle
                .scroll_to_item(visible_count - 1, ScrollStrategy::Bottom);
        }
        let hex_mode = self.hex_mode;
        let show_timestamp = self.show_timestamp;
        let mono_font = theme.mono_font_family.clone();
        let quick_capsules = ["AT", "AT+VER", "AT+STAT?", "help", "reboot", "AA 55 01"];

        v_flex()
            .size_full()
            .bg(bg)
            // Row 1: Connection, Pins & Drawers Toolbar
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .bg(card_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Button::new(("port-cyc", id_base))
                                    .xsmall()
                                    .label(current_port_label)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !this.ports.is_empty() {
                                            this.disconnect_if_open();
                                            this.selected_port_idx = (this.selected_port_idx + 1) % this.ports.len();
                                            *this.active_port_filter.lock().unwrap() = this
                                                .ports
                                                .get(this.selected_port_idx)
                                                .map(|p| p.port_name.clone());
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(("port-ref", id_base))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Redo2)
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_ports(cx))),
                            )
                            .child(
                                Button::new(("baud-cyc", id_base))
                                    .xsmall()
                                    .label(format!("{} bps", current_baud))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.baud_idx = (this.baud_idx + 1) % BAUD_RATES.len();
                                        cx.notify();
                                    })),
                            )
                            .child(if connected {
                                Button::new(("ser-tog", id_base))
                                    .xsmall()
                                    .danger()
                                    .label(tr(self.locale, "disconnect"))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                            } else {
                                Button::new(("ser-tog", id_base))
                                    .xsmall()
                                    .primary()
                                    .label(tr(self.locale, "connect"))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                            })
                            .child(div().w(px(1.)).h(px(16.)).bg(border))
                            .child({
                                let b = Button::new(("dtr", id_base))
                                    .xsmall()
                                    .label(if self.dtr { "DTR:1" } else { "DTR:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dtr = !this.dtr;
                                        if let Some(p) = this.ports.get(this.selected_port_idx) {
                                            let _ = this.backend.serial.set_dtr(&p.port_name, this.dtr);
                                        }
                                        cx.notify();
                                    }));
                                if self.dtr { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new(("rts", id_base))
                                    .xsmall()
                                    .label(if self.rts { "RTS:1" } else { "RTS:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rts = !this.rts;
                                        if let Some(p) = this.ports.get(this.selected_port_idx) {
                                            let _ = this.backend.serial.set_rts(&p.port_name, this.rts);
                                        }
                                        cx.notify();
                                    }));
                                if self.rts { b.primary() } else { b }
                            })
                            .child(
                                Button::new(("rst", id_base))
                                    .xsmall()
                                    .disabled(!current_is_dap)
                                    .label("复位")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_reset(false, cx))),
                            )
                            .child(
                                Button::new(("boot", id_base))
                                    .xsmall()
                                    .disabled(!current_is_dap)
                                    .label("BOOT")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_reset(true, cx))),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child({
                                let b = Button::new(("drw-cmd", id_base)).xsmall().label("命令组").on_click(cx.listener(|this, _, _, cx| {
                                    this.drawer = if this.drawer == RightDrawer::CommandGroup { RightDrawer::None } else { RightDrawer::CommandGroup };
                                    cx.notify();
                                }));
                                if self.drawer == RightDrawer::CommandGroup { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("drw-trg", id_base)).xsmall().label("触发器").on_click(cx.listener(|this, _, _, cx| {
                                    this.drawer = if this.drawer == RightDrawer::Triggers { RightDrawer::None } else { RightDrawer::Triggers };
                                    cx.notify();
                                }));
                                if self.drawer == RightDrawer::Triggers { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("drw-mb", id_base)).xsmall().label("Modbus").on_click(cx.listener(|this, _, _, cx| {
                                    this.drawer = if this.drawer == RightDrawer::Modbus { RightDrawer::None } else { RightDrawer::Modbus };
                                    cx.notify();
                                }));
                                if self.drawer == RightDrawer::Modbus { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("drw-ing", id_base)).xsmall().label("ING烧录").on_click(cx.listener(|this, _, _, cx| {
                                    this.drawer = if this.drawer == RightDrawer::IngFlash { RightDrawer::None } else { RightDrawer::IngFlash };
                                    cx.notify();
                                }));
                                if self.drawer == RightDrawer::IngFlash { b.primary() } else { b.ghost() }
                            }),
                    ),
            )
            // Row 2: Search Filter & Display Controls
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().w(px(175.)).child(Input::new(&self.filter_input).xsmall()))
                            .child({
                                let b = Button::new(("hex", id_base)).xsmall().label(if self.hex_mode { "HEX" } else { "TXT" }).on_click(cx.listener(|this, _, _, cx| {
                                    this.hex_mode = !this.hex_mode;
                                    cx.notify();
                                }));
                                if self.hex_mode { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new(("ts", id_base)).xsmall().label("时间戳").on_click(cx.listener(|this, _, _, cx| {
                                    this.show_timestamp = !this.show_timestamp;
                                    cx.notify();
                                }));
                                if self.show_timestamp { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new(("scr", id_base)).xsmall().label("自动滚底").on_click(cx.listener(|this, _, _, cx| {
                                    this.auto_scroll = !this.auto_scroll;
                                    cx.notify();
                                }));
                                if self.auto_scroll { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new(("keep", id_base)).xsmall().label("保留输入").on_click(cx.listener(|this, _, _, cx| {
                                    this.keep_input = !this.keep_input;
                                    cx.notify();
                                }));
                                if self.keep_input { b.primary() } else { b.ghost() }
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("copy", id_base))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let joined: String = this
                                            .logs
                                            .lock()
                                            .unwrap()
                                            .iter()
                                            .map(|e| format!("[{}] {}", e.direction, e.text.trim_end()))
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        cx.write_to_clipboard(ClipboardItem::new_string(joined));
                                        this.backend.notify_success("已复制当前会话日志到剪贴板");
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("export-log", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label("导出 .txt")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let joined: String = this
                                            .logs
                                            .lock()
                                            .unwrap()
                                            .iter()
                                            .map(|e| format!("[{}][{}ms] {}", e.direction, e.timestamp_ms, e.text.trim_end()))
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        let backend = this.backend.clone();
                                        let default_name = format!("serial_session_{}.txt", this.tab_id);
                                        cx.spawn(async move |_this, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let path = rfd::FileDialog::new()
                                                        .add_filter("Log Text", &["txt", "log"])
                                                        .set_file_name(&default_name)
                                                        .save_file()?;
                                                    Some((path.clone(), std::fs::write(&path, joined)))
                                                })
                                                .await;
                                            if let Some((path, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("日志已导出至 {}", path.display())),
                                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new(("demo", id_base))
                                    .xsmall()
                                    .label("仿真日志")
                                    .on_click(cx.listener(|this, _, _, cx| this.inject_demo_rx(cx))),
                            )
                            .child(
                                Button::new(("clr", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(tr(self.locale, "clear"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.lock().unwrap().clear();
                                        this.rx_bytes.store(0, Ordering::Relaxed);
                                        this.tx_bytes = 0;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Main body: Virtual-Scrolled Terminal Viewport + Right Drawer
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
                            .when_some(self.status_msg.clone(), |this, msg| {
                                let amber: Hsla = rgb(0xf59e0b).into();
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .px_3()
                                        .py_1()
                                        .justify_between()
                                        .items_center()
                                        .bg(amber.opacity(0.12))
                                        .border_b_1()
                                        .border_color(amber.opacity(0.35))
                                        .child(div().text_xs().text_color(amber).child(msg))
                                        .child(
                                            Button::new(("dismiss", id_base))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.status_msg = None;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            })
                            .child(
                                uniform_list(
                                    ("ser-log-list", self.tab_id),
                                    visible_count,
                                    move |range, _window, _cx| {
                                        range
                                            .map(|line_no| {
                                                let entry = &logs_snapshot[line_no];
                                                let badge_color: Hsla = match entry.direction {
                                                    "RX" => emerald,
                                                    "TX" => rgb(0x38bdf8).into(),
                                                    "ERR" => rgb(0xf43f5e).into(),
                                                    _ => rgb(0xa1a1aa).into(),
                                                };
                                                let body: SharedString = if hex_mode && !entry.raw.is_empty() {
                                                    format_hex_bytes(&entry.raw).into()
                                                } else {
                                                    entry.text.clone()
                                                };
                                                h_flex()
                                                    .w_full()
                                                    .px_2p5()
                                                    .py_0p5()
                                                    .gap_2()
                                                    .items_center()
                                                    .font_family(mono_font.clone())
                                                    .hover(|s| s.bg(card_bg))
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .w(px(34.))
                                                            .text_size(px(10.5))
                                                            .text_color(muted_fg)
                                                            .child(format!("{:04}", line_no + 1)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_1p5()
                                                            .rounded_sm()
                                                            .bg(badge_color.opacity(0.18))
                                                            .text_color(badge_color)
                                                            .font_semibold()
                                                            .child(entry.direction),
                                                    )
                                                    .when(show_timestamp && entry.timestamp_ms > 0, |this| {
                                                        this.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_color(muted_fg)
                                                                .child(format!("[{}ms]", entry.timestamp_ms % 100_000)),
                                                        )
                                                    })
                                                    .child(div().flex_1().whitespace_nowrap().overflow_hidden().child(body))
                                            })
                                            .collect()
                                    },
                                )
                                .flex_1()
                                .size_full()
                                .track_scroll(self.log_scroll_handle.clone()),
                            )
                            // Bottom Quick Capsules + Command Input + Counters
                            .child(
                                v_flex()
                                    .w_full()
                                    .border_t_1()
                                    .border_color(border)
                                    .bg(card_bg)
                                    .p_2()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .flex_wrap()
                                            .child(div().text_size(px(10.)).text_color(muted_fg).child("快捷:"))
                                            .children(quick_capsules.into_iter().enumerate().map(|(i, cap)| {
                                                let cap_s = cap.to_string();
                                                div()
                                                    .id(("qcap", id_base + i))
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(bg)
                                                    .border_1()
                                                    .border_color(border)
                                                    .hover(|s| s.border_color(theme.primary).bg(theme.accent))
                                                    .text_size(px(10.))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.send_payload(&cap_s, cx);
                                                    }))
                                                    .child(cap)
                                            }))
                                            .when(!self.cmd_history.is_empty(), |this| {
                                                let last = self.cmd_history.last().cloned().unwrap_or_default();
                                                this.child(
                                                    div()
                                                        .id(("hist", id_base))
                                                        .px_2()
                                                        .py_0p5()
                                                        .rounded_full()
                                                        .bg(theme.accent)
                                                        .border_1()
                                                        .border_color(border)
                                                        .text_size(px(10.))
                                                        .text_color(theme.primary)
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            let s = last.clone();
                                                            this.cmd_input.update(cx, |st, cx| {
                                                                st.set_value(s, window, cx);
                                                                st.focus(window, cx);
                                                            });
                                                        }))
                                                        .child("↺ 最近"),
                                                )
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().flex_1().child(Input::new(&self.cmd_input).xsmall()))
                                            .child(
                                                Button::new(("eol", id_base))
                                                    .xsmall()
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
                                                Button::new(("crc", id_base))
                                                    .xsmall()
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
                                                Button::new(("send", id_base))
                                                    .xsmall()
                                                    .primary()
                                                    .label(tr(self.locale, "send"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        let val = this.cmd_input.read(cx).value().to_string();
                                                        if !val.trim().is_empty() {
                                                            this.send_payload(&val, cx);
                                                            if !this.keep_input {
                                                                this.cmd_input.update(cx, |st, cx| st.set_value("", window, cx));
                                                            }
                                                        }
                                                    })),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(Tag::secondary().xsmall().child(format!("RX: {} B", self.rx_bytes.load(Ordering::Relaxed))))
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
                                                    .text_size(px(10.))
                                                    .text_color(muted_fg)
                                                    .child(format!("{} 条日志", self.logs.lock().unwrap().len())),
                                            ),
                                    ),
                            ),
                    )
                    .child(self.render_drawer(cx)),
            )
    }
}

// ============================================================================
// Multi-Tab & Split-Screen Serial Terminal Workspace Container
// ============================================================================
struct SessionTabItem {
    id: usize,
    alias: Option<String>,
    pane: Entity<SerialSessionPane>,
    is_connected: Arc<AtomicBool>,
    logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
}

pub struct SerialTerminalView {
    backend: DesktopBackend,
    pub locale: Locale,
    tabs: Vec<SessionTabItem>,
    next_tab_id: usize,
    active_tab_id: usize,
    secondary_tab_id: Option<usize>,
    split_mode: SplitMode,
    split_ratio: f32,
    is_dragging_split: bool,
    mcp_shared: bool,
    editing_alias: bool,
    alias_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl SerialTerminalView {
    pub fn new(backend: DesktopBackend, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let alias_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入标签别名后按 Enter 确认 (留空恢复默认)..."));
        let alias_sub = cx.subscribe_in(&alias_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let val = input.read(cx).value().trim().to_string();
                this.apply_active_alias(val, cx);
            }
        });
        let mut this = Self {
            backend,
            locale,
            tabs: Vec::new(),
            next_tab_id: 1,
            active_tab_id: 1,
            secondary_tab_id: None,
            split_mode: SplitMode::Single,
            split_ratio: 0.50,
            is_dragging_split: false,
            mcp_shared: true,
            editing_alias: false,
            alias_input,
            _subscriptions: vec![alias_sub],
        };
        this.add_tab(RightDrawer::CommandGroup, window, cx);
        this
    }

    fn apply_active_alias(&mut self, val: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == self.active_tab_id) {
            tab.alias = if val.is_empty() { None } else { Some(val.clone()) };
        }
        self.editing_alias = false;
        self.backend.notify_success(if val.is_empty() {
            "已恢复默认串口标签名".to_string()
        } else {
            format!("已重命名当前标签为「{}」", val)
        });
        cx.notify();
    }

    pub fn add_tab(&mut self, default_drawer: RightDrawer, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let preferred_port_idx = self.tabs.len();
        let is_connected = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(256)));
        let pane = cx.new(|cx| {
            SerialSessionPane::new(
                id,
                self.backend.clone(),
                self.locale,
                preferred_port_idx,
                default_drawer,
                Arc::clone(&is_connected),
                Arc::clone(&logs),
                window,
                cx,
            )
        });
        self.tabs.push(SessionTabItem {
            id,
            alias: None,
            pane,
            is_connected,
            logs,
        });
        self.active_tab_id = id;
        cx.notify();
        id
    }

    pub fn close_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        if let Some(pos) = self.tabs.iter().position(|t| t.id == id) {
            let item = self.tabs.remove(pos);
            item.pane.update(cx, |p, _| p.disconnect_if_open());
            if self.active_tab_id == id {
                self.active_tab_id = self.tabs[pos.min(self.tabs.len() - 1)].id;
            }
            if self.secondary_tab_id == Some(id) {
                self.secondary_tab_id = self.tabs.iter().find(|t| t.id != self.active_tab_id).map(|t| t.id);
            }
            if self.tabs.len() < 2 {
                self.split_mode = SplitMode::Single;
            }
            cx.notify();
        }
    }

    pub fn set_split_mode(&mut self, mode: SplitMode, window: &mut Window, cx: &mut Context<Self>) {
        if mode != SplitMode::Single && self.tabs.len() < 2 {
            // Auto-create a second session tab for 1-click split screen!
            let prev_active = self.active_tab_id;
            let new_id = self.add_tab(RightDrawer::None, window, cx);
            self.active_tab_id = prev_active;
            self.secondary_tab_id = Some(new_id);
        }
        self.split_mode = mode;
        if mode != SplitMode::Single {
            let valid = self
                .secondary_tab_id
                .map(|sid| sid != self.active_tab_id && self.tabs.iter().any(|t| t.id == sid))
                .unwrap_or(false);
            if !valid {
                self.secondary_tab_id = self
                    .tabs
                    .iter()
                    .find(|t| t.id != self.active_tab_id)
                    .map(|t| t.id)
                    .or_else(|| self.tabs.first().map(|t| t.id));
            }
        }
        cx.notify();
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn split_mode(&self) -> SplitMode {
        self.split_mode
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn is_connected(&self) -> bool {
        self.tabs.iter().any(|t| t.is_connected.load(Ordering::Relaxed))
    }

    pub fn log_count(&self) -> usize {
        self.tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
            .map(|t| t.logs.lock().unwrap().len())
            .unwrap_or(0)
    }

    pub fn inject_demo_rx(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == self.active_tab_id).or_else(|| self.tabs.first()) {
            tab.pane.update(cx, |p, cx| p.inject_demo_rx(cx));
        }
    }

    pub fn send_payload(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == self.active_tab_id).or_else(|| self.tabs.first()) {
            tab.pane.update(cx, |p, cx| p.send_payload(text, cx));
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
        let amber: Hsla = rgb(0xf59e0b).into();

        let connected_count = self
            .tabs
            .iter()
            .filter(|t| t.is_connected.load(Ordering::Relaxed))
            .count();
        let total_tabs = self.tabs.len();

        let primary_pane = self
            .tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
            .map(|t| t.pane.clone());

        let secondary_pane = self
            .secondary_tab_id
            .and_then(|sid| self.tabs.iter().find(|t| t.id == sid))
            .map(|t| t.pane.clone());

        let ratio = self.split_ratio;
        let tab_headers: Vec<(usize, String, bool)> = self
            .tabs
            .iter()
            .map(|t| {
                let lbl = t.alias.clone().unwrap_or_else(|| t.pane.read(cx).tab_label());
                let conn = t.is_connected.load(Ordering::Relaxed);
                (t.id, lbl, conn)
            })
            .collect();

        v_flex()
            .size_full()
            .bg(bg)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if !this.is_dragging_split || this.split_mode == SplitMode::Single {
                    return;
                }
                let vp = window.viewport_size();
                let new_ratio = match this.split_mode {
                    SplitMode::Horizontal => {
                        let w: f32 = vp.width.into();
                        let x: f32 = ev.position.x.into();
                        (x / w.max(1.0)).clamp(0.20, 0.80)
                    }
                    SplitMode::Vertical => {
                        let h: f32 = vp.height.into();
                        let y: f32 = ev.position.y.into();
                        // Approximate top header + tabbar (~120px) and footer (~26px)
                        let usable_h = (h - 146.0).max(200.0);
                        ((y - 120.0) / usable_h).clamp(0.20, 0.80)
                    }
                    SplitMode::Single => 0.50,
                };
                this.split_ratio = new_ratio;
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.is_dragging_split {
                        this.is_dragging_split = false;
                        cx.notify();
                    }
                }),
            )
            // Top Chrome / VS Code Style Multi-Session Tab Bar + Split Screen Switcher
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .pt_1()
                    .pb_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(card_bg)
                    .border_b_1()
                    .border_color(border)
                    // Left: Scrollable Session Tabs + New Tab Button
                    .child(
                        h_flex()
                            .id("serial-session-tabs")
                            .flex_1()
                            .gap_1()
                            .items_center()
                            .overflow_x_scroll()
                            .children(tab_headers.iter().map(|(tid, label, conn)| {
                                let id = *tid;
                                let active = self.active_tab_id == id;
                                let is_secondary = self.split_mode != SplitMode::Single && self.secondary_tab_id == Some(id);
                                h_flex()
                                    .id(("stab", id))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px_2p5()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if active {
                                        emerald
                                    } else if is_secondary {
                                        rgb(0x38bdf8).into()
                                    } else {
                                        border
                                    })
                                    .bg(if active { bg } else { card_bg })
                                    .hover(|s| s.bg(theme.accent))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.active_tab_id = id;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(px(7.))
                                            .h(px(7.))
                                            .rounded_full()
                                            .bg(if *conn { emerald } else { muted_fg }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(if active { theme.foreground } else { muted_fg })
                                            .child(label.clone()),
                                    )
                                    .when(is_secondary, |this| {
                                        this.child(div().text_size(px(9.)).text_color(rgb(0x38bdf8)).child("副屏"))
                                    })
                                    .when(total_tabs > 1, |this| {
                                        this.child(
                                            Button::new(("stab-close", id))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.close_tab(id, cx);
                                                })),
                                        )
                                    })
                            }))
                            .child(
                                Button::new("add-serial-tab")
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .label("新建串口标签")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab(RightDrawer::None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("rename-serial-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("重命名")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.editing_alias = !this.editing_alias;
                                        if this.editing_alias {
                                            let cur = this
                                                .tabs
                                                .iter()
                                                .find(|t| t.id == this.active_tab_id)
                                                .and_then(|t| t.alias.clone())
                                                .unwrap_or_default();
                                            this.alias_input.update(cx, |st, cx| {
                                                st.set_value(cur, window, cx);
                                                st.focus(window, cx);
                                            });
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Right: Split Mode Switcher + MCP Share Lock + Concurrent Counter
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                h_flex()
                                    .p_0p5()
                                    .gap_0p5()
                                    .rounded_md()
                                    .bg(bg)
                                    .border_1()
                                    .border_color(border)
                                    .child({
                                        let b = Button::new("split-single")
                                            .xsmall()
                                            .label("单屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(SplitMode::Single, window, cx);
                                            }));
                                        if self.split_mode == SplitMode::Single { b.primary() } else { b.ghost() }
                                    })
                                    .child({
                                        let b = Button::new("split-h")
                                            .xsmall()
                                            .label("左右分屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(SplitMode::Horizontal, window, cx);
                                            }));
                                        if self.split_mode == SplitMode::Horizontal { b.primary() } else { b.ghost() }
                                    })
                                    .child({
                                        let b = Button::new("split-v")
                                            .xsmall()
                                            .label("上下分屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(SplitMode::Vertical, window, cx);
                                            }));
                                        if self.split_mode == SplitMode::Vertical { b.primary() } else { b.ghost() }
                                    }),
                            )
                            .child(
                                div()
                                    .id("mcp-bridge-toggle")
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if self.mcp_shared { emerald.opacity(0.45) } else { amber.opacity(0.45) })
                                    .bg(if self.mcp_shared { emerald.opacity(0.12) } else { amber.opacity(0.12) })
                                    .text_size(px(10.5))
                                    .font_semibold()
                                    .text_color(if self.mcp_shared { emerald } else { amber })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mcp_shared = !this.mcp_shared;
                                        cx.notify();
                                    }))
                                    .child(if self.mcp_shared { "MCP 共享" } else { "独占锁定" }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(muted_fg)
                                    .child(format!("并发: {}/{}", connected_count, total_tabs)),
                            ),
                    ),
            )
            // Optional Inline Tab Alias Rename Bar
            .when(self.editing_alias, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(card_bg)
                        .border_b_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted_fg).child("当前标签别名:"))
                        .child(div().w(px(240.)).child(Input::new(&self.alias_input).xsmall()))
                        .child(
                            Button::new("alias-save")
                                .xsmall()
                                .primary()
                                .label("确定")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let val = this.alias_input.read(cx).value().trim().to_string();
                                    this.apply_active_alias(val, cx);
                                })),
                        )
                        .child(
                            Button::new("alias-cancel")
                                .xsmall()
                                .ghost()
                                .label("取消")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_alias = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Workspace Body: Single vs Horizontal Split vs Vertical Split
            .child(match self.split_mode {
                SplitMode::Single => div()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .when_some(primary_pane, |this, pane| this.child(pane))
                    .into_any_element(),
                SplitMode::Horizontal => h_flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(relative(ratio))
                            .h_full()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(border)
                            .when_some(primary_pane, |this, pane| this.child(pane)),
                    )
                    // Vertical Splitter Drag Handle (drag smoothly to resize; click resets/adjusts)
                    .child(
                        div()
                            .id("h-splitter")
                            .w(px(6.))
                            .h_full()
                            .bg(if self.is_dragging_split { emerald.opacity(0.45) } else { card_bg })
                            .hover(|s| s.bg(emerald.opacity(0.3)))
                            .cursor_col_resize()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.is_dragging_split = true;
                                    cx.notify();
                                }),
                            )
                            .child(div().w(px(2.)).h(px(36.)).rounded_full().bg(if self.is_dragging_split { emerald } else { muted_fg.opacity(0.6) })),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .child(self.render_secondary_header(&tab_headers, ratio, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .w_full()
                                    .overflow_hidden()
                                    .when_some(secondary_pane, |this, pane| this.child(pane)),
                            ),
                    )
                    .into_any_element(),
                SplitMode::Vertical => v_flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(relative(ratio))
                            .w_full()
                            .overflow_hidden()
                            .border_b_1()
                            .border_color(border)
                            .when_some(primary_pane, |this, pane| this.child(pane)),
                    )
                    // Horizontal Splitter Drag Handle (drag smoothly to resize)
                    .child(
                        div()
                            .id("v-splitter")
                            .h(px(6.))
                            .w_full()
                            .bg(if self.is_dragging_split { emerald.opacity(0.45) } else { card_bg })
                            .hover(|s| s.bg(emerald.opacity(0.3)))
                            .cursor_row_resize()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.is_dragging_split = true;
                                    cx.notify();
                                }),
                            )
                            .child(div().h(px(2.)).w(px(36.)).rounded_full().bg(if self.is_dragging_split { emerald } else { muted_fg.opacity(0.6) })),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .w_full()
                            .overflow_hidden()
                            .child(self.render_secondary_header(&tab_headers, ratio, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .w_full()
                                    .overflow_hidden()
                                    .when_some(secondary_pane, |this, pane| this.child(pane)),
                            ),
                    )
                    .into_any_element(),
            })
    }
}

impl SerialTerminalView {
    fn render_secondary_header(
        &self,
        tab_headers: &[(usize, String, bool)],
        ratio: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x38bdf8).into();
        let pct = (ratio * 100.0).round() as u32;

        h_flex()
            .w_full()
            .px_2p5()
            .py_1()
            .gap_2()
            .items_center()
            .justify_between()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().text_size(px(10.5)).font_semibold().text_color(cyan).child("副屏会话:"))
                    .children(tab_headers.iter().map(|(tid, label, _)| {
                        let id = *tid;
                        let selected = self.secondary_tab_id == Some(id);
                        div()
                            .id(("sec-pick", id))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected { cyan } else { theme.border })
                            .bg(if selected { cyan.opacity(0.16) } else { theme.background })
                            .text_size(px(10.5))
                            .text_color(if selected { cyan } else { theme.muted_foreground })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.secondary_tab_id = Some(id);
                                cx.notify();
                            }))
                            .child(label.clone())
                    })),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("split-ratio-btn")
                            .xsmall()
                            .ghost()
                            .label(format!("比例 {}/{} (重置)", pct, 100 - pct))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.split_ratio = 0.50;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("close-split-btn")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_split_mode(SplitMode::Single, window, cx);
                            })),
                    ),
            )
    }
}
