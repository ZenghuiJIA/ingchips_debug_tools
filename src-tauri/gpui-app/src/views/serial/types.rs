use gpui::{rgb, Hsla};
use hil_desktop_core::{
    checksum::ChecksumAlgo,
    serial::{CustomProtoFieldKind, SerialFraming},
    PersistedCommandGroupItem, PersistedControlWidget, PersistedHighlightRule, SerialDataBits,
    TxEol, TxFormat,
};
use regex::Regex;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const MAX_LOG_LINES: usize = 20_000;
pub(crate) const MAX_SINGLE_LINE_BYTES: usize = 4096;
pub(crate) const RX_TIMEOUT_FRAME_MS: u64 = 30;
pub(crate) const MINI_WAVE_COLORS: [u32; 4] = [0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e];
pub(crate) const MINI_WAVE_POINTS: usize = 160;
pub(crate) const REPEAT_INTERVALS_MS: [u64; 4] = [100, 250, 500, 1000];
pub(crate) const REPEAT_LABELS: [&str; 4] = ["100ms", "250ms", "500ms", "1s"];

pub(crate) const BAUD_PRESETS: [(&str, u32); 13] = [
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

/// Orthogonal Dimension 1: How raw incoming byte chunks across Serial / TCP / UDP / RTT
/// are assembled into logical `LogEntry` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RxFramingMode {
    ByNewline = 0,
    ByTimeout30ms = 1,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileSendMode {
    RawPaced,
    XmodemCrc,
    Ymodem1k,
}

impl FileSendMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::RawPaced => "RAW 流",
            Self::XmodemCrc => "XMODEM-CRC",
            Self::Ymodem1k => "YMODEM-1K",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::RawPaced => Self::XmodemCrc,
            Self::XmodemCrc => Self::Ymodem1k,
            Self::Ymodem1k => Self::RawPaced,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    Single,
    Horizontal,
    Vertical,
}

impl SplitMode {
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Single => "Single",
            Self::Horizontal => "Horizontal",
            Self::Vertical => "Vertical",
        }
    }

    pub fn from_config_str(s: &str) -> Self {
        match s.trim() {
            "Horizontal" => Self::Horizontal,
            "Vertical" => Self::Vertical,
            _ => Self::Single,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransport {
    Serial = 0,
    TcpClient = 1,
    TcpServer = 2,
    Udp = 3,
    Rtt = 4,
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
pub enum RightDrawer {
    None,
    ControlPad,
    Protocol,
    CommandGroup,
    Triggers,
    Modbus,
    IngFlash,
}

impl RightDrawer {
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::ControlPad => "ControlPad",
            Self::Protocol => "Protocol",
            Self::CommandGroup => "CommandGroup",
            Self::Triggers => "Triggers",
            Self::Modbus => "Modbus",
            Self::IngFlash => "IngFlash",
        }
    }

    pub fn from_config_str(s: &str) -> Self {
        match s.trim() {
            "ControlPad" => Self::ControlPad,
            "Protocol" => Self::Protocol,
            "CommandGroup" => Self::CommandGroup,
            "Triggers" => Self::Triggers,
            "Modbus" => Self::Modbus,
            "IngFlash" => Self::IngFlash,
            _ => Self::None,
        }
    }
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
    pub toggle_on: String,
    pub toggle_off: String,
    pub send_hex: bool,
}

impl ControlWidget {
    pub fn from_persisted(w: &PersistedControlWidget) -> Self {
        Self {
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
            step: if w.step.abs() < 1e-9 { 1.0 } else { w.step.abs() },
            unit: String::new(),
            toggle_on: if w.toggle_on.is_empty() { "1".into() } else { w.toggle_on.clone() },
            toggle_off: if w.toggle_off.is_empty() { "0".into() } else { w.toggle_off.clone() },
            send_hex: w.send_hex,
        }
    }

    pub fn to_persisted(&self, id: u64) -> PersistedControlWidget {
        PersistedControlWidget {
            id,
            name: self.name.clone(),
            kind: match self.kind {
                ControlWidgetKind::Switch => "Toggle".into(),
                ControlWidgetKind::Slider => "Slider".into(),
                ControlWidgetKind::Number => "Number".into(),
                ControlWidgetKind::Button => "Button".into(),
            },
            template: self.template.clone(),
            value: self.value,
            min: self.min,
            max: self.max,
            step: self.step,
            toggle_on: self.toggle_on.clone(),
            toggle_off: self.toggle_off.clone(),
            send_hex: self.send_hex,
        }
    }

    pub fn snap_value(&self, raw_val: f64) -> f64 {
        let clamped = raw_val.clamp(self.min, self.max);
        let step = self.step.abs();
        if step > 1e-9 {
            let steps = ((clamped - self.min) / step).round();
            (self.min + steps * step).clamp(self.min, self.max)
        } else {
            clamped
        }
    }

    pub fn format_value(&self) -> String {
        let step_fract = self.step.fract().abs();
        let val_fract = self.value.fract().abs();
        if step_fract < 1e-6 && val_fract < 1e-6 {
            format!("{:.0}", self.value)
        } else if (self.step * 10.0).fract().abs() < 1e-5 && (self.value * 10.0).fract().abs() < 1e-5 {
            format!("{:.1}", self.value)
        } else {
            format!("{:.2}", self.value)
        }
    }

    pub fn render_command(&self) -> String {
        let val_str = match self.kind {
            ControlWidgetKind::Switch => {
                if self.value != 0.0 {
                    self.toggle_on.clone()
                } else {
                    self.toggle_off.clone()
                }
            }
            _ => self.format_value(),
        };
        self.template.replace("{{val}}", &val_str)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CommandPresetItem {
    pub name: String,
    pub payload: String,
    pub format: TxFormat,
    pub eol: TxEol,
    pub delay_ms: u32,
}

impl CommandPresetItem {
    pub(crate) fn from_persisted(it: &PersistedCommandGroupItem) -> Self {
        let upper = it.mode.trim().to_ascii_uppercase();
        let (format, eol) = match upper.as_str() {
            "HEX" => (TxFormat::Hex, TxEol::None),
            "LF" => (TxFormat::Ascii, TxEol::Lf),
            "CR" => (TxFormat::Ascii, TxEol::Cr),
            "RAW" | "NONE" => (TxFormat::Ascii, TxEol::None),
            _ => (TxFormat::Ascii, TxEol::Crlf),
        };
        Self {
            name: it.name.clone(),
            payload: it.payload.clone(),
            format,
            eol,
            delay_ms: it.delay_ms,
        }
    }

    pub(crate) fn to_persisted(&self) -> PersistedCommandGroupItem {
        let mode = match self.format {
            TxFormat::Hex => "HEX",
            TxFormat::Ascii => match self.eol {
                TxEol::Lf => "LF",
                TxEol::Cr => "CR",
                TxEol::None => "RAW",
                TxEol::Crlf => "CRLF",
            },
        };
        PersistedCommandGroupItem {
            name: self.name.clone(),
            payload: self.payload.clone(),
            mode: mode.into(),
            delay_ms: self.delay_ms,
        }
    }

    pub(crate) fn badge_label(&self) -> &'static str {
        match self.format {
            TxFormat::Hex => "HEX",
            TxFormat::Ascii => match self.eol {
                TxEol::Crlf => "ASCII+CRLF",
                TxEol::Lf => "ASCII+LF",
                TxEol::Cr => "ASCII+CR",
                TxEol::None => "ASCII(RAW)",
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct CustomTriggerRule {
    pub keyword: String,
    pub reply: String,
    pub enabled: bool,
}

#[derive(Clone)]
pub(crate) struct CompiledHighlightRule {
    pub keyword_lower: String,
    pub regex: Option<Regex>,
    pub color: Hsla,
}

pub(crate) fn compile_highlight_rules(rules: &[PersistedHighlightRule]) -> Vec<CompiledHighlightRule> {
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

pub(crate) fn match_compiled_highlight_color(text: &str, rules: &[CompiledHighlightRule]) -> Option<Hsla> {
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

#[cfg(test)]
pub(crate) fn match_highlight_color(text: &str, rules: &[PersistedHighlightRule]) -> Option<Hsla> {
    let compiled = compile_highlight_rules(rules);
    match_compiled_highlight_color(text, &compiled)
}

pub(crate) fn match_log_filter(
    text: &str,
    query: &str,
    use_regex: bool,
    compiled: Option<&Regex>,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if use_regex {
        compiled.map_or(false, |re| re.is_match(text))
    } else {
        text.to_lowercase().contains(&query.to_lowercase())
    }
}

pub(crate) fn split_search_highlights(
    text: &str,
    query: &str,
    regex_opt: Option<&Regex>,
) -> Vec<(String, bool)> {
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
    let q_lower = query.to_lowercase();
    let t_lower = text.to_lowercase();
    if t_lower.len() != text.len() {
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

pub(crate) fn parse_custom_baud(raw: &str) -> Option<u32> {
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

pub(crate) fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn format_hms_ms(ts_ms: u64) -> String {
    let day_ms = ts_ms % 86_400_000;
    let hours = day_ms / 3_600_000;
    let mins = (day_ms % 3_600_000) / 60_000;
    let secs = (day_ms % 60_000) / 1_000;
    let ms = day_ms % 1_000;
    format!("{:02}:{:02}:{:02}.{:03}", hours, mins, secs, ms)
}

/// Format accurate framing label reflecting actual `data_bits` (e.g. `7E1` instead of contradictory `8E1`).
pub(crate) fn format_framing_label(data_bits: SerialDataBits, framing: SerialFraming) -> String {
    let bits = data_bits.as_u8();
    let suffix = match framing {
        SerialFraming::N81 => "N1",
        SerialFraming::E81 => "E1",
        SerialFraming::O81 => "O1",
        SerialFraming::N82 => "N2",
    };
    format!("{}{}", bits, suffix)
}

pub(crate) fn framing_items_for_databits(data_bits: SerialDataBits) -> Vec<String> {
    [
        SerialFraming::N81,
        SerialFraming::E81,
        SerialFraming::O81,
        SerialFraming::N82,
    ]
    .into_iter()
    .map(|f| format_framing_label(data_bits, f))
    .collect()
}

pub(crate) fn parse_dynamic_framing(label: &str) -> SerialFraming {
    let up = label.trim().to_ascii_uppercase();
    if up.ends_with("E1") {
        SerialFraming::E81
    } else if up.ends_with("O1") {
        SerialFraming::O81
    } else if up.ends_with("N2") {
        SerialFraming::N82
    } else {
        SerialFraming::from_label(&up)
    }
}

pub(crate) fn parse_checksum_algo(s: &str) -> ChecksumAlgo {
    match s.trim().to_ascii_uppercase().as_str() {
        "SUM8" => ChecksumAlgo::Sum8,
        "XOR8" => ChecksumAlgo::Xor8,
        "CRC16-MODBUS" | "CRC16MODBUS" => ChecksumAlgo::Crc16Modbus,
        "CRC16-CCITT" | "CRC16CCITT" => ChecksumAlgo::Crc16Ccitt,
        "CRC32" => ChecksumAlgo::Crc32,
        _ => ChecksumAlgo::None,
    }
}

pub(crate) fn next_checksum_algo(a: ChecksumAlgo) -> ChecksumAlgo {
    match a {
        ChecksumAlgo::None => ChecksumAlgo::Sum8,
        ChecksumAlgo::Sum8 => ChecksumAlgo::Xor8,
        ChecksumAlgo::Xor8 => ChecksumAlgo::Crc16Modbus,
        ChecksumAlgo::Crc16Modbus => ChecksumAlgo::Crc16Ccitt,
        ChecksumAlgo::Crc16Ccitt => ChecksumAlgo::Crc32,
        ChecksumAlgo::Crc32 => ChecksumAlgo::None,
    }
}

pub(crate) fn format_proto_value(val: f64, kind: CustomProtoFieldKind) -> String {
    match kind {
        CustomProtoFieldKind::Bool => {
            if val != 0.0 {
                "1".into()
            } else {
                "0".into()
            }
        }
        CustomProtoFieldKind::F32Le => {
            if val.fract().abs() < 1e-6 {
                format!("{:.1}", val)
            } else {
                let s = format!("{:.4}", val);
                s.trim_end_matches('0').trim_end_matches('.').to_string()
            }
        }
        _ => format!("{:.0}", val),
    }
}
