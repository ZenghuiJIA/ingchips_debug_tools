use crate::i18n::{loc_text, tr, Locale};
use crate::views::ansi::{parse_ansi_spans, parse_ansi_spans_themed, strip_ansi, TtyScreenBuffer};
use gpui::{
    canvas, div, point, prelude::*, px, relative, rgb, uniform_list, ClipboardItem, Context,
    Entity, FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, ScrollHandle, ScrollStrategy, SharedString, Subscription,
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
    event_bus::WaveformPointsEvent,
    modbus::{build_ascii_request, build_rtu_request, ModbusFunction},
    serial::{
        encode_command, encode_custom_protocol_frame, parse_telemetry_line, CustomProtoField,
        CustomProtoFieldKind, CustomProtocolRxSchema, DeviceKind, LineEnding, PortInfo,
        SerialFraming,
    },
    AppConfig, AutoLogger, BackendEvent, DesktopBackend, NetworkSessionConfig, NetworkSessionEvent,
    NetworkTransportKind, PersistedCommandGroup, PersistedCommandGroupItem, PersistedControlWidget,
    PersistedHighlightRule, PersistedTriggerRule, SerialDataBits, SerialFlowControl,
    SerialOpenOptions,
};
use regex::Regex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_LOG_LINES: usize = 20_000;
const MAX_SINGLE_LINE_BYTES: usize = 4096;
const RX_TIMEOUT_FRAME_MS: u64 = 30;
const MINI_WAVE_COLORS: [u32; 4] = [0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e];
const MINI_WAVE_POINTS: usize = 160;

/// Orthogonal Dimension 1: How raw incoming OS `read()` chunks are assembled into logical lines.
/// Completely decoupled from Word Wrap (UI rendering), Timestamp display, and ASCII/HEX encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RxFramingMode {
    /// Split logical lines ONLY on `\n` (handles `\r\n` and split `\r` + `\n`).
    /// Single-byte or fragmented OS read() chunks without `\n` stay on the SAME line.
    ByNewline = 0,
    /// Merge fragments arriving within 30ms into one frame; start a new line after >30ms silence.
    ByTimeout30ms = 1,
    /// Never split on `\n` or timeout (pure continuous stream; soft-capped at 4096B for safety).
    Continuous = 2,
}

impl RxFramingMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ByTimeout30ms,
            2 => Self::Continuous,
            _ => Self::ByNewline,
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s {
            "分帧: 超时30ms" => Self::ByTimeout30ms,
            "分帧: 连续流" => Self::Continuous,
            _ => Self::ByNewline,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ByNewline => "分帧: 按\\n",
            Self::ByTimeout30ms => "分帧: 超时30ms",
            Self::Continuous => "分帧: 连续流",
        }
    }
}

#[derive(Default)]
struct RxStreamState {
    open_raw: Vec<u8>,
    last_rx_ts_ms: u64,
}

fn decode_rx_line_text(raw: &[u8], enc: TextEncoding, strip_eol: bool) -> String {
    let slice = if strip_eol {
        let mut end = raw.len();
        if end > 0 && raw[end - 1] == b'\n' {
            end -= 1;
        }
        if end > 0 && raw[end - 1] == b'\r' {
            end -= 1;
        }
        &raw[..end]
    } else if raw.ends_with(b"\r") {
        // Hide trailing lone `\r` while open in case `\n` arrives in the very next chunk
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    enc.decode_bytes(slice)
}

fn close_open_rx_line(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    enc: TextEncoding,
) -> Option<(String, u64)> {
    if let Some(last) = logs.back_mut() {
        if last.direction == "RX" && !last.closed {
            let text = decode_rx_line_text(&state.open_raw, enc, true);
            let ts = last.timestamp_ms;
            let delta_ms = last.delta_ms;
            let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
            *last = Arc::new(LogEntry {
                direction: "RX",
                text: text.clone().into(),
                raw,
                timestamp_ms: ts,
                delta_ms,
                closed: true,
            });
            state.open_raw.clear();
            return Some((text, ts));
        }
    }
    state.open_raw.clear();
    None
}

/// Stream-assemble arbitrary OS read() byte chunks into logical `LogEntry` rows according to `mode`.
/// Returns newly completed `(text, timestamp_ms)` lines for trigger matching & AutoLogger persistence.
fn ingest_rx_bytes(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    mode: RxFramingMode,
    enc: TextEncoding,
    data: &[u8],
    ts_ms: u64,
    last_line_ts: &AtomicU64,
) -> Vec<(String, u64)> {
    let mut completed = Vec::new();
    if data.is_empty() {
        return completed;
    }

    let append_to_open_or_new =
        |logs: &mut VecDeque<Arc<LogEntry>>,
         state: &mut RxStreamState,
         chunk: &[u8],
         close_after: bool,
         ts: u64,
         completed: &mut Vec<(String, u64)>| {
            let has_open_rx = logs
                .back()
                .map(|e| e.direction == "RX" && !e.closed)
                .unwrap_or(false);

            if has_open_rx && state.open_raw.len() + chunk.len() > MAX_SINGLE_LINE_BYTES {
                if let Some(done) = close_open_rx_line(logs, state, enc) {
                    completed.push(done);
                }
            }

            let still_open = logs
                .back()
                .map(|e| e.direction == "RX" && !e.closed)
                .unwrap_or(false);

            if still_open {
                state.open_raw.extend_from_slice(chunk);
                let text = decode_rx_line_text(&state.open_raw, enc, close_after);
                let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
                if let Some(last) = logs.back_mut() {
                    let first_ts = last.timestamp_ms;
                    let first_delta = last.delta_ms;
                    *last = Arc::new(LogEntry {
                        direction: "RX",
                        text: text.clone().into(),
                        raw,
                        timestamp_ms: first_ts,
                        delta_ms: first_delta,
                        closed: close_after,
                    });
                    if close_after {
                        completed.push((text, first_ts));
                        state.open_raw.clear();
                    }
                }
            } else {
                state.open_raw.clear();
                state.open_raw.extend_from_slice(chunk);
                let prev_ts = last_line_ts.swap(ts, Ordering::Relaxed);
                let delta_ms = if prev_ts > 0 && ts >= prev_ts {
                    Some(ts - prev_ts)
                } else {
                    None
                };
                let text = decode_rx_line_text(&state.open_raw, enc, close_after);
                let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
                if logs.len() >= MAX_LOG_LINES {
                    logs.pop_front();
                }
                logs.push_back(Arc::new(LogEntry {
                    direction: "RX",
                    text: text.clone().into(),
                    raw,
                    timestamp_ms: ts,
                    delta_ms,
                    closed: close_after,
                }));
                if close_after {
                    completed.push((text, ts));
                    state.open_raw.clear();
                }
            }
        };

    match mode {
        RxFramingMode::ByNewline => {
            let mut cursor = 0usize;
            while cursor < data.len() {
                if let Some(rel_nl) = data[cursor..].iter().position(|&b| b == b'\n') {
                    let seg_end = cursor + rel_nl + 1;
                    append_to_open_or_new(
                        logs,
                        state,
                        &data[cursor..seg_end],
                        true,
                        ts_ms,
                        &mut completed,
                    );
                    cursor = seg_end;
                } else {
                    let mut rem = &data[cursor..];
                    while rem.len() > MAX_SINGLE_LINE_BYTES {
                        append_to_open_or_new(
                            logs,
                            state,
                            &rem[..MAX_SINGLE_LINE_BYTES],
                            true,
                            ts_ms,
                            &mut completed,
                        );
                        rem = &rem[MAX_SINGLE_LINE_BYTES..];
                    }
                    if !rem.is_empty() {
                        append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
                    }
                    break;
                }
            }
        }
        RxFramingMode::ByTimeout30ms => {
            if state.last_rx_ts_ms > 0
                && ts_ms.saturating_sub(state.last_rx_ts_ms) > RX_TIMEOUT_FRAME_MS
            {
                if let Some(done) = close_open_rx_line(logs, state, enc) {
                    completed.push(done);
                }
            }
            let mut rem = data;
            while rem.len() > MAX_SINGLE_LINE_BYTES {
                append_to_open_or_new(
                    logs,
                    state,
                    &rem[..MAX_SINGLE_LINE_BYTES],
                    true,
                    ts_ms,
                    &mut completed,
                );
                rem = &rem[MAX_SINGLE_LINE_BYTES..];
            }
            if !rem.is_empty() {
                append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
            }
        }
        RxFramingMode::Continuous => {
            let mut rem = data;
            while rem.len() > MAX_SINGLE_LINE_BYTES {
                append_to_open_or_new(
                    logs,
                    state,
                    &rem[..MAX_SINGLE_LINE_BYTES],
                    true,
                    ts_ms,
                    &mut completed,
                );
                rem = &rem[MAX_SINGLE_LINE_BYTES..];
            }
            if !rem.is_empty() {
                append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
            }
        }
    }

    state.last_rx_ts_ms = ts_ms;
    completed
}

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn format_hms_ms(ts_ms: u64) -> String {
    let day_ms = ts_ms % 86_400_000;
    let hours = day_ms / 3_600_000;
    let mins = (day_ms % 3_600_000) / 60_000;
    let secs = (day_ms % 60_000) / 1_000;
    let ms = day_ms % 1_000;
    format!("{:02}:{:02}:{:02}.{:03}", hours, mins, secs, ms)
}

#[derive(Clone)]
struct CompiledHighlightRule {
    keyword_lower: String,
    regex: Option<Regex>,
    color: Hsla,
}

fn compile_highlight_rules(rules: &[PersistedHighlightRule]) -> Vec<CompiledHighlightRule> {
    rules
        .iter()
        .filter(|r| r.enabled && !r.keyword.trim().is_empty())
        .map(|r| CompiledHighlightRule {
            keyword_lower: r.keyword.to_lowercase(),
            regex: if r.is_regex {
                Regex::new(&format!("(?i){}", r.keyword)).ok()
            } else {
                None
            },
            color: rgb(r.color_hex).into(),
        })
        .collect()
}

fn match_compiled_highlight_color(text: &str, rules: &[CompiledHighlightRule]) -> Option<Hsla> {
    let mut text_lower: Option<String> = None;
    for r in rules {
        let matched = if let Some(ref re) = r.regex {
            re.is_match(text)
        } else {
            let lower = text_lower.get_or_insert_with(|| text.to_lowercase());
            lower.contains(&r.keyword_lower)
        };
        if matched {
            return Some(r.color);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileSendMode {
    RawPaced,
    XmodemCrc,
    Ymodem1k,
}

impl FileSendMode {
    fn label(self) -> &'static str {
        match self {
            Self::RawPaced => "RAW 流",
            Self::XmodemCrc => "XMODEM-CRC",
            Self::Ymodem1k => "YMODEM-1K",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::RawPaced => Self::XmodemCrc,
            Self::XmodemCrc => Self::Ymodem1k,
            Self::Ymodem1k => Self::RawPaced,
        }
    }
}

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
#[cfg(test)]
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
            Self::Udp => "0.0.0.0:9001",
            Self::Rtt => "native",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8 = 0,
    Gbk = 1,
    Latin1 = 2,
}

impl TextEncoding {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Gbk,
            2 => Self::Latin1,
            _ => Self::Utf8,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gbk => "GBK",
            Self::Latin1 => "Latin-1",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Utf8 => Self::Gbk,
            Self::Gbk => Self::Latin1,
            Self::Latin1 => Self::Utf8,
        }
    }

    pub fn decode_bytes(self, data: &[u8]) -> String {
        match self {
            Self::Utf8 => String::from_utf8_lossy(data).into_owned(),
            Self::Gbk => encoding_rs::GBK.decode(data).0.into_owned(),
            Self::Latin1 => data.iter().map(|&b| char::from(b)).collect(),
        }
    }
}

/// Split `text` into `(segment, is_match)` pieces for inline search highlighting.
fn split_search_highlights(text: &str, query: &str, regex_opt: Option<&Regex>) -> Vec<(String, bool)> {
    if query.is_empty() || text.is_empty() {
        return vec![(text.to_string(), false)];
    }
    if let Some(re) = regex_opt {
        let mut out = Vec::new();
        let mut last = 0usize;
        for m in re.find_iter(text) {
            if m.start() == m.end() {
                continue;
            }
            if m.start() > last {
                out.push((text[last..m.start()].to_string(), false));
            }
            out.push((text[m.start()..m.end()].to_string(), true));
            last = m.end();
        }
        if last < text.len() {
            out.push((text[last..].to_string(), false));
        }
        if out.is_empty() {
            out.push((text.to_string(), false));
        }
        return out;
    }
    // Case-insensitive substring match using ASCII/Unicode-safe char boundaries
    let q_lower = query.to_lowercase();
    let t_lower = text.to_lowercase();
    if t_lower.len() != text.len() {
        // Fallback when case-folding changes UTF-8 byte lengths
        return vec![(text.to_string(), t_lower.contains(&q_lower))];
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = t_lower[pos..].find(&q_lower) {
        let start = pos + rel;
        let end = start + q_lower.len();
        if start > pos {
            out.push((text[pos..start].to_string(), false));
        }
        out.push((text[start..end].to_string(), true));
        pos = end;
        if pos >= text.len() {
            break;
        }
    }
    if pos < text.len() {
        out.push((text[pos..].to_string(), false));
    }
    if out.is_empty() {
        out.push((text.to_string(), false));
    }
    out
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
    pub delta_ms: Option<u64>,
    pub closed: bool,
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
    udp_target_input: Entity<InputState>,
    rtt_use_tcp: bool,
    rtt_ram_start_input: Entity<InputState>,
    rtt_ram_size_input: Entity<InputState>,
    target_tcp_peer: Option<String>,
    net_session_id: Arc<Mutex<Option<u64>>>,
    net_peer_count: Arc<AtomicUsize>,
    rtt_stop_flag: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    net_tx_sender: Arc<Mutex<Option<std::sync::mpsc::SyncSender<Vec<u8>>>>>,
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
    compiled_highlights: Vec<CompiledHighlightRule>,
    selected_range: Option<(usize, usize)>,
    context_menu_row: Option<usize>,
    word_wrap: bool,
    wrap_scroll_handle: ScrollHandle,
    rx_framing_mode: Arc<AtomicU8>,
    rx_framing_select: Entity<SelectState<Vec<String>>>,
    rx_stream_state: Arc<Mutex<RxStreamState>>,
    text_encoding: Arc<AtomicU8>,
    log_focus: FocusHandle,
    cached_filter_key: Mutex<(usize, String, bool, bool)>,
    cached_filtered_logs: Mutex<Arc<Vec<Arc<LogEntry>>>>,
    last_regex_err: Mutex<Option<String>>,
    file_send_mode: FileSendMode,
    file_transfer_cancel: Option<Arc<AtomicBool>>,
    file_transfer_status: Option<String>,
    file_transfer_progress: Arc<Mutex<Option<String>>>,
    ing_flashing: bool,
    port_refreshing: bool,
    connecting_in_flight: bool,
    clear_on_open: bool,
    proto_rx_decode: bool,
    log_seq: Arc<AtomicUsize>,
    last_scrolled_seq: AtomicUsize,
    last_rx_ts: Arc<AtomicU64>,
    last_rate_check: Mutex<(Instant, usize, usize, f32, f32)>,
    reconnecting_in_flight: Arc<AtomicBool>,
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
    tty_scroll_handle: UniformListScrollHandle,
    last_tty_lines: AtomicUsize,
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
    proto_header_input: Entity<InputState>,
    proto_new_field_input: Entity<InputState>,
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
        if let Some(sid) = self.net_session_id.lock().unwrap().take() {
            self.backend.network.stop_session(sid);
        }
        if let Some(flag) = self.rtt_stop_flag.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
        *self.net_tx_sender.lock().unwrap() = None;
        self.auto_logger.lock().unwrap().stop();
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
                .placeholder("host:port (或 native:0x20000000:65536)")
        });
        let udp_target_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("远端目标 host:port (留空=监听回复)")
        });
        let rtt_ram_start_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0x20000000")
                .placeholder("SRAM起始(0x20000000)")
        });
        let rtt_ram_size_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("65536")
                .placeholder("扫描字节(65536)")
        });
        let proto_header_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("AA 55")
                .placeholder("帧头 HEX (如 AA 55)")
        });
        let proto_new_field_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("新字段名 (如 TEMP)")
        });
        let text_encoding = Arc::new(AtomicU8::new(TextEncoding::Utf8 as u8));
        let text_encoding_ref = Arc::clone(&text_encoding);
        let net_session_id = Arc::new(Mutex::new(None));
        let net_peer_count = Arc::new(AtomicUsize::new(0));
        let rtt_stop_flag = Arc::new(Mutex::new(None));
        let net_tx_sender = Arc::new(Mutex::new(None));
        let custom_baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("如 74880 或 3M"));
        let trig_kw_input = cx.new(|cx| InputState::new(window, cx).placeholder("匹配关键词 (如 OK)"));
        let trig_reply_input = cx.new(|cx| InputState::new(window, cx).placeholder("自动回复 (可选)"));
        let widget_tpl_input = cx.new(|cx| InputState::new(window, cx).placeholder("模板 (如 SERVO={{val}})"));
        let custom_triggers: Arc<Mutex<Vec<CustomTriggerRule>>> = Arc::new(Mutex::new(Vec::new()));
        let loaded_cfg_init = AppConfig::load();
        if !loaded_cfg_init.custom_triggers.is_empty() {
            let mut g = custom_triggers.lock().unwrap();
            for tr_cfg in &loaded_cfg_init.custom_triggers {
                g.push(CustomTriggerRule {
                    keyword: tr_cfg.keyword.clone(),
                    reply: tr_cfg.reply.clone(),
                    enabled: tr_cfg.enabled,
                });
            }
        }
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

        let rx_framing_mode = Arc::new(AtomicU8::new(RxFramingMode::ByNewline as u8));
        let rx_framing_select = cx.new(|cx| {
            SelectState::new(
                vec![
                    RxFramingMode::ByNewline.label().into(),
                    RxFramingMode::ByTimeout30ms.label().into(),
                    RxFramingMode::Continuous.label().into(),
                ],
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let rx_stream_state = Arc::new(Mutex::new(RxStreamState::default()));

        logs.lock().unwrap().push_back(Arc::new(LogEntry {
            direction: "SYS",
            text: format!(
                "会话 #{} 就绪 — 流式分行 / 自动换行 / 时间戳 / ASCII·HEX 已完全解耦",
                tab_id
            )
            .into(),
            raw: Arc::from(&[][..]),
            timestamp_ms: 0,
            delta_ms: None,
            closed: true,
        }));

        let rx_bytes = Arc::new(AtomicUsize::new(0));
        let rx_dirty = Arc::new(AtomicBool::new(false));
        let trigger_1_enabled = Arc::new(AtomicBool::new(false));
        let trigger_2_enabled = Arc::new(AtomicBool::new(true));
        let tty_buffer = Arc::new(Mutex::new(TtyScreenBuffer::new(1000)));
        let tty_focus = cx.focus_handle();
        let reconnect_pending = Arc::new(AtomicBool::new(false));
        let reconnecting_in_flight = Arc::new(AtomicBool::new(false));
        let log_seq = Arc::new(AtomicUsize::new(0));
        let last_rx_ts = Arc::new(AtomicU64::new(0));

        let logs_ref = Arc::clone(&logs);
        let tty_ref = Arc::clone(&tty_buffer);
        let reconn_ref = Arc::clone(&reconnect_pending);
        let conn_ref = Arc::clone(&is_connected);
        let rx_bytes_ref = Arc::clone(&rx_bytes);
        let rx_dirty_ref = Arc::clone(&rx_dirty);
        let log_seq_ref = Arc::clone(&log_seq);
        let last_rx_ts_ref = Arc::clone(&last_rx_ts);
        let port_filter_ref = Arc::clone(&active_port_filter);
        let trig1_ref = Arc::clone(&trigger_1_enabled);
        let trig2_ref = Arc::clone(&trigger_2_enabled);
        let custom_trigs_ref = Arc::clone(&custom_triggers);
        let backend_trig = backend.clone();
        let auto_logger = Arc::new(Mutex::new(AutoLogger::new()));
        let auto_logger_ref = Arc::clone(&auto_logger);
        let rx_framing_ref = Arc::clone(&rx_framing_mode);
        let rx_state_ref = Arc::clone(&rx_stream_state);
        let mini_wave: Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>> = Arc::new(Mutex::new(Vec::new()));
        let mini_wave_ref = Arc::clone(&mini_wave);
        let sim_port_tag = format!("SIM{}", tab_id);

        let sub_id = backend.events.subscribe(move |ev| {
            match ev {
                BackendEvent::WaveformPoints(wp) => {
                    let target_port = port_filter_ref.lock().unwrap().clone();
                    let matches_wave = wp.port == sim_port_tag
                        || wp.port == "SIM"
                        || target_port.as_deref() == Some(wp.port.as_str());
                    if !matches_wave {
                        return;
                    }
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
                    // Cap single-chunk TTY feed to prevent UI layout stall under binary floods
                    let tty_slice = if rx.data.len() > 4096 { &rx.data[..4096] } else { &rx.data };
                    tty_ref.lock().unwrap().feed_bytes(tty_slice);
                    let enc = TextEncoding::from_u8(text_encoding_ref.load(Ordering::Relaxed));
                    let mode = RxFramingMode::from_u8(rx_framing_ref.load(Ordering::Relaxed));

                    let mut q = logs_ref.lock().unwrap();
                    let completed_lines = {
                        let mut st = rx_state_ref.lock().unwrap();
                        ingest_rx_bytes(
                            &mut q,
                            &mut st,
                            mode,
                            enc,
                            &rx.data,
                            rx.timestamp_ms,
                            &last_rx_ts_ref,
                        )
                    };
                    // Increment log_seq on every RX update (including in-place append) so filter cache refreshes immediately
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);

                    let mut auto_sends: Vec<(String, Vec<u8>)> = Vec::new();
                    for (line_text, line_ts) in completed_lines {
                        // Pass full completed logical line to AutoLogger
                        {
                            let mut logger = auto_logger_ref.lock().unwrap();
                            if logger.is_active() {
                                logger.write_entry(
                                    &format_hms_ms(line_ts),
                                    "RX",
                                    line_text.trim_end(),
                                );
                            }
                        }
                        if trig1_ref.load(Ordering::Relaxed) && line_text.contains("READY") {
                            q.push_back(Arc::new(LogEntry {
                                direction: "SYS",
                                text: "[Trigger #1] 命中 READY → 自动回复 AT+START".into(),
                                raw: Arc::from(&[][..]),
                                timestamp_ms: line_ts,
                                delta_ms: None,
                                closed: true,
                            }));
                            if let Some(ref p) = target_port {
                                auto_sends.push((p.clone(), b"AT+START\r\n".to_vec()));
                            }
                        }
                        if trig2_ref.load(Ordering::Relaxed) && line_text.contains("ERR:") {
                            q.push_back(Arc::new(LogEntry {
                                direction: "ERR",
                                text: format!("[Trigger #2] 捕获异常帧: {}", line_text.trim()).into(),
                                raw: Arc::from(&[][..]),
                                timestamp_ms: line_ts,
                                delta_ms: None,
                                closed: true,
                            }));
                        }
                        let matched_replies: Vec<(String, String)> = {
                            let rules = custom_trigs_ref.lock().unwrap();
                            rules
                                .iter()
                                .filter(|r| r.enabled && !r.keyword.is_empty() && line_text.contains(&r.keyword))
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
                                timestamp_ms: line_ts,
                                delta_ms: None,
                                closed: true,
                            }));
                            if !reply.is_empty() {
                                if let Some(ref p) = target_port {
                                    let mut bytes = reply.into_bytes();
                                    bytes.extend_from_slice(b"\r\n");
                                    auto_sends.push((p.clone(), bytes));
                                }
                            }
                        }
                    }
                    drop(q);
                    if !auto_sends.is_empty() {
                        let ser = backend_trig.serial.clone();
                        std::thread::spawn(move || {
                            for (p, bytes) in auto_sends {
                                let _ = ser.send(&p, &bytes);
                            }
                        });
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
                        // Decay stale RX/TX throughput readout back to 0 B/s when idle > 1.0s
                        if let Ok(rg) = view.last_rate_check.lock() {
                            if rg.0.elapsed() >= Duration::from_millis(1000) && (rg.3 > 0.0 || rg.4 > 0.0) {
                                need_notify = true;
                            }
                        }
                        if view.file_transfer_cancel.is_some() {
                            let latest_prog = view.file_transfer_progress.lock().unwrap().clone();
                            if latest_prog.is_some() && latest_prog != view.file_transfer_status {
                                view.file_transfer_status = latest_prog;
                                need_notify = true;
                            }
                        }
                        if view.repeat_enabled {
                            if !view.is_connected.load(Ordering::Relaxed) {
                                view.repeat_enabled = false;
                                view.repeat_ticks = 0;
                                view.push_sys_log("连接已断开，已自动停止定时循环发送");
                                need_notify = true;
                            } else {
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
                        }
                        if view.auto_reconnect
                            && view.transport == SessionTransport::Serial
                            && !view.is_connected.load(Ordering::Relaxed)
                            && view.reconnect_pending.load(Ordering::Acquire)
                            && !view.reconnecting_in_flight.load(Ordering::Acquire)
                        {
                            view.reconnect_ticks += 1;
                            if view.reconnect_ticks >= 20 {
                                view.reconnect_ticks = 0;
                                let target_port = view.active_port_filter.lock().unwrap().clone();
                                if let Some(tp) = target_port {
                                    view.reconnecting_in_flight.store(true, Ordering::Release);
                                    let serial = view.backend.serial.clone();
                                    let inflight = Arc::clone(&view.reconnecting_in_flight);
                                    let baud = if view.baud_custom_mode {
                                        parse_custom_baud(&view.custom_baud_input.read(cx).value())
                                    } else {
                                        None
                                    }
                                    .unwrap_or(BAUD_PRESETS[view.baud_idx % BAUD_PRESETS.len()].1);
                                    let data_bits = view.data_bits;
                                    let framing = view.framing;
                                    let flow_control = view.flow_control;
                                    cx.spawn(async move |pane, cx| {
                                        let res = cx
                                            .background_executor()
                                            .spawn(async move {
                                                let refreshed = serial.list_ports();
                                                if let Some(pos) = refreshed.iter().position(|p| p.port_name == tp) {
                                                    let is_dap = refreshed[pos].is_daplink;
                                                    let opts = SerialOpenOptions {
                                                        baud_rate: baud,
                                                        data_bits,
                                                        framing,
                                                        flow_control,
                                                        is_daplink: is_dap,
                                                    };
                                                    let open_res = serial.open_with_options(&tp, opts);
                                                    Some((refreshed, pos, tp, open_res))
                                                } else {
                                                    None
                                                }
                                            })
                                            .await;
                                        inflight.store(false, Ordering::Release);
                                        if let Some((refreshed, pos, tp, open_res)) = res {
                                            let _ = pane.update(cx, |v, cx| {
                                                let still_same_target = v.transport == SessionTransport::Serial
                                                    && v.active_port_filter.lock().unwrap().as_deref() == Some(tp.as_str());
                                                if !still_same_target {
                                                    if open_res.is_ok() {
                                                        v.backend.serial.close(&tp);
                                                    }
                                                    return;
                                                }
                                                v.ports = refreshed;
                                                v.selected_port_idx = pos;
                                                match open_res {
                                                    Ok(()) => {
                                                        v.reconnect_pending.store(false, Ordering::Release);
                                                        v.is_connected.store(true, Ordering::Relaxed);
                                                        if v.dtr {
                                                            let _ = v.backend.serial.set_dtr(&tp, true);
                                                        }
                                                        if v.rts {
                                                            let _ = v.backend.serial.set_rts(&tp, true);
                                                        }
                                                        v.push_sys_log(format!("串口 {} 已自动重连", tp));
                                                        v.backend.notify_success(format!("串口 {} 已自动重连", tp));
                                                    }
                                                    Err(e) => {
                                                        v.status_msg = Some(e);
                                                    }
                                                }
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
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
        let rx_framing_sub = cx.subscribe_in(&rx_framing_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                let mode = RxFramingMode::from_label(chosen);
                this.rx_framing_mode.store(mode as u8, Ordering::Relaxed);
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
            udp_target_input,
            rtt_use_tcp: false,
            rtt_ram_start_input,
            rtt_ram_size_input,
            target_tcp_peer: None,
            net_session_id,
            net_peer_count,
            rtt_stop_flag,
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
            compiled_highlights: compile_highlight_rules(&app_cfg.highlight_rules),
            selected_range: None,
            context_menu_row: None,
            word_wrap: false,
            wrap_scroll_handle: ScrollHandle::new(),
            rx_framing_mode,
            rx_framing_select,
            rx_stream_state,
            text_encoding,
            log_focus: cx.focus_handle(),
            cached_filter_key: Mutex::new((usize::MAX, String::new(), false, false)),
            cached_filtered_logs: Mutex::new(Arc::new(Vec::new())),
            last_regex_err: Mutex::new(None),
            file_send_mode: FileSendMode::RawPaced,
            file_transfer_cancel: None,
            file_transfer_status: None,
            file_transfer_progress: Arc::new(Mutex::new(None)),
            ing_flashing: false,
            port_refreshing: false,
            connecting_in_flight: false,
            clear_on_open: app_cfg.serial_clear_on_open,
            proto_rx_decode: app_cfg.custom_protocol_rx_decode,
            log_seq,
            last_scrolled_seq: AtomicUsize::new(0),
            last_rx_ts,
            last_rate_check: Mutex::new((Instant::now(), 0, 0, 0.0, 0.0)),
            reconnecting_in_flight,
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
            tty_scroll_handle: UniformListScrollHandle::new(),
            last_tty_lines: AtomicUsize::new(0),
            show_timestamp: true,
            auto_scroll: true,
            keep_input: !app_cfg.serial_shell_send_mode,
            line_ending: LineEnding::Crlf,
            checksum_algo: ChecksumAlgo::None,
            drawer: default_drawer,
            last_drawer: if default_drawer == RightDrawer::None {
                RightDrawer::ControlPad
            } else {
                default_drawer
            },
            control_widgets: if !app_cfg.custom_widgets.is_empty() {
                app_cfg
                    .custom_widgets
                    .iter()
                    .map(|w| ControlWidget {
                        name: w.name.clone(),
                        kind: match w.kind.as_str() {
                            "Toggle" | "Switch" => ControlWidgetKind::Switch,
                            "Slider" => ControlWidgetKind::Slider,
                            "Number" => ControlWidgetKind::Number,
                            _ => ControlWidgetKind::Button,
                        },
                        template: w.template.clone(),
                        value: w.value,
                        min: w.min,
                        max: w.max,
                        step: w.step,
                        unit: String::new(),
                    })
                    .collect()
            } else {
                vec![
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
                ]
            },
            widget_auto_send: true,
            widget_tpl_input,
            proto_header: "AA 55".into(),
            proto_header_input,
            proto_new_field_input,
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
            custom_presets: if let Some(grp) = app_cfg.command_groups.first().filter(|g| !g.items.is_empty()) {
                grp.items
                    .iter()
                    .map(|it| {
                        let mode_static: &'static str = if it.mode.eq_ignore_ascii_case("HEX") { "HEX" } else { "ASCII" };
                        (it.name.clone(), it.payload.clone(), mode_static)
                    })
                    .collect()
            } else {
                vec![
                    ("查询固件版本".into(), "AT+VER".into(), "ASCII"),
                    ("系统运行状态".into(), "AT+STAT?".into(), "ASCII"),
                    ("查看 CLI 帮助".into(), "help".into(), "ASCII"),
                    ("软复位重启".into(), "reboot".into(), "ASCII"),
                    ("IMU 二进制请求".into(), "AA 55 01 00".into(), "HEX"),
                ]
            },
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
                rx_framing_sub,
                eol_sub,
                crc_sub,
            ],
        }
    }

    fn persist_serial_prefs(&self) {
        if cfg!(test) {
            return;
        }
        let baud = BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1;
        let framing = self.framing.label().to_string();
        let data_bits = self.data_bits.as_u8();
        let flow = self.flow_control.label().to_string();
        let history = self.cmd_history.clone();
        let clear_on_open = self.clear_on_open;
        let shell_mode = !self.keep_input;
        let rx_decode = self.proto_rx_decode;
        let presets: Vec<PersistedCommandGroup> = vec![PersistedCommandGroup {
            name: "Default".into(),
            items: self
                .custom_presets
                .iter()
                .map(|(n, c, m)| PersistedCommandGroupItem {
                    name: n.clone(),
                    payload: c.clone(),
                    mode: (*m).to_string(),
                    delay_ms: 0,
                })
                .collect(),
        }];
        let triggers_persisted: Vec<PersistedTriggerRule> = self
            .custom_triggers
            .lock()
            .unwrap()
            .iter()
            .map(|t| PersistedTriggerRule {
                keyword: t.keyword.clone(),
                reply: t.reply.clone(),
                sound_beep: false,
                enabled: t.enabled,
            })
            .collect();
        let widgets_persisted: Vec<PersistedControlWidget> = self
            .control_widgets
            .iter()
            .enumerate()
            .map(|(i, w)| PersistedControlWidget {
                id: (i + 1) as u64,
                name: w.name.clone(),
                kind: match w.kind {
                    ControlWidgetKind::Switch => "Toggle".into(),
                    ControlWidgetKind::Slider => "Slider".into(),
                    ControlWidgetKind::Number => "Number".into(),
                    ControlWidgetKind::Button => "Button".into(),
                },
                template: w.template.clone(),
                value: w.value,
                min: w.min,
                max: w.max,
                step: w.step,
                toggle_on: "1".into(),
                toggle_off: "0".into(),
                send_hex: false,
            })
            .collect();
        std::thread::spawn(move || {
            let _ = AppConfig::update(|cfg| {
                cfg.serial_default_baud = baud;
                cfg.serial_default_framing = framing;
                cfg.serial_default_data_bits = data_bits;
                cfg.serial_default_flow_control = flow;
                cfg.serial_clear_on_open = clear_on_open;
                cfg.serial_shell_send_mode = shell_mode;
                cfg.custom_protocol_rx_decode = rx_decode;
                cfg.cmd_history = history;
                cfg.command_groups = presets;
                cfg.custom_triggers = triggers_persisted;
                cfg.custom_widgets = widgets_persisted;
            });
        });
    }

    fn sync_custom_protocol_rx_schema(&self) {
        if self.proto_rx_decode {
            let header = hil_desktop_core::checksum::parse_hex_bytes(&self.proto_header).unwrap_or_default();
            let tail = hil_desktop_core::checksum::parse_hex_bytes(&self.proto_tail).unwrap_or_default();
            if header.is_empty() {
                self.backend.serial.set_custom_protocol_rx_schema(None);
                return;
            }
            let schema = CustomProtocolRxSchema {
                enabled: true,
                header,
                fields: self
                    .proto_fields
                    .iter()
                    .map(|f| (f.name.clone(), f.kind))
                    .collect(),
                checksum: self.proto_checksum,
                tail,
            };
            self.backend.serial.set_custom_protocol_rx_schema(Some(schema));
        } else {
            self.backend.serial.set_custom_protocol_rx_schema(None);
        }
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
                    if self.baud_custom_mode {
                        format!("{} @ 自定义", p.port_name)
                    } else {
                        format!("{} @ {}", p.port_name, BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1)
                    }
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
        if let Some(sid) = self.net_session_id.lock().unwrap().take() {
            self.backend.network.stop_session(sid);
        }
        if let Some(flag) = self.rtt_stop_flag.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
        self.net_peer_count.store(0, Ordering::Release);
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

    pub fn reload_from_config(&mut self, app_cfg: &AppConfig, cx: &mut Context<Self>) {
        self.clear_on_open = app_cfg.serial_clear_on_open;
        self.keep_input = !app_cfg.serial_shell_send_mode;
        self.proto_rx_decode = app_cfg.custom_protocol_rx_decode;
        self.compiled_highlights = compile_highlight_rules(&app_cfg.highlight_rules);
        self.cmd_history = app_cfg.cmd_history.clone();
        if let Some(grp) = app_cfg.command_groups.first().filter(|g| !g.items.is_empty()) {
            self.custom_presets = grp
                .items
                .iter()
                .map(|it| {
                    let mode_static: &'static str = if it.mode.eq_ignore_ascii_case("HEX") { "HEX" } else { "ASCII" };
                    (it.name.clone(), it.payload.clone(), mode_static)
                })
                .collect();
        }
        if !app_cfg.custom_widgets.is_empty() {
            self.control_widgets = app_cfg
                .custom_widgets
                .iter()
                .map(|w| ControlWidget {
                    name: w.name.clone(),
                    kind: match w.kind.as_str() {
                        "Toggle" | "Switch" => ControlWidgetKind::Switch,
                        "Slider" => ControlWidgetKind::Slider,
                        "Number" => ControlWidgetKind::Number,
                        _ => ControlWidgetKind::Button,
                    },
                    template: w.template.clone(),
                    value: w.value,
                    min: w.min,
                    max: w.max,
                    step: w.step,
                    unit: String::new(),
                })
                .collect();
        }
        if !app_cfg.custom_triggers.is_empty() {
            *self.custom_triggers.lock().unwrap() = app_cfg
                .custom_triggers
                .iter()
                .map(|t| CustomTriggerRule {
                    keyword: t.keyword.clone(),
                    reply: t.reply.clone(),
                    enabled: t.enabled,
                })
                .collect();
        }
        self.sync_custom_protocol_rx_schema();
        cx.notify();
    }

    pub fn refresh_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.port_refreshing {
            return;
        }
        self.port_refreshing = true;
        let serial = self.backend.serial.clone();
        let prev_selected = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.port_name.clone());
        cx.spawn_in(window, async move |view, cx| {
            let ports = cx
                .background_executor()
                .spawn(async move { serial.list_ports() })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.port_refreshing = false;
                this.ports = ports;
                if let Some(prev) = prev_selected {
                    if let Some(pos) = this.ports.iter().position(|p| p.port_name == prev) {
                        this.selected_port_idx = pos;
                    } else if this.selected_port_idx >= this.ports.len() {
                        this.selected_port_idx = 0;
                    }
                } else if this.selected_port_idx >= this.ports.len() {
                    this.selected_port_idx = 0;
                }
                let items: Vec<String> = if this.ports.is_empty() {
                    vec!["无可用串口".into()]
                } else {
                    this.ports.iter().map(|p| p.display_label()).collect()
                };
                let sel = this.selected_port_idx;
                this.port_select.update(cx, |s, cx| {
                    s.set_items(items, window, cx);
                    s.set_selected_index(Some(IndexPath::default().row(sel)), window, cx);
                });
                *this.active_port_filter.lock().unwrap() =
                    this.ports.get(this.selected_port_idx).map(|p| p.port_name.clone());
                this.push_sys_log(format!("串口扫描完成：发现 {} 个可用设备", this.ports.len()));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn push_sys_log(&mut self, msg: impl Into<String>) {
        let mut q = self.logs.lock().unwrap();
        {
            let mut st = self.rx_stream_state.lock().unwrap();
            let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
            let _ = close_open_rx_line(&mut q, &mut st, enc);
        }
        if q.len() >= MAX_LOG_LINES {
            q.pop_front();
        }
        q.push_back(Arc::new(LogEntry {
            direction: "SYS",
            text: msg.into().into(),
            raw: Arc::from(&[][..]),
            timestamp_ms: now_ms_u64(),
            delta_ms: None,
            closed: true,
        }));
        self.log_seq.fetch_add(1, Ordering::Relaxed);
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
        self.send_payload_with_mode(text, self.line_ending, self.checksum_algo, cx);
    }

    pub fn send_payload_with_mode(
        &mut self,
        text: &str,
        eol: LineEnding,
        checksum: ChecksumAlgo,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected.load(Ordering::Relaxed) {
            self.backend.notify_warn("当前会话未连接，请先打开串口或网络连接后再发送");
            self.status_msg = Some("未连接状态，已拦截发送（未向硬件写入数据）".into());
            cx.notify();
            return;
        }
        match encode_command(text, eol, checksum) {
            Ok(bytes) => {
                let port = self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone());
                let send_res: Result<(), String> = if self.transport == SessionTransport::Serial {
                    if let Some(p) = port {
                        self.backend.serial.send(&p, &bytes).map(|_| ())
                    } else {
                        Err("未选择有效串口".into())
                    }
                } else if let Some(sid) = *self.net_session_id.lock().unwrap() {
                    if self.transport == SessionTransport::TcpServer {
                        if let Some(ref peer) = self.target_tcp_peer {
                            self.backend.network.send_to_peer(sid, Some(peer.clone()), bytes.clone())
                        } else {
                            self.backend.network.send(sid, bytes.clone())
                        }
                    } else {
                        self.backend.network.send(sid, bytes.clone())
                    }
                } else {
                    let net_tx = self.net_tx_sender.lock().unwrap().clone();
                    if let Some(tx) = net_tx {
                        tx.try_send(bytes.clone()).map_err(|e| format!("RTT 发送队列繁忙或已断开: {}", e))
                    } else {
                        Err("网络/RTT 发送通道未就绪".into())
                    }
                };
                if let Err(e) = send_res {
                    self.status_msg = Some(e.clone());
                    self.push_sys_log(format!("发送失败: {}", e));
                    self.backend.notify_error(format!("发送失败: {}", e));
                    cx.notify();
                    return;
                }
                self.tx_bytes += bytes.len();
                let mut q = self.logs.lock().unwrap();
                {
                    let mut st = self.rx_stream_state.lock().unwrap();
                    let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                    let _ = close_open_rx_line(&mut q, &mut st, enc);
                }
                if q.len() >= MAX_LOG_LINES {
                    q.pop_front();
                }
                q.push_back(Arc::new(LogEntry {
                    direction: "TX",
                    text: format!(
                        "{}  [{} · {}]",
                        text,
                        eol.label(),
                        checksum.label()
                    )
                    .into(),
                    raw: Arc::from(bytes.into_boxed_slice()),
                    timestamp_ms: now_ms_u64(),
                    delta_ms: None,
                    closed: true,
                }));
                self.log_seq.fetch_add(1, Ordering::Relaxed);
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
            } else if let Some(sid) = *self.net_session_id.lock().unwrap() {
                let res = if self.transport == SessionTransport::TcpServer {
                    if let Some(ref peer) = self.target_tcp_peer {
                        self.backend.network.send_to_peer(sid, Some(peer.clone()), bytes.to_vec())
                    } else {
                        self.backend.network.send(sid, bytes.to_vec())
                    }
                } else {
                    self.backend.network.send(sid, bytes.to_vec())
                };
                if let Err(e) = res {
                    self.status_msg = Some(e);
                }
            } else {
                let net_tx = self.net_tx_sender.lock().unwrap().clone();
                if let Some(tx) = net_tx {
                    let _ = tx.try_send(bytes.to_vec());
                }
            }
        }
        cx.notify();
    }

    fn handle_tty_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        // Let global navigation/search/settings shortcuts propagate out of TTY mode
        if ctrl
            && matches!(
                key,
                "k" | "K" | "," | "f" | "F" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
            )
        {
            return;
        }
        cx.stop_propagation();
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
                "v" => {
                    if let Some(clip) = cx.read_from_clipboard() {
                        if let Some(text) = clip.text() {
                            if !text.is_empty() {
                                self.send_raw_bytes(text.as_bytes(), cx);
                            }
                        }
                    }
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
            "home" => self.send_raw_bytes(b"\x1b[H", cx),
            "end" => self.send_raw_bytes(b"\x1b[F", cx),
            "delete" => self.send_raw_bytes(b"\x1b[3~", cx),
            "pageup" => self.send_raw_bytes(b"\x1b[5~", cx),
            "pagedown" => self.send_raw_bytes(b"\x1b[6~", cx),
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
            // Virtualized ANSI Color Terminal Screen (`uniform_list` for O(visible) rendering)
            .child({
                let lines_arc = Arc::new(lines_snapshot);
                let prev_tty = self.last_tty_lines.swap(line_count, Ordering::Relaxed);
                if self.auto_scroll && line_count > 0 && line_count != prev_tty {
                    self.tty_scroll_handle
                        .scroll_to_item(line_count - 1, ScrollStrategy::Bottom);
                }
                uniform_list(
                    ("tty-screen-scroll", id_base),
                    line_count,
                    move |range, _window, _cx| {
                        range
                            .map(|idx| {
                                let line = &lines_arc[idx];
                                let is_last = idx + 1 == line_count;
                                let spans = parse_ansi_spans(line);
                                h_flex()
                                    .w_full()
                                    .px_3()
                                    .min_h(px(17.))
                                    .items_center()
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .text_color(tty_fg)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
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
                            })
                            .collect()
                    },
                )
                .flex_1()
                .size_full()
                .track_scroll(self.tty_scroll_handle.clone())
            })
            .into_any_element()
    }

    fn copy_selected_logs(&self, with_ts: bool, force_hex: bool, cx: &mut Context<Self>) {
        let rows = self.cached_filtered_logs.lock().unwrap().clone();
        let Some((a, b)) = self.selected_range else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let lo = a.min(b).min(rows.len() - 1);
        let hi = a.max(b).min(rows.len() - 1);
        let joined = rows[lo..=hi]
            .iter()
            .map(|e| {
                let body = if (force_hex || self.hex_mode) && !e.raw.is_empty() {
                    format_hex_bytes(&e.raw)
                } else {
                    strip_ansi(e.text.trim_end())
                };
                if with_ts && e.timestamp_ms > 0 {
                    format!("[{}] [{}] {}", format_hms_ms(e.timestamp_ms), e.direction, body)
                } else {
                    body
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        self.backend
            .notify_info(format!("已复制 {} 行选中日志（不含星号/多余前缀）", hi - lo + 1));
    }

    fn get_cached_filtered_logs(&self, filter_raw: &str) -> Arc<Vec<Arc<LogEntry>>> {
        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let use_regex = self.regex_filter;
        let paused = self.paused;
        let want_key = (cur_seq, filter_raw.to_string(), use_regex, paused);
        {
            let key_guard = self.cached_filter_key.lock().unwrap();
            if *key_guard == want_key {
                return Arc::clone(&self.cached_filtered_logs.lock().unwrap());
            }
        }
        let compiled_re = if use_regex && !filter_raw.is_empty() {
            match Regex::new(&format!("(?i){}", filter_raw)) {
                Ok(re) => {
                    *self.last_regex_err.lock().unwrap() = None;
                    Some(re)
                }
                Err(e) => {
                    *self.last_regex_err.lock().unwrap() = Some(e.to_string());
                    None
                }
            }
        } else {
            *self.last_regex_err.lock().unwrap() = None;
            None
        };
        let filtered: Vec<Arc<LogEntry>> = if paused {
            self.frozen_logs
                .iter()
                .filter(|e| match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        } else {
            self.logs
                .lock()
                .unwrap()
                .iter()
                .filter(|e| match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        };
        let arc = Arc::new(filtered);
        *self.cached_filtered_logs.lock().unwrap() = Arc::clone(&arc);
        *self.cached_filter_key.lock().unwrap() = want_key;
        arc
    }

    #[inline(never)]
    fn render_log_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let emerald: Hsla = rgb(0x10b981).into();
        let mono_font = theme.mono_font_family.clone();
        let hex_mode = self.hex_mode;
        let show_timestamp = self.show_timestamp;
        let word_wrap = self.word_wrap;
        let tab_id = self.tab_id;
        let id_base = self.tab_id * 100;

        let filter_raw = self.filter_input.read(cx).value().to_string();
        let logs_arc = self.get_cached_filtered_logs(&filter_raw);
        let visible_count = logs_arc.len();
        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let prev_scrolled = self.last_scrolled_seq.load(Ordering::Relaxed);
        if self.auto_scroll
            && !self.paused
            && visible_count > 0
            && filter_raw.is_empty()
            && cur_seq != prev_scrolled
        {
            self.last_scrolled_seq.store(cur_seq, Ordering::Relaxed);
            if word_wrap {
                self.wrap_scroll_handle.scroll_to_bottom();
            } else {
                self.log_scroll_handle
                    .scroll_to_item(visible_count - 1, ScrollStrategy::Bottom);
            }
        }

        let hl_rules = self.compiled_highlights.clone();
        let search_query = filter_raw.clone();
        let search_regex_arc: Option<Arc<Regex>> = if self.regex_filter && !filter_raw.is_empty() {
            Regex::new(&format!("(?i){}", filter_raw)).ok().map(Arc::new)
        } else {
            None
        };
        let selected_range = self.selected_range;
        let pane_entity = cx.entity().downgrade();
        let active_match_idx = if !filter_raw.is_empty() && visible_count > 0 {
            Some(self.search_match_idx % visible_count)
        } else {
            None
        };
        let list_logs = Arc::clone(&logs_arc);
        let ctx_row_entry = self
            .context_menu_row
            .and_then(|idx| logs_arc.get(idx).cloned().map(|e| (idx, e)));

        let render_row = move |line_no: usize| {
            let entry = &list_logs[line_no];
            let badge_color: Hsla = match entry.direction {
                "RX" => emerald,
                "TX" => rgb(0x38bdf8).into(),
                "ERR" => rgb(0xf43f5e).into(),
                _ => rgb(0xa1a1aa).into(),
            };
            let hl_color = match_compiled_highlight_color(&entry.text, &hl_rules);
            let is_search_focus = active_match_idx == Some(line_no);
            let is_selected = selected_range
                .map(|(a, b)| line_no >= a.min(b) && line_no <= a.max(b))
                .unwrap_or(false);
            let pane_row = pane_entity.clone();
            let pane_ctx = pane_entity.clone();
            let row = h_flex()
                .id(("ser-log-row", tab_id * 1_000_000 + line_no))
                .w_full()
                .px_2p5()
                .py_0p5()
                .gap_2()
                .items_start()
                .cursor_pointer()
                .font_family(mono_font.clone())
                .when(is_search_focus, |this| {
                    this.bg(Hsla::from(rgb(0xf59e0b)).opacity(0.18))
                })
                .when(!is_search_focus && is_selected, |this| {
                    this.bg(Hsla::from(rgb(0x38bdf8)).opacity(0.16))
                })
                .when(!is_search_focus && !is_selected, |this| {
                    if let Some(hc) = hl_color {
                        this.bg(hc.opacity(0.08))
                            .border_l_2()
                            .border_color(hc)
                    } else {
                        this
                    }
                })
                .hover(|s| s.bg(card_bg))
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    let _ = pane_ctx.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
                        let in_range = pane
                            .selected_range
                            .map(|(a, b)| line_no >= a.min(b) && line_no <= a.max(b))
                            .unwrap_or(false);
                        if !in_range {
                            pane.selected_range = Some((line_no, line_no));
                        }
                        pane.context_menu_row = Some(line_no);
                        cx.notify();
                    });
                })
                .on_click(move |ev, window, cx| {
                    let shift = ev.modifiers().shift;
                    let _ = pane_row.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
                        pane.context_menu_row = None;
                        if shift {
                            let anchor = pane.selected_range.map(|(a, _)| a).unwrap_or(line_no);
                            pane.selected_range = Some((anchor, line_no));
                        } else {
                            pane.selected_range = Some((line_no, line_no));
                        }
                        cx.notify();
                    });
                })
                .text_xs()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(38.))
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
                    let hms = format_hms_ms(entry.timestamp_ms);
                    let ts_label = match entry.delta_ms {
                        Some(dt) => format!("[{} +{}ms]", hms, dt),
                        None => format!("[{}]", hms),
                    };
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_color(muted_fg)
                            .child(ts_label),
                    )
                });
            if hex_mode && !entry.raw.is_empty() {
                let mut hex_div = div().flex_1().min_w_0().child(format_hex_bytes(&entry.raw));
                if !word_wrap {
                    hex_div = hex_div.whitespace_nowrap().overflow_hidden();
                }
                row.child(hex_div)
            } else {
                let spans = parse_ansi_spans_themed(&entry.text, is_dark);
                let match_bg: Hsla = Hsla::from(rgb(0xf59e0b)).opacity(0.38);
                let mut line_box = h_flex().flex_1().min_w_0().children(spans.into_iter().flat_map(|sp| {
                    let pieces = split_search_highlights(
                        &sp.text,
                        &search_query,
                        search_regex_arc.as_deref(),
                    );
                    let fg_opt = sp.fg;
                    let bg_opt = sp.bg;
                    let bold = sp.bold;
                    pieces.into_iter().map(move |(seg, is_hit)| {
                        let mut el = div().child(seg);
                        if let Some(fg) = fg_opt {
                            el = el.text_color(fg);
                        } else if let Some(hc) = hl_color {
                            el = el.text_color(hc);
                        }
                        if is_hit {
                            el = el.bg(match_bg).px_0p5().rounded_xs().font_bold();
                        } else if let Some(bg_c) = bg_opt {
                            el = el.bg(bg_c).px_0p5().rounded_xs();
                        }
                        if bold {
                            el = el.font_bold();
                        }
                        el
                    })
                }));
                if word_wrap {
                    line_box = line_box.flex_wrap();
                } else {
                    line_box = line_box.whitespace_nowrap().overflow_hidden();
                }
                row.child(line_box)
            }
        };

        let show_jump_bottom = (!self.auto_scroll || self.paused) && visible_count > 0;
        let scroll_body: gpui::AnyElement = if word_wrap {
            let wrap_start = visible_count.saturating_sub(600);
            div()
                .id(("ser-log-wrap", self.tab_id))
                .flex_1()
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.wrap_scroll_handle)
                .child(
                    v_flex()
                        .w_full()
                        .when(wrap_start > 0, |el| {
                            el.child(
                                div()
                                    .px_2p5()
                                    .py_1()
                                    .text_size(px(10.5))
                                    .text_color(muted_fg)
                                    .child(format!(
                                        "换行模式为防止行高裁切，仅渲染最新 600 / {} 条日志（关闭「换行」可高速虚拟滚动查看全部）",
                                        visible_count
                                    )),
                            )
                        })
                        .children((wrap_start..visible_count).map(render_row)),
                )
                .into_any_element()
        } else {
            uniform_list(
                ("ser-log-list", self.tab_id),
                visible_count,
                move |range, _window, _cx| range.map(&render_row).collect(),
            )
            .flex_1()
            .size_full()
            .track_scroll(self.log_scroll_handle.clone())
            .into_any_element()
        };

        v_flex()
            .relative()
            .flex_1()
            .size_full()
            .track_focus(&self.log_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.control && ev.keystroke.key.eq_ignore_ascii_case("c") {
                    if this.selected_range.is_some() {
                        this.copy_selected_logs(false, false, cx);
                        cx.stop_propagation();
                    }
                } else if ev.keystroke.key == "escape" && (this.context_menu_row.is_some() || this.selected_range.is_some()) {
                    this.context_menu_row = None;
                    this.selected_range = None;
                    cx.notify();
                }
            }))
            .when_some(ctx_row_entry, |this, (row_idx, entry)| {
                let raw_txt = strip_ansi(entry.text.trim_end());
                let filter_seed: String = raw_txt.split_whitespace().next().unwrap_or("").to_string();
                let has_raw = !entry.raw.is_empty();
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .bg(card_bg)
                        .border_b_1()
                        .border_color(border)
                        .child(Tag::info().xsmall().child(format!("第 {} 行右键菜单", row_idx + 1)))
                        .child(Button::new(("ctx-cp-raw", id_base)).xsmall().primary().label("复制纯文本 (Ctrl+C)").on_click(cx.listener(|this, _, _, cx| {
                            this.copy_selected_logs(false, false, cx);
                            this.context_menu_row = None;
                            cx.notify();
                        })))
                        .child(Button::new(("ctx-cp-ts", id_base)).xsmall().label("复制带时间戳").on_click(cx.listener(|this, _, _, cx| {
                            this.copy_selected_logs(true, false, cx);
                            this.context_menu_row = None;
                            cx.notify();
                        })))
                        .when(has_raw, |el| {
                            el.child(Button::new(("ctx-cp-hex", id_base)).xsmall().label("复制 HEX").on_click(cx.listener(|this, _, _, cx| {
                                this.copy_selected_logs(false, true, cx);
                                this.context_menu_row = None;
                                cx.notify();
                            })))
                        })
                        .when(!filter_seed.is_empty(), |el| {
                            el.child(Button::new(("ctx-flt", id_base)).xsmall().ghost().label("按此词过滤").on_click(cx.listener(move |this, _, window, cx| {
                                this.filter_input.update(cx, |inp, cx| inp.set_value(filter_seed.clone(), window, cx));
                                this.context_menu_row = None;
                                cx.notify();
                            })))
                        })
                        .child(div().flex_1())
                        .child(Button::new(("ctx-close", id_base)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(|this, _, _, cx| {
                            this.context_menu_row = None;
                            cx.notify();
                        }))),
                )
            })
            .child(scroll_body)
            .when(show_jump_bottom, |this| {
                this.child(
                    div()
                        .absolute()
                        .right_4()
                        .bottom_3()
                        .child(
                            Button::new(("jump-bot", id_base))
                                .xsmall()
                                .primary()
                                .label(if self.paused { "↓ 解除冻结并滚底" } else { "↓ 回到底部" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.paused = false;
                                    this.frozen_logs.clear();
                                    this.auto_scroll = true;
                                    let len = this.logs.lock().unwrap().len();
                                    if len > 0 {
                                        if this.word_wrap {
                                            this.wrap_scroll_handle.scroll_to_bottom();
                                        } else {
                                            this.log_scroll_handle.scroll_to_item(len - 1, ScrollStrategy::Bottom);
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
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
            let addr = if self.transport == SessionTransport::Rtt && !self.rtt_use_tcp {
                let start = self.rtt_ram_start_input.read(cx).value().trim().to_string();
                let size = self.rtt_ram_size_input.read(cx).value().trim().to_string();
                let start_eff = if start.is_empty() { "0x20000000" } else { &start };
                let size_eff = if size.is_empty() { "65536" } else { &size };
                format!("native:{}:{}", start_eff, size_eff)
            } else {
                let raw = self.net_addr_input.read(cx).value().trim().to_string();
                if raw.is_empty() {
                    if self.transport == SessionTransport::Rtt {
                        "127.0.0.1:19021".to_string()
                    } else {
                        self.transport.default_endpoint().to_string()
                    }
                } else {
                    raw
                }
            };
            self.start_network_session(addr, cx);
            return;
        }
        if self.connecting_in_flight {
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
        self.connecting_in_flight = true;
        let serial = self.backend.serial.clone();
        let port_name = port.port_name.clone();
        let framing_lbl = self.framing.label().to_string();
        let db_lbl = self.data_bits.label().to_string();
        let flow_lbl = self.flow_control.label().to_string();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let open_res = cx
                .background_executor()
                .spawn(async move { serial.open_with_options(&port_name, opts) })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.connecting_in_flight = false;
                match open_res {
                    Ok(()) => {
                        if this.clear_on_open {
                            this.logs.lock().unwrap().clear();
                            {
                                let mut st = this.rx_stream_state.lock().unwrap();
                                st.open_raw.clear();
                                st.last_rx_ts_ms = 0;
                            }
                            this.frozen_logs.clear();
                            this.tty_buffer.lock().unwrap().clear();
                            this.rx_bytes.store(0, Ordering::Relaxed);
                            this.tx_bytes = 0;
                            this.selected_range = None;
                            this.context_menu_row = None;
                            this.log_seq.fetch_add(1, Ordering::Relaxed);
                        }
                        *this.active_port_filter.lock().unwrap() = Some(port.port_name.clone());
                        this.is_connected.store(true, Ordering::Relaxed);
                        if this.dtr {
                            let _ = this.backend.serial.set_dtr(&port.port_name, true);
                        }
                        if this.rts {
                            let _ = this.backend.serial.set_rts(&port.port_name, true);
                        }
                        this.sync_custom_protocol_rx_schema();
                        this.push_sys_log(format!(
                            "已连接 {} @ {} bps ({} / {} / 流控:{})",
                            port.port_name, baud, framing_lbl, db_lbl, flow_lbl
                        ));
                    }
                    Err(e) => {
                        this.status_msg = Some(e.clone());
                        this.push_sys_log(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_network_session(&mut self, addr: String, cx: &mut Context<Self>) {
        // Stop any previous network/RTT session cleanly first (per-session stop token avoids reconnect races)
        self.disconnect_if_open();

        let transport = self.transport;
        let connected_flag = Arc::clone(&self.is_connected);
        let peer_count_ref = Arc::clone(&self.net_peer_count);
        let logs = Arc::clone(&self.logs);
        let tty_ref = Arc::clone(&self.tty_buffer);
        let auto_logger_ref = Arc::clone(&self.auto_logger);
        let rx_bytes = Arc::clone(&self.rx_bytes);
        let rx_dirty = Arc::clone(&self.rx_dirty);
        let log_seq_ref = Arc::clone(&self.log_seq);
        let last_rx_ts_ref = Arc::clone(&self.last_rx_ts);
        let text_enc_ref = Arc::clone(&self.text_encoding);
        let backend = self.backend.clone();
        let tab_tag = format!("{}#{}", transport.label(), self.tab_id);
        *self.active_port_filter.lock().unwrap() = Some(tab_tag.clone());

        let is_native_rtt = transport == SessionTransport::Rtt
            && (addr.eq_ignore_ascii_case("native")
                || addr.to_ascii_lowercase().starts_with("native:"));

        if is_native_rtt {
            let stop = Arc::new(AtomicBool::new(false));
            *self.rtt_stop_flag.lock().unwrap() = Some(Arc::clone(&stop));
            let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(256);
            *self.net_tx_sender.lock().unwrap() = Some(tx);
            self.is_connected.store(true, Ordering::Release);
            self.push_sys_log(format!("正在启动原生 SWD RTT ({}) ...", addr));
            cx.notify();

            std::thread::spawn(move || {
                let push_log = |dir: &'static str, text: String, raw: Vec<u8>, ts: u64, delta: Option<u64>| {
                    let mut q = logs.lock().unwrap();
                    if q.len() >= MAX_LOG_LINES {
                        q.pop_front();
                    }
                    q.push_back(Arc::new(LogEntry {
                        direction: dir,
                        text: text.into(),
                        raw: Arc::from(raw.into_boxed_slice()),
                        timestamp_ms: ts,
                        delta_ms: delta,
                        closed: true,
                    }));
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                    rx_dirty.store(true, Ordering::Release);
                };

                let mut ram_start = 0x2000_0000u32;
                let mut ram_size = 0x1_0000u32;
                let parts: Vec<&str> = addr.split(':').collect();
                if parts.len() >= 2 {
                    let s = parts[1].trim().trim_start_matches("0x").trim_start_matches("0X");
                    if let Ok(v) = u32::from_str_radix(s, 16) {
                        ram_start = v;
                    }
                }
                if parts.len() >= 3 {
                    if let Ok(v) = parts[2].trim().parse::<u32>() {
                        ram_size = v.clamp(1024, 1024 * 1024);
                    }
                }
                let mut utf8 = hil_desktop_core::Utf8StreamCarry::default();
                let mut line_acc = String::new();
                match backend.debug_probe.discover_native_rtt(ram_start, ram_size, 4000, None) {
                    Ok(block) => {
                        push_log(
                            "SYS",
                            format!(
                                "原生 SWD SEGGER RTT 已连接 (CB=0x{:08X}, UpBuf=0x{:08X}/{}B)",
                                block.cb_address, block.up_buf_addr, block.up_buf_size
                            ),
                            Vec::new(),
                            now_ms_u64(),
                            None,
                        );
                        while !stop.load(Ordering::Acquire) {
                            while let Ok(out) = rx.try_recv() {
                                if let Err(e) = backend.debug_probe.write_native_rtt(&out, 4000, None) {
                                    push_log("ERR", format!("RTT 写入失败: {}", e), Vec::new(), now_ms_u64(), None);
                                }
                            }
                            match backend.debug_probe.poll_native_rtt(4000, None) {
                                Ok(data) if !data.is_empty() => {
                                    let ts = now_ms_u64();
                                    let prev = last_rx_ts_ref.swap(ts, Ordering::Relaxed);
                                    let delta = if prev > 0 && ts >= prev { Some(ts - prev) } else { None };
                                    rx_bytes.fetch_add(data.len(), Ordering::Relaxed);
                                    let tty_slice = if data.len() > 4096 { &data[..4096] } else { &data };
                                    tty_ref.lock().unwrap().feed_bytes(tty_slice);
                                    let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                                    let decoded = if enc == TextEncoding::Utf8 {
                                        utf8.decode(&data)
                                    } else {
                                        enc.decode_bytes(&data)
                                    };
                                    {
                                        let mut logger = auto_logger_ref.lock().unwrap();
                                        if logger.is_active() {
                                            logger.write_entry(&format_hms_ms(ts), "RX", decoded.trim_end());
                                        }
                                    }
                                    line_acc.push_str(&decoded);
                                    while let Some(nl) = line_acc.find('\n') {
                                        let line: String = line_acc.drain(..=nl).collect();
                                        let pts = parse_telemetry_line(line.trim(), ts);
                                        if !pts.is_empty() {
                                            backend.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                                port: tab_tag.clone(),
                                                points: pts,
                                            }));
                                        }
                                    }
                                    if line_acc.len() > 8192 {
                                        line_acc.clear();
                                    }
                                    let display = decoded.trim_end_matches(['\r', '\n']).to_string();
                                    push_log("RX", display, data, ts, delta);
                                }
                                Ok(_) => std::thread::sleep(Duration::from_millis(15)),
                                Err(e) => {
                                    push_log("ERR", format!("RTT 轮询异常: {}", e), Vec::new(), now_ms_u64(), None);
                                    break;
                                }
                            }
                        }
                        backend.debug_probe.stop_native_rtt();
                    }
                    Err(e) => {
                        push_log(
                            "ERR",
                            format!("原生 SWD RTT 启动失败: {} (也可输入 host:port 如 127.0.0.1:19021 连接 TCP RTT)", e),
                            Vec::new(),
                            now_ms_u64(),
                            None,
                        );
                    }
                }
                if !stop.load(Ordering::Acquire) {
                    connected_flag.store(false, Ordering::Release);
                }
                rx_dirty.store(true, Ordering::Release);
            });
            return;
        }

        // Delegate TCP Client / TCP Server / UDP / TCP-RTT to `hil-desktop-core::NetworkService`
        let net_kind = match transport {
            SessionTransport::TcpServer => NetworkTransportKind::TcpServer,
            SessionTransport::Udp => NetworkTransportKind::Udp,
            _ => NetworkTransportKind::TcpClient,
        };
        let udp_target = if transport == SessionTransport::Udp {
            let t = self.udp_target_input.read(cx).value().trim().to_string();
            if t.is_empty() { None } else { Some(t) }
        } else {
            None
        };
        let cfg = NetworkSessionConfig {
            kind: net_kind,
            endpoint: addr.clone(),
            udp_target,
        };
        let net_sid_ref = Arc::clone(&self.net_session_id);
        let own_sid = Arc::new(AtomicU64::new(0));
        let own_sid_cb = Arc::clone(&own_sid);
        let is_udp_or_srv = matches!(transport, SessionTransport::Udp | SessionTransport::TcpServer);

        self.push_sys_log(format!("正在启动 {} -> {} ...", transport.label(), addr));
        let res = self.backend.network.start_session(
            cfg,
            tab_tag,
            Arc::new(move |ev| {
                let push_entry = |dir: &'static str, text: String, raw: Vec<u8>, ts: u64, delta: Option<u64>| {
                    let mut q = logs.lock().unwrap();
                    if q.len() >= MAX_LOG_LINES {
                        q.pop_front();
                    }
                    q.push_back(Arc::new(LogEntry {
                        direction: dir,
                        text: text.into(),
                        raw: Arc::from(raw.into_boxed_slice()),
                        timestamp_ms: ts,
                        delta_ms: delta,
                        closed: true,
                    }));
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                    rx_dirty.store(true, Ordering::Release);
                };
                match ev {
                    NetworkSessionEvent::Status { connected, peer_count, message } => {
                        let my_id = own_sid_cb.load(Ordering::Acquire);
                        let is_current = my_id == 0
                            || net_sid_ref.lock().unwrap().map(|id| id == my_id).unwrap_or(false);
                        if is_current {
                            connected_flag.store(connected, Ordering::Release);
                            peer_count_ref.store(peer_count, Ordering::Release);
                            if !connected {
                                *net_sid_ref.lock().unwrap() = None;
                            }
                        }
                        push_entry("SYS", message, Vec::new(), now_ms_u64(), None);
                    }
                    NetworkSessionEvent::Error(e) => {
                        push_entry("ERR", e, Vec::new(), now_ms_u64(), None);
                    }
                    NetworkSessionEvent::Rx { peer, text, raw, timestamp_ms } => {
                        let prev = last_rx_ts_ref.swap(timestamp_ms, Ordering::Relaxed);
                        let delta = if prev > 0 && timestamp_ms >= prev {
                            Some(timestamp_ms - prev)
                        } else {
                            None
                        };
                        rx_bytes.fetch_add(raw.len(), Ordering::Relaxed);
                        let tty_slice = if raw.len() > 4096 { &raw[..4096] } else { &raw };
                        tty_ref.lock().unwrap().feed_bytes(tty_slice);
                        let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                        let decoded_str = if enc == TextEncoding::Utf8 {
                            text
                        } else {
                            enc.decode_bytes(&raw)
                        };
                        {
                            let mut logger = auto_logger_ref.lock().unwrap();
                            if logger.is_active() {
                                logger.write_entry(&format_hms_ms(timestamp_ms), "RX", decoded_str.trim_end());
                            }
                        }
                        let trimmed = decoded_str.trim_end_matches(['\r', '\n']);
                        let display = if is_udp_or_srv {
                            if let Some(p) = peer {
                                format!("[{}] {}", p, trimmed)
                            } else {
                                trimmed.to_string()
                            }
                        } else {
                            trimmed.to_string()
                        };
                        push_entry("RX", display, raw, timestamp_ms, delta);
                    }
                }
            }),
        );
        match res {
            Ok(sid) => {
                own_sid.store(sid, Ordering::Release);
                *self.net_session_id.lock().unwrap() = Some(sid);
                self.is_connected.store(true, Ordering::Release);
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(format!("启动失败: {}", e));
                self.backend.notify_error(e);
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
        self.push_sys_log(format!("正在后台执行 {} 复位时序...", port.port_name));
        let serial = self.backend.serial.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { serial.execute_reset_sequence(&port.port_name, bootloader) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(()) => v.push_sys_log(if bootloader {
                        "已执行 DAPLink ISP Bootloader 复位序列 (RTS=1 → 500ms → DTR 脉冲)"
                    } else {
                        "已执行 DAPLink 普通硬件复位序列 (RTS=0 → 50ms → DTR 脉冲)"
                    }),
                    Err(e) => v.push_sys_log(e),
                }
                cx.notify();
            });
        })
        .detach();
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
                self.send_payload_with_mode(&hex, LineEnding::Hex, ChecksumAlgo::None, cx);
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
            .w_full()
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
                                this.persist_serial_prefs();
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
                                this.persist_serial_prefs();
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
                                this.persist_serial_prefs();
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
                                                            this.persist_serial_prefs();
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
            .w_full()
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
                    .items_center()
                    .flex_wrap()
                    .child(div().w(px(88.)).child(Input::new(&self.proto_header_input).xsmall()))
                    .child(
                        Button::new(("pr-hdr-apply", id_base))
                            .xsmall()
                            .ghost()
                            .label("设帧头")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let hdr = this.proto_header_input.read(cx).value().trim().to_string();
                                if hdr.is_empty() {
                                    this.backend.notify_warn("帧头 HEX 不能为空");
                                    return;
                                }
                                if hil_desktop_core::checksum::parse_hex_bytes(&hdr).is_err() {
                                    this.backend.notify_error("帧头 HEX 格式错误（如 AA 55）");
                                    return;
                                }
                                this.proto_header = hdr;
                                this.sync_custom_protocol_rx_schema();
                                this.backend.notify_success(format!("帧头已更新为 {}", this.proto_header));
                                cx.notify();
                            })),
                    )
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
                                this.sync_custom_protocol_rx_schema();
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
                                this.sync_custom_protocol_rx_schema();
                                cx.notify();
                            })),
                    )
                    .child({
                        let b = Button::new(("pr-rx-dec", id_base))
                            .xsmall()
                            .label(if self.proto_rx_decode { "RX解包入波形:开" } else { "RX解包入波形:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proto_rx_decode = !this.proto_rx_decode;
                                this.sync_custom_protocol_rx_schema();
                                this.persist_serial_prefs();
                                this.backend.notify_info(if this.proto_rx_decode {
                                    "已开启自定义二进制协议 RX 实时解包入波形"
                                } else {
                                    "已关闭自定义二进制协议 RX 解包"
                                });
                                cx.notify();
                            }));
                        if self.proto_rx_decode { b.primary() } else { b.ghost() }
                    }),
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
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(div().text_xs().font_semibold().child(f.name.clone()))
                                                    .child(
                                                        Button::new(("prf-kind", id_base + i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(f.kind.label())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if let Some(fld) = this.proto_fields.get_mut(i) {
                                                                    fld.kind = match fld.kind {
                                                                        CustomProtoFieldKind::U8 => CustomProtoFieldKind::I8,
                                                                        CustomProtoFieldKind::I8 => CustomProtoFieldKind::U16Le,
                                                                        CustomProtoFieldKind::U16Le => CustomProtoFieldKind::I16Le,
                                                                        CustomProtoFieldKind::I16Le => CustomProtoFieldKind::F32Le,
                                                                        CustomProtoFieldKind::F32Le => CustomProtoFieldKind::Bool,
                                                                        CustomProtoFieldKind::Bool => CustomProtoFieldKind::U8,
                                                                    };
                                                                }
                                                                this.sync_custom_protocol_rx_schema();
                                                                cx.notify();
                                                            })),
                                                    ),
                                            )
                                            .child(div().font_family(theme.mono_font_family.clone()).text_size(px(10.5)).text_color(purple).child(format!("{:.0}", f.value))),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(Button::new(("prf-dec", id_base + i)).xsmall().label("-").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(fld) = this.proto_fields.get_mut(i) {
                                                    let step = match fld.kind { CustomProtoFieldKind::Bool => 1.0, CustomProtoFieldKind::U8 | CustomProtoFieldKind::I8 => 1.0, _ => 50.0 };
                                                    fld.value = if fld.kind == CustomProtoFieldKind::Bool { 0.0 } else { fld.value - step };
                                                }
                                                if this.proto_auto_send { this.send_protocol_frame(cx); } else { cx.notify(); }
                                            })))
                                            .child(Button::new(("prf-inc", id_base + i)).xsmall().label("+").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(fld) = this.proto_fields.get_mut(i) {
                                                    let step = match fld.kind { CustomProtoFieldKind::Bool => 1.0, CustomProtoFieldKind::U8 | CustomProtoFieldKind::I8 => 1.0, _ => 50.0 };
                                                    fld.value = if fld.kind == CustomProtoFieldKind::Bool { 1.0 } else { fld.value + step };
                                                }
                                                if this.proto_auto_send { this.send_protocol_frame(cx); } else { cx.notify(); }
                                            })))
                                            .child(Button::new(("prf-del", id_base + i)).xsmall().ghost().label("×").on_click(cx.listener(move |this, _, _, cx| {
                                                if i < this.proto_fields.len() {
                                                    this.proto_fields.remove(i);
                                                    this.sync_custom_protocol_rx_schema();
                                                    cx.notify();
                                                }
                                            }))),
                                    )
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.proto_new_field_input).xsmall()))
                    .child(
                        Button::new(("pr-add-fld", id_base))
                            .xsmall()
                            .primary()
                            .label("+字段")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let name = this.proto_new_field_input.read(cx).value().trim().to_string();
                                let fname = if name.is_empty() {
                                    format!("CH{}", this.proto_fields.len() + 1)
                                } else {
                                    name
                                };
                                this.proto_fields.push(CustomProtoField {
                                    name: fname,
                                    kind: CustomProtoFieldKind::U16Le,
                                    value: 0.0,
                                });
                                this.proto_new_field_input.update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.sync_custom_protocol_rx_schema();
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
                    .w_full()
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
                                    this.persist_serial_prefs();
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
                                        let is_hex_preset = kind.eq_ignore_ascii_case("HEX");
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
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_0p5()
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(div().text_xs().font_semibold().truncate().child(title.clone()))
                                                            .child(div().text_size(px(9.5)).text_color(muted_fg).child(*kind)),
                                                    )
                                                    .child(div().text_xs().font_family(theme.mono_font_family.clone()).text_color(muted_fg).truncate().child(cmd.clone())),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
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
                                                                if is_hex_preset {
                                                                    this.send_payload_with_mode(&cmd_owned, LineEnding::Hex, ChecksumAlgo::None, cx);
                                                                } else {
                                                                    this.send_payload(&cmd_owned, cx);
                                                                }
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new(("preset-del", id_base + i))
                                                            .xsmall()
                                                            .ghost()
                                                            .icon(IconName::Close)
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if i < this.custom_presets.len() {
                                                                    this.custom_presets.remove(i);
                                                                    this.persist_serial_prefs();
                                                                    cx.notify();
                                                                }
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
                    .w_full()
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
                                        this.persist_serial_prefs();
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
                                                        this.persist_serial_prefs();
                                                        cx.notify();
                                                    })))
                                                    .child(Button::new(("ctrig-del", id_base + i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                        let mut list = this.custom_triggers.lock().unwrap();
                                                        if i < list.len() {
                                                            list.remove(i);
                                                        }
                                                        drop(list);
                                                        this.persist_serial_prefs();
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
                .w_full()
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
                                        .gap_0p5()
                                        .child(Button::new(("mb-a-10", id_base)).xsmall().ghost().label("-16").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_sub(16);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-a-", id_base)).xsmall().label("-1").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_sub(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-a+", id_base)).xsmall().label("+1").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_add(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-a+10", id_base)).xsmall().ghost().label("+16").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_add(16);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-a+256", id_base)).xsmall().ghost().label("+256").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_addr = this.modbus_addr.saturating_add(256);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(muted_fg).child(match self.modbus_func {
                                    ModbusFunction::WriteSingleCoil => format!("Coil: 0x{:04X}", self.modbus_qty),
                                    ModbusFunction::WriteSingleRegister => format!("Val: 0x{:04X} ({})", self.modbus_qty, self.modbus_qty),
                                    _ => format!("Qty: {}", self.modbus_qty),
                                }))
                                .child(match self.modbus_func {
                                    ModbusFunction::WriteSingleCoil => h_flex()
                                        .gap_1()
                                        .child(Button::new(("mb-c-off", id_base)).xsmall().label("OFF(0)").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = 0x0000;
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-c-on", id_base)).xsmall().primary().label("ON(FF00)").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = 0xFF00;
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                    ModbusFunction::WriteSingleRegister => h_flex()
                                        .gap_0p5()
                                        .child(Button::new(("mb-v-100", id_base)).xsmall().ghost().label("-100").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_sub(100);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-q-", id_base)).xsmall().label("-1").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_sub(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-q+", id_base)).xsmall().label("+1").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_add(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-v+100", id_base)).xsmall().ghost().label("+100").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_add(100);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                    _ => h_flex()
                                        .gap_1()
                                        .child(Button::new(("mb-q-", id_base)).xsmall().label("-").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_sub(1).max(1);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        })))
                                        .child(Button::new(("mb-q+", id_base)).xsmall().label("+").on_click(cx.listener(|this, _, _, cx| {
                                            this.modbus_qty = this.modbus_qty.saturating_add(1).min(125);
                                            this.refresh_modbus_preview();
                                            cx.notify();
                                        }))),
                                }),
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
                                    this.send_payload_with_mode(&hex, LineEnding::Hex, ChecksumAlgo::None, cx);
                                })),
                        )
                        .child(
                            Button::new(("mb-asc", id_base))
                                .xsmall()
                                .label("发 ASCII")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let ascii = build_ascii_request(this.modbus_slave, this.modbus_func, this.modbus_addr, this.modbus_qty);
                                    this.modbus_preview = format!("ASCII: {}", ascii.trim());
                                    this.send_payload_with_mode(&ascii, LineEnding::Raw, ChecksumAlgo::None, cx);
                                })),
                        ),
                )
                .into_any_element(),
            RightDrawer::IngFlash => {
                let ing_chips = ["ING9188xx", "ING9168xx", "ING20xx"];
                let chip = ing_chips[self.ing_chip_idx % ing_chips.len()];
                v_flex()
                    .w_full()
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
                            .disabled(self.ing_flashing)
                            .label(if self.ing_flashing { "UART ISP 烧录中..." } else { "执行 UART ISP 烧录" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.ing_flashing {
                                    return;
                                }
                                let Some(file_path) = this.ing_file_path.clone() else {
                                    this.backend.notify_warn("请先选择 flash_download.ini 或 .bin 文件");
                                    return;
                                };
                                let port_name = this
                                    .ports
                                    .get(this.selected_port_idx)
                                    .map(|p| p.port_name.clone())
                                    .unwrap_or_default();
                                if port_name.is_empty() {
                                    this.backend.notify_warn("请先选择目标串口");
                                    return;
                                }
                                this.ing_flashing = true;
                                let was_open = this.is_connected.load(Ordering::Relaxed);
                                if was_open {
                                    this.disconnect_if_open();
                                    this.push_sys_log(format!("[ING] 已安全暂停 {} 终端监听，进入原生 UART ISP 烧录...", port_name));
                                } else {
                                    this.push_sys_log(format!("[ING] 开始原生 UART ISP 烧录 ({}) → {} ...", chip, port_name));
                                }
                                let is_ini = std::path::Path::new(&file_path)
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.eq_ignore_ascii_case("ini"))
                                    .unwrap_or(false);
                                let family_id = match this.ing_chip_idx % 3 {
                                    0 => "ing918",
                                    1 => "ing916",
                                    _ => "ing20",
                                };
                                let default_addr = if family_id == "ing918" {
                                    "0x00028000"
                                } else {
                                    "0x02028000"
                                };
                                let req = hil_runtime::ing::IngFlashRequest {
                                    job_id: format!("ing-ui-{}", now_ms_u64()),
                                    port_name: port_name.clone(),
                                    mode: if is_ini { "ini".into() } else { "single".into() },
                                    ini_path: if is_ini { Some(file_path.clone()) } else { None },
                                    single_file_path: if is_ini { None } else { Some(file_path.clone()) },
                                    single_address: if is_ini { None } else { Some(default_addr.into()) },
                                    family: Some(family_id.into()),
                                    target_baud: Some(BAUD_PRESETS[this.baud_idx % BAUD_PRESETS.len()].1),
                                    manual_boot: Some(false),
                                    timeout_sec: Some(25),
                                };
                                let logs_arc = Arc::clone(&this.logs);
                                let dirty_arc = Arc::clone(&this.rx_dirty);
                                let seq_arc = Arc::clone(&this.log_seq);
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move {
                                            let last_pct = std::sync::Mutex::new(-1i32);
                                            hil_runtime::ing::run_flash_core(&req, &|_job, stage, _cur, _tot, overall_pct, _bps, msg| {
                                                let pct_i = (overall_pct as i32) / 10;
                                                let mut lp = last_pct.lock().unwrap();
                                                if pct_i != *lp || !msg.is_empty() {
                                                    *lp = pct_i;
                                                    let mut q = logs_arc.lock().unwrap();
                                                    if q.len() >= MAX_LOG_LINES {
                                                        q.pop_front();
                                                    }
                                                    q.push_back(Arc::new(LogEntry {
                                                        direction: "SYS",
                                                        text: format!("[ING {} {:3.0}%] {}", stage, overall_pct, msg).into(),
                                                        raw: Arc::from(&[][..]),
                                                        timestamp_ms: now_ms_u64(),
                                                        delta_ms: None,
                                                        closed: true,
                                                    }));
                                                    seq_arc.fetch_add(1, Ordering::Relaxed);
                                                    dirty_arc.store(true, Ordering::Release);
                                                }
                                            })
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.ing_flashing = false;
                                        match res {
                                            Ok(()) => {
                                                v.push_sys_log("[ING] 原生 UART ISP 烧录成功完成");
                                                v.backend.notify_success("ING UART ISP 烧录完成");
                                            }
                                            Err(e) => {
                                                v.push_sys_log(format!("[ING] 烧录失败: {}", e));
                                                v.backend.notify_error(format!("ING 烧录失败: {}", e));
                                            }
                                        }
                                        let still_same_port = v.transport == SessionTransport::Serial
                                            && v.ports
                                                .get(v.selected_port_idx)
                                                .map(|p| p.port_name == port_name)
                                                .unwrap_or(false);
                                        if was_open && still_same_port {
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
                        let last = self.cmd_history.first().cloned().unwrap_or_default();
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
                    .child({
                        let rx_now = self.rx_bytes.load(Ordering::Relaxed);
                        let tx_now = self.tx_bytes;
                        let (rx_rate, tx_rate) = {
                            let mut rg = self.last_rate_check.lock().unwrap();
                            let dt = rg.0.elapsed().as_secs_f32();
                            if dt >= 0.8 {
                                rg.3 = rx_now.saturating_sub(rg.1) as f32 / dt;
                                rg.4 = tx_now.saturating_sub(rg.2) as f32 / dt;
                                rg.0 = Instant::now();
                                rg.1 = rx_now;
                                rg.2 = tx_now;
                            }
                            (rg.3, rg.4)
                        };
                        let fmt_rate = |r: f32| -> String {
                            if r >= 1024.0 {
                                format!("{:.1} KB/s", r / 1024.0)
                            } else {
                                format!("{:.0} B/s", r)
                            }
                        };
                        let hex_status = if self.line_ending == LineEnding::Hex {
                            let cur = self.cmd_input.read(cx).value().to_string();
                            if cur.trim().is_empty() {
                                None
                            } else {
                                Some(match hil_desktop_core::checksum::parse_hex_bytes(&cur) {
                                    Ok(b) => Ok(format!("HEX 有效 ({} B)", b.len())),
                                    Err(e) => Err(format!("HEX 格式错误: {}", e)),
                                })
                            }
                        } else {
                            None
                        };
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Tag::secondary().xsmall().child(format!("RX: {} B ({})", rx_now, fmt_rate(rx_rate))))
                            .child(Tag::secondary().xsmall().child(format!("TX: {} B ({})", tx_now, fmt_rate(tx_rate))))
                            .when_some(hex_status, |this, st| match st {
                                Ok(ok) => this.child(Tag::success().xsmall().child(ok)),
                                Err(err) => this.child(Tag::danger().xsmall().child(err)),
                            })
                            .when_some(self.ports.get(self.selected_port_idx), |this, p| {
                                let kind_str = match p.device_kind {
                                    DeviceKind::Daplink => "DAPLink",
                                    DeviceKind::JLink => "J-Link",
                                    DeviceKind::Generic => "UART",
                                };
                                this.child(Tag::info().xsmall().child(kind_str))
                            })
                    })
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
                        let peers_cnt = self.net_peer_count.load(Ordering::Relaxed);
                        let sid_opt = *self.net_session_id.lock().unwrap();
                        let active_peers = sid_opt
                            .map(|sid| self.backend.network.list_peers(sid))
                            .unwrap_or_default();
                        let active_target_peer = self.target_tcp_peer.clone();
                        this.child(
                            Button::new(("net-mode", id_base))
                                .xsmall()
                                .label(format!("协议: {}", self.transport.label()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.disconnect_if_open();
                                    this.target_tcp_peer = None;
                                    this.transport = this.transport.next_net();
                                    let ep = if this.transport == SessionTransport::Rtt && this.rtt_use_tcp {
                                        "127.0.0.1:19021"
                                    } else {
                                        this.transport.default_endpoint()
                                    };
                                    this.net_addr_input.update(cx, |inp, cx| inp.set_value(ep, window, cx));
                                    cx.notify();
                                })),
                        )
                        .when(self.transport == SessionTransport::Rtt, |el| {
                            el.child(
                                Button::new(("rtt-kind", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(if self.rtt_use_tcp { "模式: TCP RTT" } else { "模式: 原生 SWD" })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.disconnect_if_open();
                                        this.rtt_use_tcp = !this.rtt_use_tcp;
                                        if this.rtt_use_tcp {
                                            this.net_addr_input.update(cx, |inp, cx| inp.set_value("127.0.0.1:19021", window, cx));
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(!self.rtt_use_tcp, |sub| {
                                sub.child(div().w(px(110.)).child(Input::new(&self.rtt_ram_start_input).xsmall()))
                                    .child(div().w(px(80.)).child(Input::new(&self.rtt_ram_size_input).xsmall()))
                            })
                            .when(self.rtt_use_tcp, |sub| {
                                sub.child(div().w(px(165.)).child(Input::new(&self.net_addr_input).xsmall()))
                            })
                        })
                        .when(self.transport != SessionTransport::Rtt, |el| {
                            el.child(div().w(px(165.)).child(Input::new(&self.net_addr_input).xsmall()))
                        })
                        .when(self.transport == SessionTransport::Udp, |el| {
                            el.child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child("→"))
                                .child(div().w(px(165.)).child(Input::new(&self.udp_target_input).xsmall()))
                        })
                        .when(self.transport == SessionTransport::TcpServer && connected, |el| {
                            let target_lbl = match &active_target_peer {
                                Some(p) => format!("单播: {}", p),
                                None => format!("广播 ({} 客户端)", peers_cnt.max(active_peers.len())),
                            };
                            el.child(
                                Button::new(("tcp-peer-cyc", id_base))
                                    .xsmall()
                                    .label(target_lbl)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let Some(sid) = *this.net_session_id.lock().unwrap() else {
                                            return;
                                        };
                                        let peers = this.backend.network.list_peers(sid);
                                        if peers.is_empty() {
                                            this.target_tcp_peer = None;
                                        } else {
                                            this.target_tcp_peer = match &this.target_tcp_peer {
                                                None => Some(peers[0].clone()),
                                                Some(cur) => {
                                                    let idx = peers.iter().position(|p| p == cur);
                                                    match idx {
                                                        Some(i) if i + 1 < peers.len() => Some(peers[i + 1].clone()),
                                                        _ => None,
                                                    }
                                                }
                                            };
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when_some(active_target_peer, |sub, peer_to_kick| {
                                sub.child(
                                    Button::new(("tcp-peer-kick", id_base))
                                        .xsmall()
                                        .danger()
                                        .label("踢出")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(sid) = *this.net_session_id.lock().unwrap() {
                                                match this.backend.network.kick_peer(sid, peer_to_kick.clone()) {
                                                    Ok(()) => {
                                                        this.target_tcp_peer = None;
                                                        this.backend.notify_info(format!("已断开客户端 {}", peer_to_kick));
                                                    }
                                                    Err(e) => this.backend.notify_warn(e),
                                                }
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                        })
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
                    .when(self.transport == SessionTransport::Serial, |this| {
                        this.child(div().w(px(1.)).h(px(16.)).bg(border))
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
                            )
                    }),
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
                        let vis_len = self.cached_filtered_logs.lock().unwrap().len();
                        let regex_err = self.last_regex_err.lock().unwrap().clone();
                        this.when_some(regex_err, |el, _| {
                            el.child(Tag::danger().xsmall().child("正则语法错误"))
                        })
                        .when(vis_len > 0, |el| {
                            el.child(Tag::info().xsmall().child(format!("{}/{}", (self.search_match_idx % vis_len) + 1, vis_len)))
                        })
                        .child(
                            Button::new(("flt-prev", id_base))
                                .xsmall()
                                .ghost()
                                .label("▲")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let total = this.cached_filtered_logs.lock().unwrap().len();
                                    if total == 0 {
                                        return;
                                    }
                                    this.search_match_idx = (this.search_match_idx + total - 1) % total;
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
                                    let total = this.cached_filtered_logs.lock().unwrap().len();
                                    if total == 0 {
                                        return;
                                    }
                                    this.search_match_idx = (this.search_match_idx + 1) % total;
                                    this.log_scroll_handle.scroll_to_item(this.search_match_idx, ScrollStrategy::Center);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(self.selected_range.is_some(), |this| {
                        this.child(
                            Button::new(("cp-sel", id_base))
                                .xsmall()
                                .primary()
                                .icon(IconName::Copy)
                                .label("复制选中")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selected_logs(false, false, cx);
                                })),
                        )
                    })
                    .child(div().w(px(122.)).child(Select::new(&self.rx_framing_select).xsmall()))
                    .child({
                        let b = Button::new(("wrap-tog", id_base))
                            .xsmall()
                            .label(if self.word_wrap { "换行:开" } else { "换行" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.word_wrap = !this.word_wrap;
                                cx.notify();
                            }));
                        if self.word_wrap { b.primary() } else { b.ghost() }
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
                        let cur_enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                        let b = Button::new(("enc-tog", id_base))
                            .xsmall()
                            .label(cur_enc.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = TextEncoding::from_u8(this.text_encoding.load(Ordering::Relaxed)).next();
                                this.text_encoding.store(next as u8, Ordering::Relaxed);
                                this.backend.notify_info(format!("串口文本解码已切换为 {}", next.label()));
                                cx.notify();
                            }));
                        if cur_enc != TextEncoding::Utf8 { b.primary() } else { b.ghost() }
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
                        let b = Button::new(("keep", id_base))
                            .xsmall()
                            .label(if self.keep_input { "保留输入" } else { "Shell模式" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keep_input = !this.keep_input;
                                this.persist_serial_prefs();
                                cx.notify();
                            }));
                        if self.keep_input { b.primary() } else { b.ghost() }
                    })
                    .child({
                        let b = Button::new(("clr-open", id_base))
                            .xsmall()
                            .label(if self.clear_on_open { "打开清屏:开" } else { "打开清屏:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_on_open = !this.clear_on_open;
                                this.persist_serial_prefs();
                                cx.notify();
                            }));
                        if self.clear_on_open { b.primary() } else { b.ghost() }
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(("send-file-mode", id_base))
                            .xsmall()
                            .ghost()
                            .label(self.file_send_mode.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.file_send_mode = this.file_send_mode.next();
                                cx.notify();
                            })),
                    )
                    .when_some(self.file_transfer_status.clone(), |this, st| {
                        this.child(Tag::info().xsmall().child(st))
                    })
                    .when(self.file_transfer_cancel.is_some(), |this| {
                        this.child(
                            Button::new(("cancel-file", id_base))
                                .xsmall()
                                .danger()
                                .label("取消传输")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(ref c) = this.file_transfer_cancel {
                                        c.store(true, Ordering::Relaxed);
                                    }
                                    this.file_transfer_status = Some("正在取消...".into());
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new(("send-file", id_base))
                            .xsmall()
                            .ghost()
                            .disabled(self.file_transfer_cancel.is_some())
                            .label("发文件")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.is_connected.load(Ordering::Relaxed) {
                                    this.backend.notify_warn("请先连接串口或网络会话后再发送文件");
                                    return;
                                }
                                let mode = this.file_send_mode;
                                let transport = this.transport;
                                if matches!(mode, FileSendMode::XmodemCrc | FileSendMode::Ymodem1k)
                                    && transport != SessionTransport::Serial
                                {
                                    this.backend.notify_warn("XMODEM/YMODEM 握手传输仅支持串口会话模式");
                                    return;
                                }
                                let port_opt = this.ports.get(this.selected_port_idx).map(|p| p.port_name.clone());
                                let net_sid_opt = *this.net_session_id.lock().unwrap();
                                let net_tx = this.net_tx_sender.lock().unwrap().clone();
                                let serial = this.backend.serial.clone();
                                let network = this.backend.network.clone();
                                let backend = this.backend.clone();
                                let cancel = Arc::new(AtomicBool::new(false));
                                let progress_arc = Arc::clone(&this.file_transfer_progress);
                                *progress_arc.lock().unwrap() = Some("选择文件...".into());
                                this.file_transfer_cancel = Some(Arc::clone(&cancel));
                                this.file_transfer_status = Some("选择文件...".into());
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let progress_bg = Arc::clone(&progress_arc);
                                    let result: Option<Result<(String, usize, usize), String>> = cx
                                        .background_executor()
                                        .spawn(async move {
                                            let p = rfd::FileDialog::new()
                                                .add_filter("Script / Binary", &["txt", "bin", "hex", "log", "at"])
                                                .pick_file()?;
                                            let name = p
                                                .file_name()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or("file")
                                                .to_string();
                                            let data = match std::fs::read(&p) {
                                                Ok(d) => d,
                                                Err(e) => return Some(Err(format!("读取文件失败: {}", e))),
                                            };
                                            match mode {
                                                FileSendMode::RawPaced => {
                                                    let total_pkts = (data.len() + 255) / 256;
                                                    let mut total_wire = 0usize;
                                                    let mut packets = 0usize;
                                                    for chunk in data.chunks(256) {
                                                        if cancel.load(Ordering::Relaxed) {
                                                            return Some(Err("用户已取消发送".into()));
                                                        }
                                                        let res = if transport == SessionTransport::Serial {
                                                            match port_opt.as_deref() {
                                                                Some(port) => serial.send(port, chunk).map(|_| ()),
                                                                None => Err("未选择串口".into()),
                                                            }
                                                        } else if let Some(sid) = net_sid_opt {
                                                            network.send(sid, chunk.to_vec())
                                                        } else if let Some(ref tx) = net_tx {
                                                            tx.try_send(chunk.to_vec()).map_err(|e| e.to_string())
                                                        } else {
                                                            Err("网络发送通道未就绪".into())
                                                        };
                                                        if let Err(e) = res {
                                                            return Some(Err(e));
                                                        }
                                                        total_wire += chunk.len();
                                                        packets += 1;
                                                        if packets % 4 == 0 || packets == total_pkts {
                                                            *progress_bg.lock().unwrap() = Some(format!(
                                                                "Raw {}/{} ({}B)",
                                                                packets, total_pkts, total_wire
                                                            ));
                                                        }
                                                        std::thread::sleep(Duration::from_millis(2));
                                                    }
                                                    Some(Ok((name, total_wire, packets)))
                                                }
                                                FileSendMode::XmodemCrc | FileSendMode::Ymodem1k => {
                                                    let Some(port) = port_opt.as_deref() else {
                                                        return Some(Err("未选择串口".into()));
                                                    };
                                                    let use_ymodem = mode == FileSendMode::Ymodem1k;
                                                    let proto_lbl = if use_ymodem { "YMODEM" } else { "XMODEM" };
                                                    *progress_bg.lock().unwrap() = Some(format!("{} 等待握手...", proto_lbl));
                                                    let mut last_blocks = 0usize;
                                                    match serial.transfer_xmodem_ymodem(
                                                        port,
                                                        &name,
                                                        &data,
                                                        use_ymodem,
                                                        Arc::clone(&cancel),
                                                        Duration::from_secs(15),
                                                        |done, tot, msg| {
                                                            last_blocks = done;
                                                            *progress_bg.lock().unwrap() = Some(if tot > 0 {
                                                                format!("{} {}/{}", proto_lbl, done, tot)
                                                            } else {
                                                                format!("{} {}", proto_lbl, msg)
                                                            });
                                                        },
                                                    ) {
                                                        Ok(bytes_sent) => Some(Ok((name, bytes_sent, last_blocks))),
                                                        Err(e) => Some(Err(e)),
                                                    }
                                                }
                                            }
                                        })
                                        .await;
                                    *progress_arc.lock().unwrap() = None;
                                    let _ = view.update(cx, |v, cx| {
                                        v.file_transfer_cancel = None;
                                        v.file_transfer_status = None;
                                        if let Some(res) = result {
                                            match res {
                                                Ok((name, wire_bytes, pkts)) => {
                                                    v.tx_bytes += wire_bytes;
                                                    v.push_sys_log(format!(
                                                        "已通过 {} 模式握手校验发送 `{}` ({} 包 / {} B)",
                                                        mode.label(),
                                                        name,
                                                        pkts,
                                                        wire_bytes
                                                    ));
                                                    backend.notify_success(format!(
                                                        "{} 握手发送完成: {} ({} B)",
                                                        mode.label(),
                                                        name,
                                                        wire_bytes
                                                    ));
                                                }
                                                Err(e) => {
                                                    v.push_sys_log(format!("文件发送失败: {}", e));
                                                    backend.notify_error(e);
                                                }
                                            }
                                        }
                                        cx.notify();
                                    });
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
                                {
                                    let mut st = this.rx_stream_state.lock().unwrap();
                                    st.open_raw.clear();
                                    st.last_rx_ts_ms = 0;
                                }
                                this.frozen_logs.clear();
                                this.tty_buffer.lock().unwrap().clear();
                                this.selected_range = None;
                                this.context_menu_row = None;
                                this.rx_bytes.store(0, Ordering::Relaxed);
                                this.tx_bytes = 0;
                                this.log_seq.fetch_add(1, Ordering::Relaxed);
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
            // Main body: Virtual-Scrolled Terminal Viewport + Right Drawer (drag-resize hoisted to parent)
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if this.drawer_resizing {
                            let dx = this.drawer_resize_start_x - f32::from(ev.position.x);
                            this.drawer_width_px = (this.drawer_resize_start_w + dx).clamp(220.0, 480.0);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                        if this.drawer_resizing {
                            let moved = (this.drawer_resize_start_x - f32::from(ev.position.x)).abs();
                            this.drawer_resizing = false;
                            if moved < 4.0 {
                                this.toggle_drawer_collapse(cx);
                            }
                            cx.notify();
                        }
                    }))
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
                            .cursor_col_resize()
                            .border_l_1()
                            .border_color(border)
                            .bg(card_bg)
                            .hover(move |s| s.bg(primary.opacity(0.18)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                if this.drawer != RightDrawer::None {
                                    this.drawer_resizing = true;
                                    this.drawer_resize_start_x = f32::from(ev.position.x);
                                    this.drawer_resize_start_w = this.drawer_width_px;
                                } else {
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
        let mcp_shared = backend.bridge.is_mcp_shared();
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
            mcp_shared,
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

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.pane.update(cx, |p, cx| p.reload_from_config(cfg, cx));
        }
        cx.notify();
    }

    pub fn active_connection_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.is_connected.load(Ordering::Relaxed))
            .count()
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

    #[test]
    fn text_encoding_decodes_gbk_and_latin1_cleanly() {
        // "中文" in GBK is [0xD6, 0xD0, 0xCE, 0xC4]
        let gbk_bytes = [0xD6u8, 0xD0, 0xCE, 0xC4];
        assert_eq!(TextEncoding::Gbk.decode_bytes(&gbk_bytes), "中文");
        assert_eq!(TextEncoding::Latin1.decode_bytes(&[0x41, 0xE9]), "Aé");
        assert_eq!(TextEncoding::Utf8.decode_bytes(b"OK"), "OK");
    }

    #[test]
    fn inline_search_highlights_split_plain_and_regex() {
        let pieces = split_search_highlights("ERR: fault at 0x10", "fault", None);
        assert_eq!(pieces, vec![("ERR: ".into(), false), ("fault".into(), true), (" at 0x10".into(), false)]);
        let re = Regex::new("(?i)0x[0-9a-f]+").unwrap();
        let re_pieces = split_search_highlights("PC=0x08001234!", "0x[0-9a-f]+", Some(&re));
        assert_eq!(re_pieces, vec![("PC=".into(), false), ("0x08001234".into(), true), ("!".into(), false)]);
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
                                        this.backend.bridge.set_mcp_shared(this.mcp_shared);
                                        this.backend.notify_info(if this.mcp_shared {
                                            "已开启 MCP 串口共享桥：AI Agent 可协同读写当前已打开串口"
                                        } else {
                                            "已切换为独占锁定：拒绝外部 MCP 写入当前串口"
                                        });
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

#[cfg(test)]
mod serial_rx_framing_tests {
    use super::*;

    #[test]
    fn rx_by_newline_never_breaks_single_byte_chunks_without_lf() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        for (i, ch) in [b"1", b"2", b"3", b"4"].iter().enumerate() {
            let done = ingest_rx_bytes(
                &mut logs,
                &mut st,
                RxFramingMode::ByNewline,
                TextEncoding::Utf8,
                *ch,
                1000 + i as u64 * 10,
                &last_ts,
            );
            assert!(done.is_empty());
        }
        assert_eq!(logs.len(), 1, "Must remain 1 single line when no \\n received");
        assert_eq!(logs[0].text.as_ref(), "1234");
        assert_eq!(logs[0].raw.as_ref(), b"1234");
        assert_eq!(logs[0].timestamp_ms, 1000, "Must keep first-byte timestamp");
        assert!(!logs[0].closed);

        // Split \r and \n across two chunks, followed by another line
        let d1 = ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByNewline, TextEncoding::Utf8, b"\r", 1050, &last_ts);
        assert!(d1.is_empty());
        assert_eq!(logs.len(), 1);
        let d2 = ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByNewline, TextEncoding::Utf8, b"\nOK\n", 1060, &last_ts);
        assert_eq!(d2.len(), 2);
        assert_eq!(d2[0].0, "1234");
        assert_eq!(d2[1].0, "OK");
        assert_eq!(logs.len(), 2);
        assert!(logs[0].closed);
        assert!(logs[1].closed);
        assert_eq!(logs[0].raw.as_ref(), b"1234\r\n");
    }

    #[test]
    fn rx_by_newline_reassembles_split_utf8_and_multiline_chunks() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        let cn = "中文测试\r\n第二行".as_bytes();
        // Split right inside 3-byte UTF-8 sequence of '中'
        ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByNewline, TextEncoding::Utf8, &cn[..2], 2000, &last_ts);
        let done = ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByNewline, TextEncoding::Utf8, &cn[2..], 2005, &last_ts);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, "中文测试");
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].text.as_ref(), "中文测试");
        assert_eq!(logs[1].text.as_ref(), "第二行");
        assert!(!logs[1].closed);
    }

    #[test]
    fn rx_by_timeout_merges_fast_fragments_and_splits_after_gap() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByTimeout30ms, TextEncoding::Utf8, &[0xAA, 0x55], 100, &last_ts);
        ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByTimeout30ms, TextEncoding::Utf8, &[0x01, 0x02], 112, &last_ts);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].raw.as_ref(), &[0xAA, 0x55, 0x01, 0x02]);

        let done = ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::ByTimeout30ms, TextEncoding::Utf8, &[0xBB, 0x66], 200, &last_ts);
        assert_eq!(done.len(), 1);
        assert_eq!(logs.len(), 2);
        assert!(logs[0].closed);
        assert_eq!(logs[1].raw.as_ref(), &[0xBB, 0x66]);
    }

    #[test]
    fn rx_continuous_never_splits_on_lf_or_timeout() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::Continuous, TextEncoding::Utf8, b"A\nB", 100, &last_ts);
        ingest_rx_bytes(&mut logs, &mut st, RxFramingMode::Continuous, TextEncoding::Utf8, b"C\r\nD", 500, &last_ts);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].raw.as_ref(), b"A\nBC\r\nD");
        assert!(!logs[0].closed);
    }
}
