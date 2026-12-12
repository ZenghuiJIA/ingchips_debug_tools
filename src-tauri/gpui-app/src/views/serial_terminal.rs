use crate::i18n::{loc_text, tr, Locale};
use crate::views::ansi::{parse_ansi_spans, strip_ansi, TtyScreenBuffer};
use gpui::{
    canvas, div, point, prelude::*, px, relative, rgb, uniform_list, ClipboardItem, Context,
    Entity, FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    modbus::{build_ascii_request, build_rtu_request, ModbusFunction},
    serial::{
        encode_command, encode_custom_protocol_frame, CustomProtoField, CustomProtoFieldKind,
        DeviceKind, LineEnding, PortInfo, SerialFraming,
    },
    AppConfig, AutoLogger, BackendEvent, DesktopBackend, PersistedHighlightRule, SerialDataBits,
    SerialFlowControl, SerialOpenOptions,
};
use regex::Regex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_LOG_LINES: usize = 2000;
const MINI_WAVE_COLORS: [u32; 4] = [0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e];
const MINI_WAVE_POINTS: usize = 160;

/// Match a log text line against either plain substring or Regex filter.
fn match_log_filter(text: &str, query: &str, use_regex: bool, compiled: Option<&Regex>) -> bool {
    if query.is_empty() {
        return true;
    }
    if use_regex {
        compiled.map_or(false, |re| re.is_match(text))
    } else {
        text.to_lowercase().contains(&query.to_lowercase())
    }
}

/// Return the first matching highlight color for a serial log line.
fn match_highlight_color(text: &str, rules: &[PersistedHighlightRule]) -> Option<Hsla> {
    for r in rules {
        if !r.enabled || r.keyword.trim().is_empty() {
            continue;
        }
        let matched = if r.is_regex {
            Regex::new(&format!("(?i){}", r.keyword))
                .map(|re| re.is_match(text))
                .unwrap_or(false)
        } else {
            text.to_lowercase().contains(&r.keyword.to_lowercase())
        };
        if matched {
            return Some(rgb(r.color_hex).into());
        }
    }
    None
}
const BAUD_PRESETS: [(&str, u32); 13] = [
    ("1200", 1_200),
    ("2400", 2_400),
    ("4800", 4_800),
    ("9600", 9_600),
    ("115200", 115_200),
    ("460800", 460_800),
    ("921600", 921_600),
    ("1M (1000000)", 1_000_000),
    ("1152000", 1_152_000),
    ("1.5M (1500000)", 1_500_000),
    ("2M (2000000)", 2_000_000),
    ("4M (4000000)", 4_000_000),
    ("8M (8000000)", 8_000_000),
];

/// Parse custom baud rate strings including shorthand suffixes like `1M`, `1.5M`, `2M`, `4M`, `8M`, `115.2k`.
fn parse_custom_baud(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let val_f = if let Some(num) = s.strip_suffix('m') {
        num.trim().parse::<f64>().ok()? * 1_000_000.0
    } else if let Some(num) = s.strip_suffix('k') {
        num.trim().parse::<f64>().ok()? * 1_000.0
    } else {
        s.parse::<f64>().ok()?
    };
    if val_f.is_finite() && (300.0..=12_000_000.0).contains(&val_f) {
        Some(val_f.round() as u32)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    Single,
    Horizontal, // Left / Right side-by-side
    Vertical,   // Top / Bottom stacked
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransport {
    Serial,
    TcpClient,
    TcpServer,
    Udp,
    Rtt,
}

impl SessionTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Serial => "串口",
            Self::TcpClient => "TCP Client",
            Self::TcpServer => "TCP Server",
            Self::Udp => "UDP",
            Self::Rtt => "SWD RTT",
        }
    }

    pub fn next_net(self) -> Self {
        match self {
            Self::TcpClient => Self::TcpServer,
            Self::TcpServer => Self::Udp,
            Self::Udp => Self::Rtt,
            Self::Rtt => Self::TcpClient,
            Self::Serial => Self::TcpClient,
        }
    }

    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Serial => "",
            Self::TcpClient => "127.0.0.1:9000",
            Self::TcpServer => "0.0.0.0:9000",
            Self::Udp => "127.0.0.1:9001",
            Self::Rtt => "127.0.0.1:19021",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightDrawer {
    None,
    ControlPad,
    Protocol,
    CommandGroup,
    Triggers,
    Modbus,
    IngFlash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlWidgetKind {
    Switch,
    Slider,
    Number,
    Button,
}

#[derive(Debug, Clone)]
pub struct ControlWidget {
    pub name: String,
    pub kind: ControlWidgetKind,
    pub template: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub unit: String,
}

impl ControlWidget {
    pub fn render_command(&self) -> String {
        let val_str = match self.kind {
            ControlWidgetKind::Switch => if self.value != 0.0 { "1".to_string() } else { "0".to_string() },
            _ => {
                if (self.value.fract()).abs() < 1e-6 {
                    format!("{}", self.value as i64)
                } else {
                    format!("{:.2}", self.value)
                }
            }
        };
        self.template.replace("{{val}}", &val_str)
    }
}

#[derive(Debug, Clone)]
pub struct CustomTriggerRule {
    pub keyword: String,
    pub reply: String,
    pub enabled: bool,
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
    transport: SessionTransport,
    net_addr_input: Entity<InputState>,
    net_stop_flag: Arc<AtomicBool>,
    net_tx_sender: Arc<Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>>,
    ports: Vec<PortInfo>,
    selected_port_idx: usize,
    active_port_filter: Arc<Mutex<Option<String>>>,
    port_select: Entity<SelectState<Vec<String>>>,
    baud_idx: usize,
    baud_custom_mode: bool,
    baud_select: Entity<SelectState<Vec<String>>>,
    custom_baud_input: Entity<InputState>,
    framing: SerialFraming,
    framing_select: Entity<SelectState<Vec<String>>>,
    data_bits: SerialDataBits,
    data_bits_select: Entity<SelectState<Vec<String>>>,
    flow_control: SerialFlowControl,
    flow_select: Entity<SelectState<Vec<String>>>,
    eol_select: Entity<SelectState<Vec<String>>>,
    crc_select: Entity<SelectState<Vec<String>>>,
    auto_logger: Arc<Mutex<AutoLogger>>,
    regex_filter: bool,
    search_match_idx: usize,
    highlight_rules: Vec<PersistedHighlightRule>,
    show_mini_wave: bool,
    mini_wave: Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>>,
    drawer_width_px: f32,
    drawer_resizing: bool,
    drawer_resize_start_x: f32,
    drawer_resize_start_w: f32,
    history_cursor: Option<usize>,
    is_connected: Arc<AtomicBool>,
    dtr: bool,
    rts: bool,
    hex_mode: bool,
    tty_mode: bool,
    local_echo: bool,
    paused: bool,
    frozen_logs: Vec<Arc<LogEntry>>,
    auto_reconnect: bool,
    reconnect_pending: Arc<AtomicBool>,
    reconnect_ticks: u32,
    tty_buffer: Arc<Mutex<TtyScreenBuffer>>,
    tty_focus: FocusHandle,
    show_timestamp: bool,
    auto_scroll: bool,
    keep_input: bool,
    line_ending: LineEnding,
    checksum_algo: ChecksumAlgo,
    drawer: RightDrawer,
    last_drawer: RightDrawer,
    control_widgets: Vec<ControlWidget>,
    widget_auto_send: bool,
    widget_tpl_input: Entity<InputState>,
    proto_header: String,
    proto_tail: String,
    proto_checksum: ChecksumAlgo,
    proto_auto_send: bool,
    proto_fields: Vec<CustomProtoField>,
    repeat_enabled: bool,
    repeat_interval_idx: usize,
    repeat_ticks: u32,
    repeat_sent_count: usize,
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
    custom_triggers: Arc<Mutex<Vec<CustomTriggerRule>>>,
    trig_kw_input: Entity<InputState>,
    trig_reply_input: Entity<InputState>,
    ing_file_path: Option<String>,
    ing_chip_idx: usize,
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
        transport: SessionTransport,
        preferred_port_idx: usize,
        default_drawer: RightDrawer,
        is_connected: Arc<AtomicBool>,
        logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let net_addr_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(transport.default_endpoint())
                .placeholder("host:port (如 127.0.0.1:9000)")
        });
        let net_stop_flag = Arc::new(AtomicBool::new(false));
        let net_tx_sender = Arc::new(Mutex::new(None));
        let custom_baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("如 74880 或 3M"));
        let trig_kw_input = cx.new(|cx| InputState::new(window, cx).placeholder("匹配关键词 (如 OK)"));
        let trig_reply_input = cx.new(|cx| InputState::new(window, cx).placeholder("自动回复 (可选)"));
        let widget_tpl_input = cx.new(|cx| InputState::new(window, cx).placeholder("模板 (如 SERVO={{val}})"));
        let custom_triggers: Arc<Mutex<Vec<CustomTriggerRule>>> = Arc::new(Mutex::new(Vec::new()));
        let ports = backend.serial.list_ports();
        let selected_port_idx = if ports.is_empty() {
            0
        } else {
            preferred_port_idx % ports.len()
        };
        let port_items: Vec<String> = if ports.is_empty() {
            vec!["无可用串口".into()]
        } else {
            ports.iter().map(|p| p.display_label()).collect()
        };
        let port_select = cx.new(|cx| {
            SelectState::new(
                port_items,
                Some(IndexPath::default().row(selected_port_idx)),
                window,
                cx,
            )
        });
        let app_cfg = AppConfig::load();
        let init_baud_idx = BAUD_PRESETS
            .iter()
            .position(|(_, b)| *b == app_cfg.serial_default_baud)
            .unwrap_or(4);
        let init_framing = SerialFraming::from_label(&app_cfg.serial_default_framing);
        let init_framing_idx = match init_framing {
            SerialFraming::N81 => 0,
            SerialFraming::E81 => 1,
            SerialFraming::O81 => 2,
            SerialFraming::N82 => 3,
        };
        let init_data_bits = SerialDataBits::from_u8(app_cfg.serial_default_data_bits);
        let init_data_bits_idx = match init_data_bits {
            SerialDataBits::Eight => 0,
            SerialDataBits::Seven => 1,
            SerialDataBits::Six => 2,
            SerialDataBits::Five => 3,
        };
        let init_flow = SerialFlowControl::from_label(&app_cfg.serial_default_flow_control);
        let init_flow_idx = match init_flow {
            SerialFlowControl::None => 0,
            SerialFlowControl::Hardware => 1,
            SerialFlowControl::Software => 2,
        };
        let mut baud_items: Vec<String> = BAUD_PRESETS.iter().map(|(lbl, _)| (*lbl).to_string()).collect();
        baud_items.push("自定义...".into());
        let baud_select = cx.new(|cx| {
            SelectState::new(baud_items, Some(IndexPath::default().row(init_baud_idx)), window, cx)
        });
        let framing_select = cx.new(|cx| {
            SelectState::new(
                vec!["8N1".into(), "8E1".into(), "8O1".into(), "8N2".into()],
                Some(IndexPath::default().row(init_framing_idx)),
                window,
                cx,
            )
        });
        let data_bits_select = cx.new(|cx| {
            SelectState::new(
                vec!["8 bit".into(), "7 bit".into(), "6 bit".into(), "5 bit".into()],
                Some(IndexPath::default().row(init_data_bits_idx)),
                window,
                cx,
            )
        });
        let flow_select = cx.new(|cx| {
            SelectState::new(
                vec!["None".into(), "RTS/CTS".into(), "XON/XOFF".into()],
                Some(IndexPath::default().row(init_flow_idx)),
                window,
                cx,
            )
        });
        let eol_select = cx.new(|cx| {
            SelectState::new(
                vec!["CRLF".into(), "LF".into(), "CR".into(), "RAW".into(), "HEX".into()],
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let crc_select = cx.new(|cx| {
            SelectState::new(
                vec!["无校验".into(), "SUM8".into(), "XOR8".into(), "CRC16-Modbus".into(), "CRC16-CCITT".into(), "CRC32".into()],
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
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
        let tty_buffer = Arc::new(Mutex::new(TtyScreenBuffer::new(1000)));
        let tty_focus = cx.focus_handle();
        let reconnect_pending = Arc::new(AtomicBool::new(false));

        let logs_ref = Arc::clone(&logs);
        let tty_ref = Arc::clone(&tty_buffer);
        let reconn_ref = Arc::clone(&reconnect_pending);
        let conn_ref = Arc::clone(&is_connected);
        let rx_bytes_ref = Arc::clone(&rx_bytes);
        let rx_dirty_ref = Arc::clone(&rx_dirty);
        let port_filter_ref = Arc::clone(&active_port_filter);
        let trig1_ref = Arc::clone(&trigger_1_enabled);
        let trig2_ref = Arc::clone(&trigger_2_enabled);
        let custom_trigs_ref = Arc::clone(&custom_triggers);
        let backend_trig = backend.clone();
        let auto_logger = Arc::new(Mutex::new(AutoLogger::new()));
        let auto_logger_ref = Arc::clone(&auto_logger);
        let mini_wave: Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>> = Arc::new(Mutex::new(Vec::new()));
        let mini_wave_ref = Arc::clone(&mini_wave);
        let sim_port_tag = format!("SIM{}", tab_id);

        let sub_id = backend.events.subscribe(move |ev| {
            match ev {
                BackendEvent::WaveformPoints(wp) => {
                    let mut mw = mini_wave_ref.lock().unwrap();
                    for pt in &wp.points {
                        if let Some((_, _, q)) = mw.iter_mut().find(|(n, _, _)| n == &pt.channel) {
                            if q.len() >= MINI_WAVE_POINTS {
                                q.pop_front();
                            }
                            q.push_back(pt.value);
                        } else if mw.len() < 4 {
                            let col: Hsla = rgb(MINI_WAVE_COLORS[mw.len() % MINI_WAVE_COLORS.len()]).into();
                            let mut q = VecDeque::with_capacity(MINI_WAVE_POINTS);
                            q.push_back(pt.value);
                            mw.push((pt.channel.clone(), col, q));
                        }
                    }
                    rx_dirty_ref.store(true, Ordering::Release);
                    return;
                }
                BackendEvent::SerialDisconnected { port, reason } => {
                    let target_port = port_filter_ref.lock().unwrap().clone();
                    if target_port.as_deref() == Some(port.as_str()) {
                        conn_ref.store(false, Ordering::Relaxed);
                        if !reason.contains("用户主动断开") {
                            reconn_ref.store(true, Ordering::Release);
                        }
                        rx_dirty_ref.store(true, Ordering::Release);
                    }
                    return;
                }
                BackendEvent::SerialRx(rx) => {
                    let target_port = port_filter_ref.lock().unwrap().clone();
                    let matches_port = rx.port.as_ref() == sim_port_tag
                        || target_port.as_deref() == Some(rx.port.as_ref());
                    if !matches_port {
                        return;
                    }
                    rx_bytes_ref.fetch_add(rx.data.len(), Ordering::Relaxed);
                    // Cap single-chunk TTY feed & log preview length to prevent UI layout stall under binary floods
                    let tty_slice = if rx.data.len() > 4096 { &rx.data[..4096] } else { &rx.data };
                    tty_ref.lock().unwrap().feed_bytes(tty_slice);
                    let raw_text = String::from_utf8_lossy(if rx.data.len() > 512 { &rx.data[..512] } else { &rx.data });
                    let text_owned = if rx.data.len() > 512 {
                        format!("{} ... (+{} B)", raw_text, rx.data.len() - 512)
                    } else {
                        raw_text.into_owned()
                    };
                    let mut q = logs_ref.lock().unwrap();
                    if q.len() >= MAX_LOG_LINES {
                        q.pop_front();
                    }
                    let stored_raw: Arc<[u8]> = if rx.data.len() > 4096 {
                        Arc::from(&rx.data[..4096])
                    } else {
                        Arc::clone(&rx.data)
                    };
                    q.push_back(Arc::new(LogEntry {
                        direction: "RX",
                        text: text_owned.clone().into(),
                        raw: stored_raw,
                        timestamp_ms: rx.timestamp_ms,
                    }));
                    {
                        let mut logger = auto_logger_ref.lock().unwrap();
                        if logger.is_active() {
                            logger.write_entry(
                                &format!("{}ms", rx.timestamp_ms % 100_000),
                                "RX",
                                text_owned.trim_end(),
                            );
                        }
                    }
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
                    let matched_replies: Vec<(String, String)> = {
                        let rules = custom_trigs_ref.lock().unwrap();
                        rules
                            .iter()
                            .filter(|r| r.enabled && !r.keyword.is_empty() && text_owned.contains(&r.keyword))
                            .map(|r| (r.keyword.clone(), r.reply.clone()))
                            .collect()
                    };
                    for (kw, reply) in matched_replies {
                        q.push_back(Arc::new(LogEntry {
                            direction: "SYS",
                            text: if reply.is_empty() {
                                format!("[自定义触发] 命中关键词 \"{}\"", kw)
                            } else {
                                format!("[自定义触发] 命中 \"{}\" → 自动回复: {}", kw, reply)
                            }
                            .into(),
                            raw: Arc::from(&[][..]),
                            timestamp_ms: rx.timestamp_ms,
                        }));
                        if !reply.is_empty() {
                            if let Some(ref p) = target_port {
                                let mut bytes = reply.into_bytes();
                                bytes.extend_from_slice(b"\r\n");
                                let _ = backend_trig.serial.send(p, &bytes);
                            }
                        }
                    }
                    rx_dirty_ref.store(true, Ordering::Release);
                }
                _ => {}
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
                        let mut need_notify = view.rx_dirty.swap(false, Ordering::AcqRel);
                        if view.repeat_enabled {
                            let periods = [2u32, 5, 10, 20]; // 100ms, 250ms, 500ms, 1000ms
                            let target_ticks = periods[view.repeat_interval_idx % periods.len()];
                            view.repeat_ticks += 1;
                            if view.repeat_ticks >= target_ticks {
                                view.repeat_ticks = 0;
                                let payload = view.cmd_input.read(cx).value().to_string();
                                if !payload.trim().is_empty() {
                                    view.repeat_sent_count += 1;
                                    view.send_payload(&payload, cx);
                                    need_notify = false;
                                }
                            }
                        }
                        if view.auto_reconnect
                            && view.transport == SessionTransport::Serial
                            && !view.is_connected.load(Ordering::Relaxed)
                            && view.reconnect_pending.load(Ordering::Acquire)
                        {
                            view.reconnect_ticks += 1;
                            if view.reconnect_ticks >= 20 {
                                view.reconnect_ticks = 0;
                                let target_port = view.active_port_filter.lock().unwrap().clone();
                                if let Some(tp) = target_port {
                                    let refreshed = view.backend.serial.list_ports();
                                    if let Some(pos) = refreshed.iter().position(|p| p.port_name == tp) {
                                        view.ports = refreshed;
                                        view.selected_port_idx = pos;
                                        view.reconnect_pending.store(false, Ordering::Release);
                                        view.toggle_connection(cx);
                                        view.backend.notify_success(format!("串口 {} 已自动重连", tp));
                                        need_notify = false;
                                    }
                                }
                            }
                        }
                        if need_notify && !view.paused {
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

        let port_sub = cx.subscribe_in(&port_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                if let Some(pos) = this.ports.iter().position(|p| p.display_label() == *chosen) {
                    this.disconnect_if_open();
                    this.selected_port_idx = pos;
                    *this.active_port_filter.lock().unwrap() = Some(this.ports[pos].port_name.clone());
                    cx.notify();
                }
            }
        });
        let baud_sub = cx.subscribe_in(&baud_select, window, |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                if chosen == "自定义..." {
                    this.baud_custom_mode = true;
                    this.custom_baud_input.update(cx, |inp, cx| inp.focus(window, cx));
                } else if let Some(pos) = BAUD_PRESETS.iter().position(|(lbl, _)| *lbl == chosen.as_str()) {
                    this.baud_custom_mode = false;
                    this.baud_idx = pos;
                    if this.is_connected.load(Ordering::Relaxed) && this.transport == SessionTransport::Serial {
                        this.disconnect_if_open();
                        this.toggle_connection(cx);
                        return;
                    }
                }
                cx.notify();
            }
        });
        let custom_baud_sub = cx.subscribe_in(&custom_baud_input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                if let Some(b) = parse_custom_baud(&this.custom_baud_input.read(cx).value()) {
                    this.backend.notify_info(format!("自定义波特率已设为 {} bps", b));
                    if this.is_connected.load(Ordering::Relaxed) && this.transport == SessionTransport::Serial {
                        this.disconnect_if_open();
                        this.toggle_connection(cx);
                        return;
                    }
                } else {
                    this.backend.notify_warn("无效波特率 (支持 300..12000000 或 1M/1.5M/2M/4M/8M)");
                }
                cx.notify();
            }
        });
        let framing_sub = cx.subscribe_in(&framing_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.framing = SerialFraming::from_label(chosen);
                this.persist_serial_prefs();
                if this.is_connected.load(Ordering::Relaxed) && this.transport == SessionTransport::Serial {
                    this.disconnect_if_open();
                    this.toggle_connection(cx);
                    return;
                }
                cx.notify();
            }
        });
        let data_bits_sub = cx.subscribe_in(&data_bits_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.data_bits = match chosen.as_str() {
                    "7 bit" => SerialDataBits::Seven,
                    "6 bit" => SerialDataBits::Six,
                    "5 bit" => SerialDataBits::Five,
                    _ => SerialDataBits::Eight,
                };
                this.persist_serial_prefs();
                if this.is_connected.load(Ordering::Relaxed) && this.transport == SessionTransport::Serial {
                    this.disconnect_if_open();
                    this.toggle_connection(cx);
                    return;
                }
                cx.notify();
            }
        });
        let flow_sub = cx.subscribe_in(&flow_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.flow_control = SerialFlowControl::from_label(chosen);
                this.persist_serial_prefs();
                if this.is_connected.load(Ordering::Relaxed) && this.transport == SessionTransport::Serial {
                    this.disconnect_if_open();
                    this.toggle_connection(cx);
                    return;
                }
                cx.notify();
            }
        });
        let eol_sub = cx.subscribe_in(&eol_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.line_ending = match chosen.as_str() {
                    "LF" => LineEnding::Lf,
                    "CR" => LineEnding::Cr,
                    "RAW" => LineEnding::Raw,
                    "HEX" => LineEnding::Hex,
                    _ => LineEnding::Crlf,
                };
                cx.notify();
            }
        });
        let crc_sub = cx.subscribe_in(&crc_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.checksum_algo = match chosen.as_str() {
                    "SUM8" => ChecksumAlgo::Sum8,
                    "XOR8" => ChecksumAlgo::Xor8,
                    "CRC16-Modbus" => ChecksumAlgo::Crc16Modbus,
                    "CRC16-CCITT" => ChecksumAlgo::Crc16Ccitt,
                    "CRC32" => ChecksumAlgo::Crc32,
                    _ => ChecksumAlgo::None,
                };
                cx.notify();
            }
        });

        Self {
            tab_id,
            backend,
            locale,
            transport,
            net_addr_input,
            net_stop_flag,
            net_tx_sender,
            ports,
            selected_port_idx,
            active_port_filter,
            port_select,
            baud_idx: init_baud_idx,
            baud_custom_mode: false,
            baud_select,
            custom_baud_input,
            framing: init_framing,
            framing_select,
            data_bits: init_data_bits,
            data_bits_select,
            flow_control: init_flow,
            flow_select,
            eol_select,
            crc_select,
            auto_logger,
            regex_filter: false,
            search_match_idx: 0,
            highlight_rules: app_cfg.highlight_rules.clone(),
            show_mini_wave: false,
            mini_wave,
            drawer_width_px: 270.0,
            drawer_resizing: false,
            drawer_resize_start_x: 0.0,
            drawer_resize_start_w: 270.0,
            history_cursor: None,
            is_connected,
            dtr: false,
            rts: false,
            hex_mode: false,
            tty_mode: false,
            local_echo: false,
            paused: false,
            frozen_logs: Vec::new(),
            auto_reconnect: true,
            reconnect_pending,
            reconnect_ticks: 0,
            tty_buffer,
            tty_focus,
            show_timestamp: true,
            auto_scroll: true,
            keep_input: false,
            line_ending: LineEnding::Crlf,
            checksum_algo: ChecksumAlgo::None,
            drawer: default_drawer,
            last_drawer: if default_drawer == RightDrawer::None {
                RightDrawer::ControlPad
            } else {
                default_drawer
            },
            control_widgets: vec![
                ControlWidget {
                    name: "LED 指示灯".into(),
                    kind: ControlWidgetKind::Switch,
                    template: "LED={{val}}".into(),
                    value: 1.0,
                    min: 0.0,
                    max: 1.0,
                    step: 1.0,
                    unit: String::new(),
                },
                ControlWidget {
                    name: "PWM 占空比".into(),
                    kind: ControlWidgetKind::Slider,
                    template: "PWM={{val}}".into(),
                    value: 350.0,
                    min: 0.0,
                    max: 1000.0,
                    step: 50.0,
                    unit: "‰".into(),
                },
                ControlWidget {
                    name: "PID Kp 增益".into(),
                    kind: ControlWidgetKind::Number,
                    template: "KP={{val}}".into(),
                    value: 25.0,
                    min: 0.0,
                    max: 200.0,
                    step: 5.0,
                    unit: String::new(),
                },
                ControlWidget {
                    name: "电机急停".into(),
                    kind: ControlWidgetKind::Button,
                    template: "MOTOR=STOP".into(),
                    value: 0.0,
                    min: 0.0,
                    max: 1.0,
                    step: 1.0,
                    unit: String::new(),
                },
            ],
            widget_auto_send: true,
            widget_tpl_input,
            proto_header: "AA 55".into(),
            proto_tail: "0D 0A".into(),
            proto_checksum: ChecksumAlgo::Sum8,
            proto_auto_send: false,
            proto_fields: vec![
                CustomProtoField { name: "CMD".into(), kind: CustomProtoFieldKind::U8, value: 1.0 },
                CustomProtoField { name: "PWM".into(), kind: CustomProtoFieldKind::U16Le, value: 350.0 },
                CustomProtoField { name: "LED".into(), kind: CustomProtoFieldKind::Bool, value: 1.0 },
                CustomProtoField { name: "TARGET".into(), kind: CustomProtoFieldKind::I16Le, value: 1200.0 },
            ],
            repeat_enabled: false,
            repeat_interval_idx: 2,
            repeat_ticks: 0,
            repeat_sent_count: 0,
            rx_bytes,
            rx_dirty,
            tx_bytes: 0,
            logs,
            log_scroll_handle: UniformListScrollHandle::new(),
            cmd_input,
            filter_input,
            cmd_history: app_cfg.cmd_history.clone(),
            custom_presets: vec![
                ("查询固件版本".into(), "AT+VER".into(), "ASCII"),
                ("系统运行状态".into(), "AT+STAT?".into(), "ASCII"),
                ("查看 CLI 帮助".into(), "help".into(), "ASCII"),
                ("软复位重启".into(), "reboot".into(), "ASCII"),
                ("IMU 二进制请求".into(), "AA 55 01 00".into(), "HEX"),
            ],
            trigger_1_enabled,
            trigger_2_enabled,
            custom_triggers,
            trig_kw_input,
            trig_reply_input,
            ing_file_path: None,
            ing_chip_idx: 0,
            modbus_slave: 1,
            modbus_func: ModbusFunction::ReadHoldingRegisters,
            modbus_addr: 0,
            modbus_qty: 2,
            modbus_preview,
            status_msg: None,
            sub_id,
            _subscriptions: vec![
                cmd_sub,
                port_sub,
                baud_sub,
                custom_baud_sub,
                framing_sub,
                data_bits_sub,
                flow_sub,
                eol_sub,
                crc_sub,
            ],
        }
    }

    fn persist_serial_prefs(&self) {
        let mut cfg = AppConfig::load();
        cfg.serial_default_baud = BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1;
        cfg.serial_default_framing = self.framing.label().into();
        cfg.serial_default_data_bits = self.data_bits.as_u8();
        cfg.serial_default_flow_control = self.flow_control.label().into();
        cfg.cmd_history = self.cmd_history.clone();
        let _ = cfg.save();
    }

    pub fn focus_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    fn step_cmd_history(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.cmd_history.is_empty() {
            return;
        }
        let len = self.cmd_history.len();
        let next = match (self.history_cursor, up) {
            (None, true) => Some(0),
            (None, false) => None,
            (Some(i), true) => Some((i + 1).min(len - 1)),
            (Some(0), false) => None,
            (Some(i), false) => Some(i - 1),
        };
        self.history_cursor = next;
        let val = next
            .and_then(|idx| self.cmd_history.get(idx).cloned())
            .unwrap_or_default();
        self.cmd_input.update(cx, |st, cx| {
            st.set_value(val, window, cx);
        });
        cx.notify();
    }

    fn toggle_auto_log(&mut self, cx: &mut Context<Self>) {
        let stopped_info: Option<(u64, String)> = {
            let mut logger = self.auto_logger.lock().unwrap();
            if logger.is_active() {
                let bytes = logger.bytes_written();
                let path = logger
                    .path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                logger.stop();
                Some((bytes, path))
            } else {
                None
            }
        };
        if let Some((bytes, path)) = stopped_info {
            self.push_sys_log(format!("实时日志存盘已停止 ({} B) → {}", bytes, path));
            self.backend
                .notify_info(format!("实时日志存盘已停止 ({} B)", bytes));
            cx.notify();
            return;
        }
        let logger_arc = Arc::clone(&self.auto_logger);
        let backend = self.backend.clone();
        let tab_id = self.tab_id;
        cx.spawn(async move |view, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    rfd::FileDialog::new()
                        .add_filter("Serial Log", &["log", "txt"])
                        .set_file_name(format!("serial_session_{}.log", tab_id))
                        .save_file()
                })
                .await;
            if let Some(path) = picked {
                let res = logger_arc.lock().unwrap().start(path.clone());
                let _ = view.update(cx, |v, cx| {
                    match res {
                        Ok(()) => {
                            v.push_sys_log(format!("已开启实时日志自动落盘 → {}", path.display()));
                            backend.notify_success(format!("实时存盘已启动: {}", path.display()));
                        }
                        Err(e) => {
                            v.push_sys_log(e.clone());
                            backend.notify_error(e);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    #[inline(never)]
    fn render_mini_waveform_dock(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let traces: Vec<(String, Hsla, Vec<f64>)> = self
            .mini_wave
            .lock()
            .unwrap()
            .iter()
            .map(|(n, c, q)| (n.clone(), *c, q.iter().copied().collect()))
            .collect();
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (_, _, vals) in &traces {
            for &v in vals {
                if v < lo { lo = v; }
                if v > hi { hi = v; }
            }
        }
        if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
            lo = -10.0;
            hi = 10.0;
        }
        let pad = (hi - lo) * 0.12;
        let y_min = lo - pad;
        let y_max = hi + pad;
        let legend = traces
            .iter()
            .map(|(n, c, v)| (*c, format!("{}={:+.2}", n, v.last().copied().unwrap_or(0.0))))
            .collect::<Vec<_>>();
        let grid_color = border.opacity(0.45);

        v_flex()
            .w_full()
            .h(px(138.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(border)
            .bg(card_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.6))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_size(px(10.5)).font_bold().text_color(theme.primary).child("同屏实时曲线 (串口遥测联动)"))
                            .children(legend.into_iter().map(|(col, label)| {
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(10.))
                                    .text_color(col)
                                    .child(label)
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("mw-clr", self.tab_id))
                                    .xsmall()
                                    .ghost()
                                    .label("清曲线")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mini_wave.lock().unwrap().clear();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("mw-hide", self.tab_id))
                                    .xsmall()
                                    .ghost()
                                    .label("收起")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_mini_wave = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        canvas(
                            move |_b, _w, _cx| {},
                            move |bounds, _, window, _cx| {
                                let w = bounds.size.width;
                                let h = bounds.size.height;
                                if w <= px(10.) || h <= px(10.) {
                                    return;
                                }
                                for i in 1..4 {
                                    let y = bounds.origin.y + h * (i as f32 / 4.0);
                                    let mut pb = PathBuilder::stroke(px(1.0));
                                    pb.move_to(point(bounds.origin.x, y));
                                    pb.line_to(point(bounds.origin.x + w, y));
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, grid_color);
                                    }
                                }
                                let span = (y_max - y_min).max(1e-6);
                                for (_, col, vals) in &traces {
                                    if vals.len() < 2 {
                                        continue;
                                    }
                                    let mut pb = PathBuilder::stroke(px(1.8));
                                    let count = vals.len();
                                    for (i, &val) in vals.iter().enumerate() {
                                        let nx = i as f32 / (count - 1).max(1) as f32;
                                        let ny = ((val - y_min) / span).clamp(0.0, 1.0) as f32;
                                        let pt = point(
                                            bounds.origin.x + w * nx,
                                            bounds.origin.y + h * (1.0 - ny),
                                        );
                                        if i == 0 { pb.move_to(pt); } else { pb.line_to(pt); }
                                    }
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, *col);
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .when(self.mini_wave.lock().unwrap().is_empty(), |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("等待串口 CSV / KV / JSON / JustFloat 遥测数据，或点击「仿真日志」立即预览曲线"),
                        )
                    }),
            )
            .into_any_element()
    }

    pub fn tab_label(&self) -> String {
        match self.transport {
            SessionTransport::Serial => {
                if let Some(p) = self.ports.get(self.selected_port_idx) {
                    format!("{} @ {}", p.port_name, BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1)
                } else {
                    format!("会话 #{} (未选串口)", self.tab_id)
                }
            }
            SessionTransport::TcpClient => format!("TCP #{}", self.tab_id),
            SessionTransport::TcpServer => format!("TCP-S #{}", self.tab_id),
            SessionTransport::Udp => format!("UDP #{}", self.tab_id),
            SessionTransport::Rtt => format!("RTT #{}", self.tab_id),
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn disconnect_if_open(&mut self) {
        self.net_stop_flag.store(true, Ordering::Relaxed);
        *self.net_tx_sender.lock().unwrap() = None;
        if self.is_connected.load(Ordering::Relaxed) {
            if self.transport == SessionTransport::Serial {
                if let Some(p) = self.ports.get(self.selected_port_idx) {
                    self.backend.serial.close(&p.port_name);
                }
            }
            self.is_connected.store(false, Ordering::Relaxed);
        }
    }

    pub fn refresh_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ports = self.backend.serial.list_ports();
        if self.selected_port_idx >= self.ports.len() {
            self.selected_port_idx = 0;
        }
        let items: Vec<String> = if self.ports.is_empty() {
            vec!["无可用串口".into()]
        } else {
            self.ports.iter().map(|p| p.display_label()).collect()
        };
        let sel = self.selected_port_idx;
        self.port_select.update(cx, |s, cx| {
            s.set_items(items, window, cx);
            s.set_selected_index(Some(IndexPath::default().row(sel)), window, cx);
        });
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
        if !trimmed.is_empty() {
            self.cmd_history.retain(|s| s != trimmed);
            self.cmd_history.insert(0, trimmed.to_string());
            if self.cmd_history.len() > 60 {
                self.cmd_history.truncate(60);
            }
            self.history_cursor = None;
            self.persist_serial_prefs();
        }
        match encode_command(text, self.line_ending, self.checksum_algo) {
            Ok(bytes) => {
                self.tx_bytes += bytes.len();
                let port = self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone());
                if self.is_connected.load(Ordering::Relaxed) {
                    if self.transport == SessionTransport::Serial {
                        if let Some(p) = port {
                            if let Err(e) = self.backend.serial.send(&p, &bytes) {
                                self.status_msg = Some(e.clone());
                                self.push_sys_log(format!("发送失败: {}", e));
                            }
                        }
                    } else {
                        let net_tx = self.net_tx_sender.lock().unwrap().clone();
                        if let Some(tx) = net_tx {
                            if let Err(e) = tx.send(bytes.clone()) {
                                self.push_sys_log(format!("网络流发送失败: {}", e));
                            }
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
                {
                    let mut logger = self.auto_logger.lock().unwrap();
                    if logger.is_active() {
                        logger.write_entry("TX", "TX", text.trim_end());
                    }
                }
                cx.notify();
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(format!("编码错误: {}", e));
                cx.notify();
            }
        }
    }

    pub fn send_raw_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.tx_bytes += bytes.len();
        if self.local_echo {
            self.tty_buffer.lock().unwrap().feed_bytes(bytes);
        }
        if self.is_connected.load(Ordering::Relaxed) {
            if self.transport == SessionTransport::Serial {
                if let Some(p) = self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone()) {
                    if let Err(e) = self.backend.serial.send(&p, bytes) {
                        self.status_msg = Some(e);
                    }
                }
            } else {
                let net_tx = self.net_tx_sender.lock().unwrap().clone();
                if let Some(tx) = net_tx {
                    let _ = tx.send(bytes.to_vec());
                }
            }
        }
        cx.notify();
    }

    fn handle_tty_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        if ctrl {
            match key {
                "c" => {
                    self.send_raw_bytes(&[0x03], cx);
                    return;
                }
                "d" => {
                    self.send_raw_bytes(&[0x04], cx);
                    return;
                }
                "z" => {
                    self.send_raw_bytes(&[0x1A], cx);
                    return;
                }
                "l" => {
                    self.tty_buffer.lock().unwrap().clear();
                    self.send_raw_bytes(&[0x0C], cx);
                    return;
                }
                _ => return,
            }
        }
        match key {
            "enter" => self.send_raw_bytes(b"\r", cx),
            "backspace" => self.send_raw_bytes(&[0x7F], cx),
            "tab" => self.send_raw_bytes(&[0x09], cx),
            "escape" => self.send_raw_bytes(&[0x1B], cx),
            "up" => self.send_raw_bytes(b"\x1b[A", cx),
            "down" => self.send_raw_bytes(b"\x1b[B", cx),
            "right" => self.send_raw_bytes(b"\x1b[C", cx),
            "left" => self.send_raw_bytes(b"\x1b[D", cx),
            "space" => self.send_raw_bytes(b" ", cx),
            _ => {
                if let Some(ref ch) = ev.keystroke.key_char {
                    if !ch.is_empty() {
                        self.send_raw_bytes(ch.as_bytes(), cx);
                    }
                } else if key.len() == 1 {
                    self.send_raw_bytes(key.as_bytes(), cx);
                }
            }
        }
    }

    fn render_tty_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let mono_font = theme.mono_font_family.clone();
        let id_base = self.tab_id * 100;
        let tty_bg: Hsla = rgb(0x0b1120).into();
        let tty_fg: Hsla = rgb(0xe2e8f0).into();
        let tty_border: Hsla = rgb(0x1e293b).into();
        let emerald: Hsla = rgb(0x22c55e).into();
        let lines_snapshot: Vec<String> = self.tty_buffer.lock().unwrap().lines.clone();
        let line_count = lines_snapshot.len();
        let local_echo = self.local_echo;

        v_flex()
            .flex_1()
            .size_full()
            .bg(tty_bg)
            .track_focus(&self.tty_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_tty_key_down(ev, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.tty_focus);
                    cx.notify();
                }),
            )
            // TTY quick status & control-key bar
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .bg(rgb(0x0f172a))
                    .border_b_1()
                    .border_color(tty_border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(emerald))
                            .child(div().text_size(px(10.5)).font_semibold().text_color(emerald).child("Linux TTY 实时交互终端 (点击此处直接键盘输入 · 支持 ANSI 彩色)"))
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Button::new(("tty-ctrlc", id_base)).xsmall().danger().label("Ctrl+C").on_click(cx.listener(|this, _, _, cx| {
                                this.send_raw_bytes(&[0x03], cx);
                            })))
                            .child(Button::new(("tty-tab", id_base)).xsmall().label("Tab").on_click(cx.listener(|this, _, _, cx| {
                                this.send_raw_bytes(&[0x09], cx);
                            })))
                            .child(Button::new(("tty-esc", id_base)).xsmall().ghost().label("Esc").on_click(cx.listener(|this, _, _, cx| {
                                this.send_raw_bytes(&[0x1B], cx);
                            })))
                            .child(Button::new(("tty-up", id_base)).xsmall().ghost().label("↑").on_click(cx.listener(|this, _, _, cx| {
                                this.send_raw_bytes(b"\x1b[A", cx);
                            })))
                            .child(Button::new(("tty-dn", id_base)).xsmall().ghost().label("↓").on_click(cx.listener(|this, _, _, cx| {
                                this.send_raw_bytes(b"\x1b[B", cx);
                            })))
                            .child({
                                let b = Button::new(("tty-echo", id_base)).xsmall().label(if local_echo { "回显:开" } else { "回显:关" }).on_click(cx.listener(|this, _, _, cx| {
                                    this.local_echo = !this.local_echo;
                                    cx.notify();
                                }));
                                if local_echo { b.primary() } else { b.ghost() }
                            })
                            .child(Button::new(("tty-copy", id_base)).xsmall().ghost().icon(IconName::Copy).label("复制屏幕").on_click(cx.listener(|this, _, _, cx| {
                                let text: String = this
                                    .tty_buffer
                                    .lock()
                                    .unwrap()
                                    .lines
                                    .iter()
                                    .map(|l| strip_ansi(l))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                this.backend.notify_success("已复制 TTY 终端屏幕纯文本");
                            })))
                            .child(Button::new(("tty-clr", id_base)).xsmall().ghost().label("清屏").on_click(cx.listener(|this, _, _, cx| {
                                this.tty_buffer.lock().unwrap().clear();
                                cx.notify();
                            }))),
                    ),
            )
            // Scrollable ANSI Color Terminal Screen
            .child(
                div()
                    .id(("tty-screen-scroll", id_base))
                    .flex_1()
                    .p_3()
                    .overflow_y_scroll()
                    .font_family(mono_font)
                    .text_xs()
                    .text_color(tty_fg)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .children(lines_snapshot.into_iter().enumerate().map(move |(idx, line)| {
                                let is_last = idx + 1 == line_count;
                                let spans = parse_ansi_spans(&line);
                                h_flex()
                                    .w_full()
                                    .min_h(px(16.))
                                    .items_center()
                                    .flex_wrap()
                                    .children(spans.into_iter().map(|sp| {
                                        let mut el = div().child(sp.text);
                                        if let Some(fg) = sp.fg {
                                            el = el.text_color(fg);
                                        }
                                        if let Some(bg_c) = sp.bg {
                                            el = el.bg(bg_c).px_0p5().rounded_xs();
                                        }
                                        if sp.bold {
                                            el = el.font_bold();
                                        }
                                        el
                                    }))
                                    .when(is_last, |this| {
                                        this.child(div().w(px(7.)).h(px(13.)).ml_0p5().bg(emerald.opacity(0.85)))
                                    })
                            })),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_log_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let emerald: Hsla = rgb(0x10b981).into();
        let mono_font = theme.mono_font_family.clone();
        let hex_mode = self.hex_mode;
        let show_timestamp = self.show_timestamp;

        let filter_raw = self.filter_input.read(cx).value().to_string();
        let compiled_re = if self.regex_filter && !filter_raw.is_empty() {
            Regex::new(&format!("(?i){}", filter_raw)).ok()
        } else {
            None
        };
        let use_regex = self.regex_filter;
        let logs_snapshot: Vec<Arc<LogEntry>> = if self.paused {
            self.frozen_logs
                .iter()
                .filter(|e| match_log_filter(&e.text, &filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        } else {
            self.logs
                .lock()
                .unwrap()
                .iter()
                .filter(|e| match_log_filter(&e.text, &filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        };
        let visible_count = logs_snapshot.len();
        if self.auto_scroll && !self.paused && visible_count > 0 && filter_raw.is_empty() {
            self.log_scroll_handle
                .scroll_to_item(visible_count - 1, ScrollStrategy::Bottom);
        }

        let backend_copy = self.backend.clone();
        let hl_rules = self.highlight_rules.clone();
        let active_match_idx = if !filter_raw.is_empty() && visible_count > 0 {
            Some(self.search_match_idx % visible_count)
        } else {
            None
        };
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
                        let hl_color = match_highlight_color(&entry.text, &hl_rules);
                        let is_search_focus = active_match_idx == Some(line_no);
                        let copy_text = if hex_mode && !entry.raw.is_empty() {
                            format_hex_bytes(&entry.raw)
                        } else {
                            strip_ansi(&entry.text)
                        };
                        let backend_row = backend_copy.clone();
                        let row = h_flex()
                            .id(("ser-log-row", line_no))
                            .w_full()
                            .px_2p5()
                            .py_0p5()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .font_family(mono_font.clone())
                            .when(is_search_focus, |this| {
                                this.bg(Hsla::from(rgb(0xf59e0b)).opacity(0.18))
                            })
                            .when(!is_search_focus, |this| {
                                if let Some(hc) = hl_color {
                                    this.bg(hc.opacity(0.08))
                                        .border_l_2()
                                        .border_color(hc)
                                } else {
                                    this
                                }
                            })
                            .hover(|s| s.bg(card_bg))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                backend_row.notify_info("已复制选中日志行到剪贴板");
                            })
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
                            });
                        if hex_mode && !entry.raw.is_empty() {
                            row.child(div().flex_1().whitespace_nowrap().overflow_hidden().child(format_hex_bytes(&entry.raw)))
                        } else {
                            let spans = parse_ansi_spans(&entry.text);
                            row.child(
                                h_flex()
                                    .flex_1()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .children(spans.into_iter().map(|sp| {
                                        let mut el = div().child(sp.text);
                                        if let Some(fg) = sp.fg {
                                            el = el.text_color(fg);
                                        } else if let Some(hc) = hl_color {
                                            el = el.text_color(hc);
                                        }
                                        if let Some(bg_c) = sp.bg {
                                            el = el.bg(bg_c).px_0p5().rounded_xs();
                                        }
                                        if sp.bold {
                                            el = el.font_bold();
                                        }
                                        el
                                    })),
                            )
                        }
                    })
                    .collect()
            },
        )
        .flex_1()
        .size_full()
        .track_scroll(self.log_scroll_handle.clone())
        .into_any_element()
    }

    #[inline(never)]
    fn export_logs_with_format(&self, fmt: &'static str, cx: &mut Context<Self>) {
        let entries: Vec<Arc<LogEntry>> = self.logs.lock().unwrap().iter().cloned().collect();
        let backend = self.backend.clone();
        let tab_id = self.tab_id;
        cx.spawn(async move |_this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    match fmt {
                        "csv" => {
                            let mut csv = String::from("index,direction,timestamp_ms,ascii,hex\n");
                            for (i, e) in entries.iter().enumerate() {
                                let clean = strip_ansi(e.text.trim_end()).replace('"', "\"\"");
                                let hex = if e.raw.is_empty() { String::new() } else { format_hex_bytes(&e.raw) };
                                csv.push_str(&format!("{},{},{},\"{}\",\"{}\"\n", i + 1, e.direction, e.timestamp_ms, clean, hex));
                            }
                            let p = rfd::FileDialog::new()
                                .add_filter("CSV Table", &["csv"])
                                .set_file_name(&format!("serial_session_{}.csv", tab_id))
                                .save_file()?;
                            Some((p.clone(), std::fs::write(&p, csv)))
                        }
                        "bin" => {
                            let mut raw = Vec::new();
                            for e in &entries {
                                if e.direction == "RX" && !e.raw.is_empty() {
                                    raw.extend_from_slice(&e.raw);
                                }
                            }
                            let p = rfd::FileDialog::new()
                                .add_filter("Raw Binary Stream", &["bin"])
                                .set_file_name(&format!("serial_rx_{}.bin", tab_id))
                                .save_file()?;
                            Some((p.clone(), std::fs::write(&p, raw)))
                        }
                        _ => {
                            let joined: String = entries
                                .iter()
                                .map(|e| format!("[{}][{}ms] {}", e.direction, e.timestamp_ms, strip_ansi(e.text.trim_end())))
                                .collect::<Vec<_>>()
                                .join("\n");
                            let p = rfd::FileDialog::new()
                                .add_filter("Log Text", &["txt", "log"])
                                .set_file_name(&format!("serial_session_{}.txt", tab_id))
                                .save_file()?;
                            Some((p.clone(), std::fs::write(&p, joined)))
                        }
                    }
                })
                .await;
            if let Some((path, res)) = saved {
                match res {
                    Ok(()) => backend.notify_success(format!("日志已导出 ({}) → {}", fmt.to_uppercase(), path.display())),
                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                }
            }
        })
        .detach();
    }

    pub fn inject_demo_rx(&mut self, cx: &mut Context<Self>) {
        let demo_bytes: Arc<[u8]> = Arc::from(
            format!(
                "\x1b[1;32m[INFO]\x1b[0m \x1b[36m[Tab#{}]\x1b[0m ING9188xx Boot OK | \x1b[33mVbat=3.31V\x1b[0m | roll:12.4, pitch:-3.2, yaw:0.8\r\n",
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
            self.disconnect_if_open();
            self.push_sys_log(format!("{} 会话已断开", self.transport.label()));
            cx.notify();
            return;
        }
        if self.transport != SessionTransport::Serial {
            let addr = self.net_addr_input.read(cx).value().trim().to_string();
            let addr = if addr.is_empty() {
                self.transport.default_endpoint().to_string()
            } else {
                addr
            };
            self.start_network_session(addr, cx);
            return;
        }
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("当前未检测到物理串口，可点击「仿真日志」体验实时多标签分屏与遥测波形");
            cx.notify();
            return;
        };
        let custom_baud = if self.baud_custom_mode {
            parse_custom_baud(&self.custom_baud_input.read(cx).value())
        } else {
            None
        };
        let baud = custom_baud.unwrap_or(BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1);
        let opts = SerialOpenOptions {
            baud_rate: baud,
            data_bits: self.data_bits,
            framing: self.framing,
            flow_control: self.flow_control,
            is_daplink: port.is_daplink,
        };
        match self.backend.serial.open_with_options(&port.port_name, opts) {
            Ok(()) => {
                *self.active_port_filter.lock().unwrap() = Some(port.port_name.clone());
                self.is_connected.store(true, Ordering::Relaxed);
                self.push_sys_log(format!(
                    "已连接 {} @ {} bps ({} / {} / 流控:{})",
                    port.port_name,
                    baud,
                    self.framing.label(),
                    self.data_bits.label(),
                    self.flow_control.label()
                ));
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(e);
            }
        }
        cx.notify();
    }

    fn start_network_session(&mut self, addr: String, cx: &mut Context<Self>) {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream, UdpSocket};

        let transport = self.transport;
        self.net_stop_flag.store(false, Ordering::Relaxed);
        let stop = Arc::clone(&self.net_stop_flag);
        let connected_flag = Arc::clone(&self.is_connected);
        let logs = Arc::clone(&self.logs);
        let rx_bytes = Arc::clone(&self.rx_bytes);
        let rx_dirty = Arc::clone(&self.rx_dirty);
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        *self.net_tx_sender.lock().unwrap() = Some(tx);

        let push_log = |logs_arc: &Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
                        dirty: &Arc<AtomicBool>,
                        dir: &'static str,
                        text: String,
                        raw: Vec<u8>| {
            let mut q = logs_arc.lock().unwrap();
            if q.len() >= MAX_LOG_LINES {
                q.pop_front();
            }
            q.push_back(Arc::new(LogEntry {
                direction: dir,
                text: text.into(),
                raw: Arc::from(raw.into_boxed_slice()),
                timestamp_ms: 0,
            }));
            dirty.store(true, Ordering::Release);
        };

        self.is_connected.store(true, Ordering::Relaxed);
        self.push_sys_log(format!("正在启动 {} -> {} ...", transport.label(), addr));
        cx.notify();

        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            match transport {
                SessionTransport::TcpClient | SessionTransport::Rtt => match TcpStream::connect(&addr) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        push_log(&logs, &rx_dirty, "SYS", format!("{} 已连接 {}", transport.label(), addr), Vec::new());
                        while !stop.load(Ordering::Relaxed) {
                            while let Ok(out) = rx.try_recv() {
                                let _ = stream.write_all(&out);
                            }
                            match stream.read(&mut buf) {
                                Ok(0) => {
                                    push_log(&logs, &rx_dirty, "SYS", "远端主动断开连接".into(), Vec::new());
                                    break;
                                }
                                Ok(n) => {
                                    rx_bytes.fetch_add(n, Ordering::Relaxed);
                                    let chunk = buf[..n].to_vec();
                                    let text = String::from_utf8_lossy(&chunk).trim_end_matches(['\r', '\n']).to_string();
                                    push_log(&logs, &rx_dirty, "RX", text, chunk);
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(e) => {
                                    push_log(&logs, &rx_dirty, "ERR", format!("TCP 读取错误: {}", e), Vec::new());
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        push_log(&logs, &rx_dirty, "ERR", format!("{} 连接 {} 失败: {}", transport.label(), addr, e), Vec::new());
                    }
                },
                SessionTransport::TcpServer => match TcpListener::bind(&addr) {
                    Ok(listener) => {
                        let _ = listener.set_nonblocking(true);
                        push_log(&logs, &rx_dirty, "SYS", format!("TCP Server 正在监听 {} ...", addr), Vec::new());
                        while !stop.load(Ordering::Relaxed) {
                            match listener.accept() {
                                Ok((mut stream, peer)) => {
                                    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                                    push_log(&logs, &rx_dirty, "SYS", format!("客户端已接入: {}", peer), Vec::new());
                                    while !stop.load(Ordering::Relaxed) {
                                        while let Ok(out) = rx.try_recv() {
                                            let _ = stream.write_all(&out);
                                        }
                                        match stream.read(&mut buf) {
                                            Ok(0) => {
                                                push_log(&logs, &rx_dirty, "SYS", format!("客户端 {} 断开", peer), Vec::new());
                                                break;
                                            }
                                            Ok(n) => {
                                                rx_bytes.fetch_add(n, Ordering::Relaxed);
                                                let chunk = buf[..n].to_vec();
                                                let text = String::from_utf8_lossy(&chunk).trim_end_matches(['\r', '\n']).to_string();
                                                push_log(&logs, &rx_dirty, "RX", text, chunk);
                                            }
                                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                                            Err(_) => break,
                                        }
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(60));
                                }
                                Err(e) => {
                                    push_log(&logs, &rx_dirty, "ERR", format!("监听异常: {}", e), Vec::new());
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        push_log(&logs, &rx_dirty, "ERR", format!("TCP Server 绑定 {} 失败: {}", addr, e), Vec::new());
                    }
                },
                SessionTransport::Udp => match UdpSocket::bind("0.0.0.0:0") {
                    Ok(sock) => {
                        let _ = sock.set_read_timeout(Some(Duration::from_millis(50)));
                        let _ = sock.connect(&addr);
                        push_log(&logs, &rx_dirty, "SYS", format!("UDP 目标已绑定 {}", addr), Vec::new());
                        while !stop.load(Ordering::Relaxed) {
                            while let Ok(out) = rx.try_recv() {
                                let _ = sock.send(&out);
                            }
                            match sock.recv(&mut buf) {
                                Ok(n) if n > 0 => {
                                    rx_bytes.fetch_add(n, Ordering::Relaxed);
                                    let chunk = buf[..n].to_vec();
                                    let text = String::from_utf8_lossy(&chunk).trim_end_matches(['\r', '\n']).to_string();
                                    push_log(&logs, &rx_dirty, "RX", text, chunk);
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(e) => {
                        push_log(&logs, &rx_dirty, "ERR", format!("UDP 初始化失败: {}", e), Vec::new());
                    }
                },
                SessionTransport::Serial => {}
            }
            connected_flag.store(false, Ordering::Relaxed);
            rx_dirty.store(true, Ordering::Release);
        });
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

    fn toggle_drawer(&mut self, target: RightDrawer, cx: &mut Context<Self>) {
        if self.drawer == target {
            self.drawer = RightDrawer::None;
        } else {
            self.drawer = target;
            if target != RightDrawer::None {
                self.last_drawer = target;
            }
        }
        cx.notify();
    }

    fn toggle_drawer_collapse(&mut self, cx: &mut Context<Self>) {
        if self.drawer == RightDrawer::None {
            self.drawer = if self.last_drawer == RightDrawer::None {
                RightDrawer::ControlPad
            } else {
                self.last_drawer
            };
        } else {
            self.last_drawer = self.drawer;
            self.drawer = RightDrawer::None;
        }
        cx.notify();
    }

    fn send_protocol_frame(&mut self, cx: &mut Context<Self>) {
        match encode_custom_protocol_frame(
            &self.proto_header,
            &self.proto_fields,
            self.proto_checksum,
            &self.proto_tail,
        ) {
            Ok(frame) => {
                let hex = format_hex_bytes(&frame);
                let prev_eol = self.line_ending;
                let prev_ck = self.checksum_algo;
                self.line_ending = LineEnding::Hex;
                self.checksum_algo = ChecksumAlgo::None;
                self.send_payload(&hex, cx);
                self.line_ending = prev_eol;
                self.checksum_algo = prev_ck;
            }
            Err(e) => {
                self.backend.notify_error(format!("自定义协议帧编码失败: {}", e));
            }
        }
    }

    fn render_control_pad_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let card_bg = theme.secondary;
        let id_base = self.tab_id * 100;
        let auto_send = self.widget_auto_send;
        let emerald: Hsla = rgb(0x10b981).into();
        let sky: Hsla = rgb(0x38bdf8).into();
        v_flex()
            .flex_shrink_0()
            .w(px(295.))
            .h_full()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_bold().text_color(emerald).child(loc_text(
                        "VOFA+ 控件发指令面板",
                        "VOFA+ 控件發指令面板",
                        "VOFA+ Control Widgets",
                    )))
                    .child({
                        let b = Button::new(("wgt-auto", id_base))
                            .xsmall()
                            .label(if auto_send { "修改即发:开" } else { "修改即发:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.widget_auto_send = !this.widget_auto_send;
                                cx.notify();
                            }));
                        if auto_send { b.primary() } else { b.ghost() }
                    }),
            )
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .child(Input::new(&self.widget_tpl_input).xsmall())
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Button::new(("wgt-add-sw", id_base)).xsmall().label("+开关").on_click(cx.listener(|this, _, window, cx| {
                                let tpl = this.widget_tpl_input.read(cx).value().trim().to_string();
                                let tpl = if tpl.is_empty() { format!("SW{}={{{{val}}}}", this.control_widgets.len() + 1) } else { tpl };
                                this.control_widgets.push(ControlWidget {
                                    name: format!("开关 #{}", this.control_widgets.len() + 1),
                                    kind: ControlWidgetKind::Switch,
                                    template: tpl,
                                    value: 0.0, min: 0.0, max: 1.0, step: 1.0, unit: String::new(),
                                });
                                this.widget_tpl_input.update(cx, |i, cx| i.set_value("", window, cx));
                                cx.notify();
                            })))
                            .child(Button::new(("wgt-add-sl", id_base)).xsmall().label("+滑块").on_click(cx.listener(|this, _, window, cx| {
                                let tpl = this.widget_tpl_input.read(cx).value().trim().to_string();
                                let tpl = if tpl.is_empty() { format!("VAL{}={{{{val}}}}", this.control_widgets.len() + 1) } else { tpl };
                                this.control_widgets.push(ControlWidget {
                                    name: format!("滑块 #{}", this.control_widgets.len() + 1),
                                    kind: ControlWidgetKind::Slider,
                                    template: tpl,
                                    value: 50.0, min: 0.0, max: 100.0, step: 10.0, unit: "%".into(),
                                });
                                this.widget_tpl_input.update(cx, |i, cx| i.set_value("", window, cx));
                                cx.notify();
                            })))
                            .child(Button::new(("wgt-add-bt", id_base)).xsmall().label("+按钮").on_click(cx.listener(|this, _, window, cx| {
                                let tpl = this.widget_tpl_input.read(cx).value().trim().to_string();
                                let tpl = if tpl.is_empty() { "AT+PING".into() } else { tpl };
                                this.control_widgets.push(ControlWidget {
                                    name: format!("按钮 #{}", this.control_widgets.len() + 1),
                                    kind: ControlWidgetKind::Button,
                                    template: tpl,
                                    value: 0.0, min: 0.0, max: 1.0, step: 1.0, unit: String::new(),
                                });
                                this.widget_tpl_input.update(cx, |i, cx| i.set_value("", window, cx));
                                cx.notify();
                            }))),
                    ),
            )
            .child(
                div()
                    .id(("wgt-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_2()
                            .children(self.control_widgets.iter().enumerate().map(|(i, w)| {
                                let cmd_preview = w.render_command();
                                let pct = if (w.max - w.min).abs() > 1e-6 {
                                    ((w.value - w.min) / (w.max - w.min)).clamp(0.0, 1.0) as f32
                                } else {
                                    0.0
                                };
                                v_flex()
                                    .p_2()
                                    .gap_1p5()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(border)
                                    .bg(theme.background)
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(div().text_xs().font_semibold().child(w.name.clone()))
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(div().font_family(theme.mono_font_family.clone()).text_size(px(10.)).text_color(sky).child(cmd_preview.clone()))
                                                    .child(Button::new(("wgt-del", id_base + i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                        if i < this.control_widgets.len() {
                                                            this.control_widgets.remove(i);
                                                            cx.notify();
                                                        }
                                                    }))),
                                            ),
                                    )
                                    .child(match w.kind {
                                        ControlWidgetKind::Switch => {
                                            let is_on = w.value != 0.0;
                                            let b = Button::new(("wgt-sw", id_base + i))
                                                .xsmall()
                                                .label(if is_on { "ON (1) · 点击关闭" } else { "OFF (0) · 点击开启" })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(w) = this.control_widgets.get_mut(i) {
                                                        w.value = if w.value != 0.0 { 0.0 } else { 1.0 };
                                                        let cmd = w.render_command();
                                                        if this.widget_auto_send {
                                                            this.send_payload(&cmd, cx);
                                                            return;
                                                        }
                                                    }
                                                    cx.notify();
                                                }));
                                            (if is_on { b.primary() } else { b }).into_any_element()
                                        }
                                        ControlWidgetKind::Button => Button::new(("wgt-btn", id_base + i))
                                            .xsmall()
                                            .primary()
                                            .label(format!("立即发送: {}", cmd_preview))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(w) = this.control_widgets.get(i) {
                                                    let cmd = w.render_command();
                                                    this.send_payload(&cmd, cx);
                                                }
                                            }))
                                            .into_any_element(),
                                        ControlWidgetKind::Slider | ControlWidgetKind::Number => v_flex()
                                            .gap_1()
                                            .when(w.kind == ControlWidgetKind::Slider, |this| {
                                                this.child(
                                                    div()
                                                        .w_full()
                                                        .h(px(6.))
                                                        .rounded_full()
                                                        .bg(border)
                                                        .overflow_hidden()
                                                        .child(div().h_full().w(relative(pct)).bg(emerald)),
                                                )
                                            })
                                            .child(
                                                h_flex()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(
                                                        h_flex()
                                                            .gap_1()
                                                            .child(Button::new(("wgt-dec", id_base + i)).xsmall().label("-").on_click(cx.listener(move |this, _, _, cx| {
                                                                if let Some(w) = this.control_widgets.get_mut(i) {
                                                                    w.value = (w.value - w.step).max(w.min);
                                                                    let cmd = w.render_command();
                                                                    if this.widget_auto_send {
                                                                        this.send_payload(&cmd, cx);
                                                                        return;
                                                                    }
                                                                }
                                                                cx.notify();
                                                            })))
                                                            .child(Button::new(("wgt-inc", id_base + i)).xsmall().label("+").on_click(cx.listener(move |this, _, _, cx| {
                                                                if let Some(w) = this.control_widgets.get_mut(i) {
                                                                    w.value = (w.value + w.step).min(w.max);
                                                                    let cmd = w.render_command();
                                                                    if this.widget_auto_send {
                                                                        this.send_payload(&cmd, cx);
                                                                        return;
                                                                    }
                                                                }
                                                                cx.notify();
                                                            }))),
                                                    )
                                                    .child(div().font_family(theme.mono_font_family.clone()).text_xs().font_bold().child(format!("{:.0}{}", w.value, w.unit)))
                                                    .child(Button::new(("wgt-snd", id_base + i)).xsmall().ghost().label("发").on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(w) = this.control_widgets.get(i) {
                                                            let cmd = w.render_command();
                                                            this.send_payload(&cmd, cx);
                                                        }
                                                    }))),
                                            )
                                            .into_any_element(),
                                    })
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_protocol_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let card_bg = theme.secondary;
        let id_base = self.tab_id * 100;
        let preview = encode_custom_protocol_frame(
            &self.proto_header,
            &self.proto_fields,
            self.proto_checksum,
            &self.proto_tail,
        )
        .map(|b| format_hex_bytes(&b))
        .unwrap_or_else(|e| format!("ERR: {}", e));
        let purple: Hsla = rgb(0xa855f7).into();
        v_flex()
            .flex_shrink_0()
            .w(px(295.))
            .h_full()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_bold().text_color(purple).child(loc_text(
                        "自定义二进制协议帧",
                        "自訂二進位協定幀",
                        "Custom Binary Protocol",
                    )))
                    .child({
                        let b = Button::new(("pr-auto", id_base))
                            .xsmall()
                            .label(if self.proto_auto_send { "联动发:开" } else { "联动发:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proto_auto_send = !this.proto_auto_send;
                                cx.notify();
                            }));
                        if self.proto_auto_send { b.primary() } else { b.ghost() }
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(Tag::secondary().xsmall().child(format!("头: {}", self.proto_header)))
                    .child(
                        Button::new(("pr-ck", id_base))
                            .xsmall()
                            .label(format!("校验: {}", self.proto_checksum.label()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proto_checksum = match this.proto_checksum {
                                    ChecksumAlgo::None => ChecksumAlgo::Sum8,
                                    ChecksumAlgo::Sum8 => ChecksumAlgo::Xor8,
                                    ChecksumAlgo::Xor8 => ChecksumAlgo::Crc16Modbus,
                                    _ => ChecksumAlgo::None,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("pr-tl", id_base))
                            .xsmall()
                            .ghost()
                            .label(if self.proto_tail.is_empty() { "尾: 无" } else { "尾: 0D 0A" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proto_tail = if this.proto_tail.is_empty() { "0D 0A".into() } else { String::new() };
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id(("pr-fields-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .children(self.proto_fields.iter().enumerate().map(|(i, f)| {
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
                                            .child(div().text_xs().font_semibold().child(format!("{} ({})", f.name, f.kind.label())))
                                            .child(div().font_family(theme.mono_font_family.clone()).text_size(px(10.5)).text_color(purple).child(format!("{:.0}", f.value))),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(Button::new(("prf-dec", id_base + i)).xsmall().label("-").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(fld) = this.proto_fields.get_mut(i) {
                                                    let step = match fld.kind { CustomProtoFieldKind::Bool => 1.0, CustomProtoFieldKind::U8 => 1.0, _ => 50.0 };
                                                    fld.value = if fld.kind == CustomProtoFieldKind::Bool { 0.0 } else { fld.value - step };
                                                }
                                                if this.proto_auto_send { this.send_protocol_frame(cx); } else { cx.notify(); }
                                            })))
                                            .child(Button::new(("prf-inc", id_base + i)).xsmall().label("+").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(fld) = this.proto_fields.get_mut(i) {
                                                    let step = match fld.kind { CustomProtoFieldKind::Bool => 1.0, CustomProtoFieldKind::U8 => 1.0, _ => 50.0 };
                                                    fld.value = if fld.kind == CustomProtoFieldKind::Bool { 1.0 } else { fld.value + step };
                                                }
                                                if this.proto_auto_send { this.send_protocol_frame(cx); } else { cx.notify(); }
                                            }))),
                                    )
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
                    .text_size(px(10.5))
                    .text_color(rgb(0x10b981))
                    .child(format!("HEX: {}", preview)),
            )
            .child(
                Button::new(("pr-send", id_base))
                    .small()
                    .primary()
                    .label("发送自定义协议帧")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send_protocol_frame(cx);
                    })),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;

        match self.drawer {
            RightDrawer::None => div().into_any_element(),
            RightDrawer::ControlPad => self.render_control_pad_drawer(cx),
            RightDrawer::Protocol => self.render_protocol_drawer(cx),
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
                let custom_list = self.custom_triggers.lock().unwrap().clone();
                v_flex()
                    .w(px(280.))
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_l_1()
                    .border_color(border)
                    .bg(card_bg)
                    .p_2p5()
                    .gap_2()
                    .child(div().text_xs().font_bold().text_color(rgb(0xf59e0b)).child(loc_text(
                        "智能触发器 (内置 + 自定义规则)",
                        "智慧觸發器 (內建 + 自訂規則)",
                        "Smart Triggers (Built-in + Custom)",
                    )))
                    // Custom rule creator
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(border)
                            .bg(theme.background)
                            .child(Input::new(&self.trig_kw_input).xsmall())
                            .child(Input::new(&self.trig_reply_input).xsmall())
                            .child(
                                Button::new(("trig-add", id_base))
                                    .xsmall()
                                    .primary()
                                    .label("+ 添加触发规则")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let kw = this.trig_kw_input.read(cx).value().trim().to_string();
                                        let reply = this.trig_reply_input.read(cx).value().trim().to_string();
                                        if kw.is_empty() {
                                            this.backend.notify_warn("请输入触发匹配关键词");
                                            return;
                                        }
                                        this.custom_triggers.lock().unwrap().push(CustomTriggerRule {
                                            keyword: kw.clone(),
                                            reply,
                                            enabled: true,
                                        });
                                        this.trig_kw_input.update(cx, |i, cx| i.set_value("", window, cx));
                                        this.trig_reply_input.update(cx, |i, cx| i.set_value("", window, cx));
                                        this.backend.notify_success(format!("已添加触发规则: {}", kw));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id(("trig-scroll", id_base))
                            .flex_1()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(
                                        v_flex()
                                            .id(("trig-1", id_base))
                                            .p_2()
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
                                            .child(div().text_size(px(10.5)).text_color(muted_fg).child("Contains(\"READY\") → 提示/回复 AT+START")),
                                    )
                                    .child(
                                        v_flex()
                                            .id(("trig-2", id_base))
                                            .p_2()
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
                                            .child(div().text_size(px(10.5)).text_color(muted_fg).child("Contains(\"ERR:\") → 高亮告警并标记")),
                                    )
                                    .children(custom_list.into_iter().enumerate().map(|(i, rule)| {
                                        let enabled = rule.enabled;
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .p_2()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(if enabled { Hsla::from(rgb(0x38bdf8)).opacity(0.6) } else { border })
                                            .bg(theme.background)
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(div().text_xs().font_semibold().child(format!("匹配: {}", rule.keyword)))
                                                    .child(div().text_size(px(10.5)).text_color(muted_fg).child(if rule.reply.is_empty() {
                                                        "仅日志标记".into()
                                                    } else {
                                                        format!("回复 → {}", rule.reply)
                                                    })),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .child(Button::new(("ctrig-tog", id_base + i)).xsmall().ghost().label(if enabled { "开" } else { "关" }).on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(r) = this.custom_triggers.lock().unwrap().get_mut(i) {
                                                            r.enabled = !r.enabled;
                                                        }
                                                        cx.notify();
                                                    })))
                                                    .child(Button::new(("ctrig-del", id_base + i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                        let mut list = this.custom_triggers.lock().unwrap();
                                                        if i < list.len() {
                                                            list.remove(i);
                                                        }
                                                        cx.notify();
                                                    }))),
                                            )
                                    })),
                            ),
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
                .flex_shrink_0()
                .overflow_hidden()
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
            RightDrawer::IngFlash => {
                let ing_chips = ["ING9188xx", "ING9168xx", "ING20xx"];
                let chip = ing_chips[self.ing_chip_idx % ing_chips.len()];
                v_flex()
                    .w(px(280.))
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_l_1()
                    .border_color(border)
                    .bg(card_bg)
                    .p_2p5()
                    .gap_2()
                    .child(div().text_xs().font_bold().text_color(rgb(0x10b981)).child(loc_text(
                        "INGChips 串口 ISP 烧录",
                        "INGChips 序列埠 ISP 燒錄",
                        "INGChips UART ISP Flasher",
                    )))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_xs().text_color(muted_fg).child("目标芯片:"))
                            .child(Button::new(("ing-chip", id_base)).xsmall().label(chip).on_click(cx.listener(|this, _, _, cx| {
                                this.ing_chip_idx = (this.ing_chip_idx + 1) % 3;
                                cx.notify();
                            }))),
                    )
                    .child(
                        div()
                            .p_2p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(border)
                            .bg(theme.background)
                            .text_xs()
                            .text_color(muted_fg)
                            .child(
                                self.ing_file_path
                                    .clone()
                                    .unwrap_or_else(|| "尚未选择 flash_download.ini 或 .bin 固件文件。烧录期间自动安全暂停串口监听，完成后自动恢复。".into()),
                            ),
                    )
                    .child(
                        Button::new(("ing-ini", id_base))
                            .small()
                            .label("选择 INI / BIN 固件")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let backend = this.backend.clone();
                                cx.spawn(async move |view, cx| {
                                    let picked = cx
                                        .background_executor()
                                        .spawn(async move {
                                            rfd::FileDialog::new()
                                                .add_filter("ING Flash Config / Bin", &["ini", "bin", "hex"])
                                                .pick_file()
                                        })
                                        .await;
                                    if let Some(p) = picked {
                                        let p_str = p.display().to_string();
                                        let _ = view.update(cx, |v, cx| {
                                            v.ing_file_path = Some(p_str.clone());
                                            v.push_sys_log(format!("[ING] 已载入烧录文件: {}", p_str));
                                            backend.notify_success("已选择 ING 烧录固件");
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new(("ing-flash-go", id_base))
                            .small()
                            .primary()
                            .label("执行 UART ISP 烧录")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(file_path) = this.ing_file_path.clone() else {
                                    this.backend.notify_warn("请先选择 flash_download.ini 或 .bin 文件");
                                    return;
                                };
                                let was_open = this.is_connected.load(Ordering::Relaxed);
                                let port_name = this
                                    .ports
                                    .get(this.selected_port_idx)
                                    .map(|p| p.port_name.clone())
                                    .unwrap_or_default();
                                if was_open {
                                    this.disconnect_if_open();
                                    this.push_sys_log(format!("[ING] 已安全暂停 {} 终端监听，准备进入 ISP 烧录...", port_name));
                                }
                                let backend = this.backend.clone();
                                let chip_s = chip.to_string();
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move {
                                            backend.daemon.call_tool(
                                                "flash_firmware",
                                                serde_json::json!({
                                                    "firmware_path": file_path,
                                                    "target": chip_s,
                                                    "port": port_name,
                                                    "mode": "ing_uart_isp"
                                                }),
                                            )
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        match res {
                                            Ok(val) => {
                                                v.push_sys_log(format!("[ING] 烧录完成: {}", val));
                                                v.backend.notify_success("ING UART ISP 烧录完成");
                                            }
                                            Err(e) => {
                                                v.push_sys_log(format!("[ING] 烧录返回: {}", e));
                                                v.backend.notify_warn(format!("ING 烧录提示: {}", e));
                                            }
                                        }
                                        if was_open {
                                            v.toggle_connection(cx);
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .into_any_element()
            }
        }
    }
    #[inline(never)]
    fn render_bottom_send_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let accent = theme.accent;
        let id_base = self.tab_id * 100;
        let quick_capsules = ["AT", "AT+VER", "AT+STAT?", "help", "ls", "ansi"];
        let ms_labels = ["100ms", "250ms", "500ms", "1s"];
        let ms = ms_labels[self.repeat_interval_idx % ms_labels.len()];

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
                            .hover(move |s| s.border_color(primary).bg(accent))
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
                                .bg(accent)
                                .border_1()
                                .border_color(border)
                                .text_size(px(10.))
                                .text_color(primary)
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
                    .child(
                        div()
                            .flex_1()
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "up" {
                                    this.step_cmd_history(true, window, cx);
                                } else if ev.keystroke.key == "down" {
                                    this.step_cmd_history(false, window, cx);
                                }
                            }))
                            .child(Input::new(&self.cmd_input).xsmall()),
                    )
                    .child(div().w(px(76.)).child(Select::new(&self.eol_select).xsmall()))
                    .child(div().w(px(108.)).child(Select::new(&self.crc_select).xsmall()))
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child({
                                let b = Button::new(("rep-tog", id_base))
                                    .xsmall()
                                    .label(if self.repeat_enabled {
                                        format!("定时({})", self.repeat_sent_count)
                                    } else {
                                        "定时发".into()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.repeat_enabled = !this.repeat_enabled;
                                        this.repeat_ticks = 0;
                                        cx.notify();
                                    }));
                                if self.repeat_enabled { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new(("rep-ms", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(ms)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.repeat_interval_idx = (this.repeat_interval_idx + 1) % 4;
                                        cx.notify();
                                    })),
                            ),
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
            )
            .into_any_element()
    }
    #[inline(never)]
    fn render_top_conn_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let border = theme.border;
        let id_base = self.tab_id * 100;
        let connected = self.is_connected.load(Ordering::Relaxed);
        let current_is_dap = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.is_daplink)
            .unwrap_or(false);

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
                    .when(self.transport == SessionTransport::Serial, |this| {
                        this.child(div().w(px(195.)).child(Select::new(&self.port_select).xsmall()))
                            .child(
                                Button::new(("port-ref", id_base))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Redo2)
                                    .on_click(cx.listener(|this, _, window, cx| this.refresh_ports(window, cx))),
                            )
                            .child(div().w(px(126.)).child(Select::new(&self.baud_select).xsmall()))
                            .when(self.baud_custom_mode, |this| {
                                this.child(div().w(px(96.)).child(Input::new(&self.custom_baud_input).xsmall()))
                            })
                            .child(div().w(px(68.)).child(Select::new(&self.framing_select).xsmall()))
                            .child(div().w(px(68.)).child(Select::new(&self.data_bits_select).xsmall()))
                            .child(div().w(px(90.)).child(Select::new(&self.flow_select).xsmall()))
                    })
                    .when(self.transport != SessionTransport::Serial, |this| {
                        this.child(
                            Button::new(("net-mode", id_base))
                                .xsmall()
                                .label(format!("协议: {}", self.transport.label()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.disconnect_if_open();
                                    this.transport = this.transport.next_net();
                                    let ep = this.transport.default_endpoint();
                                    this.net_addr_input.update(cx, |inp, cx| inp.set_value(ep, window, cx));
                                    cx.notify();
                                })),
                        )
                        .child(div().w(px(170.)).child(Input::new(&self.net_addr_input).xsmall()))
                    })
                    .child(if connected {
                        Button::new(("ser-tog", id_base))
                            .xsmall()
                            .danger()
                            .label(if self.transport == SessionTransport::Serial {
                                tr(self.locale, "disconnect")
                            } else {
                                "断开"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                    } else {
                        Button::new(("ser-tog", id_base))
                            .xsmall()
                            .primary()
                            .label(if self.transport == SessionTransport::Serial {
                                tr(self.locale, "connect")
                            } else {
                                "连接 / 监听"
                            })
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
                        let b = Button::new(("drw-ctl", id_base)).xsmall().label("控件").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::ControlPad, cx);
                        }));
                        if self.drawer == RightDrawer::ControlPad { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("drw-pro", id_base)).xsmall().label("协议").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::Protocol, cx);
                        }));
                        if self.drawer == RightDrawer::Protocol { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("drw-cmd", id_base)).xsmall().label("命令组").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::CommandGroup, cx);
                        }));
                        if self.drawer == RightDrawer::CommandGroup { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("drw-trg", id_base)).xsmall().label("触发器").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::Triggers, cx);
                        }));
                        if self.drawer == RightDrawer::Triggers { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("drw-mb", id_base)).xsmall().label("Modbus").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::Modbus, cx);
                        }));
                        if self.drawer == RightDrawer::Modbus { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("drw-ing", id_base)).xsmall().label("ING烧录").on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_drawer(RightDrawer::IngFlash, cx);
                        }));
                        if self.drawer == RightDrawer::IngFlash { b.primary() } else { b.ghost() }
                    }),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_filter_display_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let id_base = self.tab_id * 100;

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
                    .child(div().w(px(160.)).child(Input::new(&self.filter_input).xsmall()))
                    .child({
                        let b = Button::new(("re-flt", id_base))
                            .xsmall()
                            .label(if self.regex_filter { "正则:开" } else { "正则" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.regex_filter = !this.regex_filter;
                                this.search_match_idx = 0;
                                cx.notify();
                            }));
                        if self.regex_filter { b.primary() } else { b.ghost() }
                    })
                    .when(!self.filter_input.read(cx).value().is_empty(), |this| {
                        this.child(
                            Button::new(("flt-prev", id_base))
                                .xsmall()
                                .ghost()
                                .label("▲")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_match_idx = this.search_match_idx.saturating_sub(1);
                                    this.log_scroll_handle.scroll_to_item(this.search_match_idx, ScrollStrategy::Center);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("flt-next", id_base))
                                .xsmall()
                                .ghost()
                                .label("▼")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_match_idx = this.search_match_idx.saturating_add(1);
                                    this.log_scroll_handle.scroll_to_item(this.search_match_idx, ScrollStrategy::Center);
                                    cx.notify();
                                })),
                        )
                    })
                    .child({
                        let logging = self.auto_logger.lock().unwrap().is_active();
                        let kb = self.auto_logger.lock().unwrap().bytes_written() / 1024;
                        let b = Button::new(("autolog", id_base))
                            .xsmall()
                            .label(if logging {
                                format!("● 存盘({}KB)", kb)
                            } else {
                                "实时存盘".into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_log(cx)));
                        if logging { b.danger() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("miniwave", id_base))
                            .xsmall()
                            .label(if self.show_mini_wave { "同屏曲线:开" } else { "同屏曲线" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_mini_wave = !this.show_mini_wave;
                                cx.notify();
                            }));
                        if self.show_mini_wave { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("tty-tog", id_base))
                            .xsmall()
                            .label(if self.tty_mode { "TTY 终端" } else { "日志模式" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.tty_mode = !this.tty_mode;
                                if this.tty_mode {
                                    window.focus(&this.tty_focus);
                                }
                                cx.notify();
                            }));
                        if self.tty_mode { b.primary() } else { b }
                    })
                    .child({
                        let b = Button::new(("hex", id_base))
                            .xsmall()
                            .label(if self.hex_mode { "HEX" } else { "ASCII" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hex_mode = !this.hex_mode;
                                cx.notify();
                            }));
                        if self.hex_mode { b.primary() } else { b }
                    })
                    .child({
                        let b = Button::new(("pause", id_base))
                            .xsmall()
                            .label(if self.paused { "已冻结" } else { "冻结" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.paused = !this.paused;
                                if this.paused {
                                    this.frozen_logs = this.logs.lock().unwrap().iter().cloned().collect();
                                } else {
                                    this.frozen_logs.clear();
                                }
                                cx.notify();
                            }));
                        if self.paused { b.danger() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("reconn", id_base))
                            .xsmall()
                            .label(if self.auto_reconnect { "自动重连:开" } else { "自动重连:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.auto_reconnect = !this.auto_reconnect;
                                cx.notify();
                            }));
                        if self.auto_reconnect { b.primary() } else { b.ghost() }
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
                        Button::new(("send-file", id_base))
                            .xsmall()
                            .ghost()
                            .label("发文件")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let backend = this.backend.clone();
                                cx.spawn(async move |view, cx| {
                                    let picked = cx
                                        .background_executor()
                                        .spawn(async move {
                                            let p = rfd::FileDialog::new()
                                                .add_filter("Script / Binary", &["txt", "bin", "hex", "log", "at"])
                                                .pick_file()?;
                                            let data = std::fs::read(&p).ok()?;
                                            Some((p.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string(), data))
                                        })
                                        .await;
                                    if let Some((name, data)) = picked {
                                        let _ = view.update(cx, |v, cx| {
                                            let len = data.len();
                                            v.send_raw_bytes(&data, cx);
                                            v.push_sys_log(format!("已通过当前通道发送文件 `{}` ({} B)", name, len));
                                            backend.notify_success(format!("已发送文件 {} ({} B)", name, len));
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new(("copy", id_base))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .label("复制全部")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let joined: String = this
                                    .logs
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .map(|e| format!("[{}] {}", e.direction, strip_ansi(e.text.trim_end())))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                cx.write_to_clipboard(ClipboardItem::new_string(joined));
                                this.backend.notify_success("已复制当前会话全部日志到剪贴板 (点击单行可复制单条)");
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("export-txt", id_base))
                            .xsmall()
                            .ghost()
                            .label("TXT")
                            .on_click(cx.listener(|this, _, _, cx| this.export_logs_with_format("txt", cx))),
                    )
                    .child(
                        Button::new(("export-csv", id_base))
                            .xsmall()
                            .ghost()
                            .label("CSV")
                            .on_click(cx.listener(|this, _, _, cx| this.export_logs_with_format("csv", cx))),
                    )
                    .child(
                        Button::new(("export-bin", id_base))
                            .xsmall()
                            .ghost()
                            .label("BIN")
                            .on_click(cx.listener(|this, _, _, cx| this.export_logs_with_format("bin", cx))),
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
            )
            .into_any_element()
    }
}

impl Render for SerialSessionPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let id_base = self.tab_id * 100;

        v_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(bg)
            .child(self.render_top_conn_toolbar(cx))
            .child(self.render_filter_display_toolbar(cx))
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
                            .child(if self.tty_mode {
                                self.render_tty_view(cx)
                            } else {
                                self.render_log_view(cx)
                            })
                            .when(self.show_mini_wave, |this| {
                                this.child(self.render_mini_waveform_dock(cx))
                            })
                            // Bottom Quick Capsules + Command Input + Counters
                            .child(self.render_bottom_send_bar(cx)),
                    )
                    // Resizable + Collapsible Drawer Edge Handle (drag to resize, click to collapse/expand)
                    .child(
                        div()
                            .id(("drw-collapse-handle", id_base))
                            .w(px(16.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .border_l_1()
                            .border_color(border)
                            .bg(card_bg)
                            .hover(move |s| s.bg(primary.opacity(0.18)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, _cx| {
                                if this.drawer != RightDrawer::None {
                                    this.drawer_resizing = true;
                                    this.drawer_resize_start_x = f32::from(ev.position.x);
                                    this.drawer_resize_start_w = this.drawer_width_px;
                                }
                            }))
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                if this.drawer_resizing {
                                    let dx = this.drawer_resize_start_x - f32::from(ev.position.x);
                                    this.drawer_width_px = (this.drawer_resize_start_w + dx).clamp(220.0, 460.0);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                let moved = (this.drawer_resize_start_x - f32::from(ev.position.x)).abs();
                                this.drawer_resizing = false;
                                if moved < 4.0 {
                                    this.toggle_drawer_collapse(cx);
                                }
                            }))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_bold()
                                    .text_color(if self.drawer == RightDrawer::None { primary } else { muted_fg })
                                    .child(if self.drawer == RightDrawer::None { "◀" } else { "▶" }),
                            ),
                    )
                    .when(self.drawer != RightDrawer::None, |this| {
                        this.child(
                            div()
                                .w(px(self.drawer_width_px))
                                .flex_shrink_0()
                                .h_full()
                                .overflow_hidden()
                                .child(self.render_drawer(cx)),
                        )
                    }),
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
        self.add_tab_with_transport(SessionTransport::Serial, default_drawer, window, cx)
    }

    pub fn add_tab_with_transport(
        &mut self,
        transport: SessionTransport,
        default_drawer: RightDrawer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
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
                transport,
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

    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        self.locale = locale;
        for tab in &self.tabs {
            tab.pane.update(cx, |p, cx| {
                p.set_locale(locale);
                cx.notify();
            });
        }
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

    pub fn focus_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == self.active_tab_id).or_else(|| self.tabs.first()) {
            tab.pane.update(cx, |p, cx| p.focus_filter_input(window, cx));
        }
    }
}

#[cfg(test)]
mod serial_ux_tests {
    use super::*;
    use hil_desktop_core::config::default_highlight_rules;

    #[test]
    fn regex_and_plain_log_filters_match_accurately() {
        let re = Regex::new("(?i)err|fault").unwrap();
        assert!(match_log_filter("HardFault at 0x08001234", "err|fault", true, Some(&re)));
        assert!(!match_log_filter("BOOT OK", "err|fault", true, Some(&re)));
        assert!(match_log_filter("BLE Ready", "ready", false, None));
    }

    #[test]
    fn keyword_highlight_rules_tint_error_warn_ok_lines() {
        let rules = default_highlight_rules();
        assert!(match_highlight_color("[SYS] HardFault detected", &rules).is_some());
        assert!(match_highlight_color("WARN: voltage low", &rules).is_some());
        assert!(match_highlight_color("BOOT READY", &rules).is_some());
        assert!(match_highlight_color("plain telemetry 123", &rules).is_none());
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
                                    .label("串口")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab(RightDrawer::None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("add-tcp-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("+TCP/UDP")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab_with_transport(SessionTransport::TcpClient, RightDrawer::None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("add-rtt-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("+RTT")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab_with_transport(SessionTransport::Rtt, RightDrawer::None, window, cx);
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
