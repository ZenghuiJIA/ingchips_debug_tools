use crate::checksum::{append_checksum, parse_hex_bytes, ChecksumAlgo};
use crate::event_bus::{BackendEvent, EventBus, SerialRxEvent, WaveformPoint, WaveformPointsEvent};
use serde::{Deserialize, Serialize};
use serialport::{SerialPort, SerialPortType};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AUTO_LOG_MAX_BYTES_PER_FILE: u64 = 50 * 1024 * 1024; // 50 MiB rotation
const AUTO_LOG_MAX_ROTATIONS: usize = 5;
const CAPTURE_JOURNAL_CAPACITY: usize = 2048;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum DeviceKind {
    Daplink,
    JLink,
    Generic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortInfo {
    pub port_name: String,
    pub description: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial_number: Option<String>,
    pub is_daplink: bool,
    pub device_kind: DeviceKind,
}

impl PortInfo {
    pub fn display_label(&self) -> String {
        let badge = match self.device_kind {
            DeviceKind::Daplink => "[DAPLink]",
            DeviceKind::JLink => "[J-Link CDC]",
            DeviceKind::Generic => "[UART]",
        };
        format!("{} {} {}", badge, self.port_name, self.description)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialFraming {
    N81,
    E81,
    O81,
    N82,
}

impl SerialFraming {
    pub fn label(self) -> &'static str {
        match self {
            Self::N81 => "8N1",
            Self::E81 => "8E1",
            Self::O81 => "8O1",
            Self::N82 => "8N2",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::N81 => Self::E81,
            Self::E81 => Self::O81,
            Self::O81 => Self::N82,
            Self::N82 => Self::N81,
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "8E1" | "E81" => Self::E81,
            "8O1" | "O81" => Self::O81,
            "8N2" | "N82" => Self::N82,
            _ => Self::N81,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialDataBits {
    Five,
    Six,
    Seven,
    Eight,
}

impl SerialDataBits {
    pub fn label(self) -> &'static str {
        match self {
            Self::Five => "5 bit",
            Self::Six => "6 bit",
            Self::Seven => "7 bit",
            Self::Eight => "8 bit",
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Five => 5,
            Self::Six => 6,
            Self::Seven => 7,
            Self::Eight => 8,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            5 => Self::Five,
            6 => Self::Six,
            7 => Self::Seven,
            _ => Self::Eight,
        }
    }

    pub fn to_serialport(self) -> serialport::DataBits {
        match self {
            Self::Five => serialport::DataBits::Five,
            Self::Six => serialport::DataBits::Six,
            Self::Seven => serialport::DataBits::Seven,
            Self::Eight => serialport::DataBits::Eight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialFlowControl {
    None,
    Hardware,
    Software,
}

impl SerialFlowControl {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Hardware => "RTS/CTS",
            Self::Software => "XON/XOFF",
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "RTS/CTS" | "HARDWARE" | "HW" => Self::Hardware,
            "XON/XOFF" | "SOFTWARE" | "SW" => Self::Software,
            _ => Self::None,
        }
    }

    pub fn to_serialport(self) -> serialport::FlowControl {
        match self {
            Self::None => serialport::FlowControl::None,
            Self::Hardware => serialport::FlowControl::Hardware,
            Self::Software => serialport::FlowControl::Software,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SerialOpenOptions {
    pub baud_rate: u32,
    pub data_bits: SerialDataBits,
    pub framing: SerialFraming,
    pub flow_control: SerialFlowControl,
    pub is_daplink: bool,
}

impl Default for SerialOpenOptions {
    fn default() -> Self {
        Self {
            baud_rate: 115200,
            data_bits: SerialDataBits::Eight,
            framing: SerialFraming::N81,
            flow_control: SerialFlowControl::None,
            is_daplink: false,
        }
    }
}

/// Real-time crash-safe buffered serial logger with automatic 50 MiB x 5 rotation
/// and explicit I/O error reporting (never silently drops full-line data).
pub struct AutoLogger {
    writer: Option<BufWriter<File>>,
    path: Option<PathBuf>,
    bytes_written: u64,
    current_file_bytes: u64,
    pending_since_flush: usize,
    last_flush: Instant,
    last_rotate_fail: Option<Instant>,
    last_error: Option<String>,
}

impl Default for AutoLogger {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoLogger {
    pub fn new() -> Self {
        Self {
            writer: None,
            path: None,
            bytes_written: 0,
            current_file_bytes: 0,
            pending_since_flush: 0,
            last_flush: Instant::now(),
            last_rotate_fail: None,
            last_error: None,
        }
    }

    pub fn start(&mut self, path: PathBuf) -> Result<(), String> {
        self.stop();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建日志目录失败: {}", e))?;
        }
        let existing_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("打开实时日志文件失败: {}", e))?;
        self.writer = Some(BufWriter::with_capacity(16384, file));
        self.path = Some(path);
        self.bytes_written = 0;
        self.current_file_bytes = existing_len;
        self.pending_since_flush = 0;
        self.last_flush = Instant::now();
        self.last_rotate_fail = None;
        self.last_error = None;
        Ok(())
    }

    fn rotated_path(base_path: &Path, idx: usize) -> PathBuf {
        let mut s = base_path.as_os_str().to_os_string();
        s.push(format!(".{}", idx));
        PathBuf::from(s)
    }

    fn rotate_if_needed(&mut self) {
        if self.current_file_bytes < AUTO_LOG_MAX_BYTES_PER_FILE {
            return;
        }
        if let Some(failed_at) = self.last_rotate_fail {
            if failed_at.elapsed() < Duration::from_secs(10) {
                return;
            }
        }
        let Some(base_path) = self.path.clone() else {
            return;
        };
        if let Some(mut w) = self.writer.take() {
            let _ = w.flush();
        }
        // Test-rename active log first so a Windows file lock never wipes existing .1..5 backups.
        let staging = Self::rotated_path(&base_path, 0);
        if staging.exists() {
            let _ = std::fs::remove_file(&staging);
        }
        if let Err(e) = std::fs::rename(&base_path, &staging) {
            self.last_rotate_fail = Some(Instant::now());
            self.last_error = Some(format!("日志轮转暂缓（目标文件被占用），保留历史备份继续追加: {}", e));
            if let Ok(file) = OpenOptions::new().create(true).append(true).open(&base_path) {
                self.writer = Some(BufWriter::with_capacity(16384, file));
            }
            return;
        }
        // Windows rename fails if destination exists: remove oldest rotation first, then shift safely.
        let oldest = Self::rotated_path(&base_path, AUTO_LOG_MAX_ROTATIONS);
        if oldest.exists() {
            let _ = std::fs::remove_file(&oldest);
        }
        for idx in (1..AUTO_LOG_MAX_ROTATIONS).rev() {
            let from = Self::rotated_path(&base_path, idx);
            let to = Self::rotated_path(&base_path, idx + 1);
            if from.exists() {
                if to.exists() {
                    let _ = std::fs::remove_file(&to);
                }
                if let Err(e) = std::fs::rename(&from, &to) {
                    self.last_error = Some(format!("日志轮转重命名失败 ({:?} -> {:?}): {}", from, to, e));
                }
            }
        }
        let first_rot = Self::rotated_path(&base_path, 1);
        if first_rot.exists() {
            let _ = std::fs::remove_file(&first_rot);
        }
        if let Err(e) = std::fs::rename(&staging, &first_rot) {
            self.last_error = Some(format!("日志轮转归档失败: {}", e));
        }
        self.last_rotate_fail = None;
        match OpenOptions::new().create(true).truncate(true).write(true).open(&base_path) {
            Ok(file) => {
                self.writer = Some(BufWriter::with_capacity(16384, file));
                self.current_file_bytes = 0;
                self.pending_since_flush = 0;
            }
            Err(e) => {
                self.last_error = Some(format!("日志轮转重建文件失败: {}", e));
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.flush();
        }
        self.path = None;
        self.pending_since_flush = 0;
        self.current_file_bytes = 0;
    }

    pub fn is_active(&self) -> bool {
        self.writer.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn write_entry(&mut self, ts_label: &str, dir: &str, text: &str) {
        self.rotate_if_needed();
        let Some(w) = self.writer.as_mut() else {
            return;
        };
        let line = format!("[{}] [{}] {}\n", ts_label, dir, text);
        let bytes = line.as_bytes();
        match w.write_all(bytes) {
            Ok(()) => {
                self.bytes_written = self.bytes_written.saturating_add(bytes.len() as u64);
                self.current_file_bytes = self.current_file_bytes.saturating_add(bytes.len() as u64);
                self.pending_since_flush = self.pending_since_flush.saturating_add(bytes.len());
                if self.pending_since_flush >= 8192
                    || self.last_flush.elapsed() >= Duration::from_millis(500)
                {
                    if let Err(e) = w.flush() {
                        self.last_error = Some(format!("日志刷盘失败: {}", e));
                    }
                    self.pending_since_flush = 0;
                    self.last_flush = Instant::now();
                }
            }
            Err(e) => {
                self.last_error = Some(format!("日志写入失败: {}", e));
            }
        }
    }

    pub fn flush(&mut self) {
        if let Some(w) = self.writer.as_mut() {
            if let Err(e) = w.flush() {
                self.last_error = Some(format!("日志刷盘失败: {}", e));
            }
            self.pending_since_flush = 0;
            self.last_flush = Instant::now();
        }
    }
}

/// Orthogonal outgoing payload format (decoupled from line endings per Stage 1 Option A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxFormat {
    Ascii,
    Hex,
}

impl Default for TxFormat {
    fn default() -> Self {
        Self::Ascii
    }
}

impl TxFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ascii => "ASCII",
            Self::Hex => "HEX",
        }
    }

    pub fn from_label(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("HEX") {
            Self::Hex
        } else {
            Self::Ascii
        }
    }
}

/// Orthogonal line-ending policy applied only when `TxFormat::Ascii` is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxEol {
    Crlf,
    Lf,
    Cr,
    None,
}

impl Default for TxEol {
    fn default() -> Self {
        Self::Crlf
    }
}

impl TxEol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Crlf => "+CRLF",
            Self::Lf => "+LF",
            Self::Cr => "+CR",
            Self::None => "无 (RAW)",
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "+LF" | "LF" => Self::Lf,
            "+CR" | "CR" => Self::Cr,
            "RAW" | "NONE" | "无" | "无 (RAW)" => Self::None,
            _ => Self::Crlf,
        }
    }
}

/// Encode outgoing payload with orthogonal `TxFormat` and `TxEol`.
/// In `TxFormat::Hex`, `eol` is ignored; in `TxFormat::Ascii`, checksum precedes trailing EOL bytes.
pub fn encode_tx_payload(
    input: &str,
    format: TxFormat,
    eol: TxEol,
    checksum: ChecksumAlgo,
) -> Result<Vec<u8>, String> {
    match format {
        TxFormat::Hex => {
            let mut bytes = parse_hex_bytes(input)?;
            append_checksum(&mut bytes, checksum);
            Ok(bytes)
        }
        TxFormat::Ascii => {
            let mut bytes = input.as_bytes().to_vec();
            append_checksum(&mut bytes, checksum);
            match eol {
                TxEol::Crlf => bytes.extend_from_slice(b"\r\n"),
                TxEol::Lf => bytes.push(b'\n'),
                TxEol::Cr => bytes.push(b'\r'),
                TxEol::None => {}
            }
            Ok(bytes)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Crlf,
    Lf,
    Cr,
    Raw,
    Hex,
}

impl LineEnding {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Crlf => "+CRLF",
            Self::Lf => "+LF",
            Self::Cr => "+CR",
            Self::Raw => "RAW",
            Self::Hex => "HEX",
        }
    }
}

/// Encode outgoing command. For text line-endings with checksum, checksum is appended BEFORE
/// the trailing `\r\n`/`\n`/`\r` so embedded line-framed protocols verify the payload cleanly.
pub fn encode_command(input: &str, mode: LineEnding, checksum: ChecksumAlgo) -> Result<Vec<u8>, String> {
    match mode {
        LineEnding::Hex => {
            let mut bytes = parse_hex_bytes(input)?;
            append_checksum(&mut bytes, checksum);
            Ok(bytes)
        }
        LineEnding::Raw => {
            let mut bytes = input.as_bytes().to_vec();
            append_checksum(&mut bytes, checksum);
            Ok(bytes)
        }
        LineEnding::Lf => {
            let mut bytes = input.as_bytes().to_vec();
            append_checksum(&mut bytes, checksum);
            bytes.push(b'\n');
            Ok(bytes)
        }
        LineEnding::Cr => {
            let mut bytes = input.as_bytes().to_vec();
            append_checksum(&mut bytes, checksum);
            bytes.push(b'\r');
            Ok(bytes)
        }
        LineEnding::Crlf => {
            let mut bytes = input.as_bytes().to_vec();
            append_checksum(&mut bytes, checksum);
            bytes.extend_from_slice(b"\r\n");
            Ok(bytes)
        }
    }
}

pub fn parse_telemetry_line(line: &str, timestamp_ms: u64) -> Vec<WaveformPoint> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let mut pts = Vec::new();
            for (k, v) in map {
                if let Some(num) = v.as_f64() {
                    if num.is_finite() {
                        pts.push(WaveformPoint {
                            channel: k,
                            value: num,
                            timestamp_ms,
                        });
                    }
                }
            }
            if !pts.is_empty() {
                return pts;
            }
        }
    }
    // Standard VOFA+ FireWater multi-channel format: `prefix:v1,v2,v3`
    if let Some((prefix_raw, rest_raw)) = trimmed.split_once(':') {
        let prefix = prefix_raw.trim();
        let rest = rest_raw.trim();
        if !prefix.is_empty()
            && prefix.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            && !rest.contains(':')
            && !rest.contains('=')
        {
            let nums: Vec<f64> = rest
                .split(',')
                .map(|s| s.trim().parse::<f64>())
                .take_while(|r| r.as_ref().map(|n| n.is_finite()).unwrap_or(false))
                .filter_map(Result::ok)
                .collect();
            let raw_count = rest.split(',').count();
            if !nums.is_empty() && nums.len() == raw_count {
                if nums.len() == 1 {
                    return vec![WaveformPoint {
                        channel: prefix.to_string(),
                        value: nums[0],
                        timestamp_ms,
                    }];
                }
                return nums
                    .into_iter()
                    .enumerate()
                    .map(|(i, value)| WaveformPoint {
                        channel: format!("{}_{}", prefix, i + 1),
                        value,
                        timestamp_ms,
                    })
                    .collect();
            }
        }
    }
    let mut kv_pts = Vec::new();
    for part in trimmed.split([',', ';', ' ']) {
        let p = part.trim();
        if let Some((k, v)) = p.split_once(':').or_else(|| p.split_once('=')) {
            let key = k.trim();
            if !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
                if let Ok(num) = v.trim().parse::<f64>() {
                    if num.is_finite() {
                        kv_pts.push(WaveformPoint {
                            channel: key.to_string(),
                            value: num,
                            timestamp_ms,
                        });
                    }
                }
            }
        }
    }
    if !kv_pts.is_empty() {
        return kv_pts;
    }
    let parts: Vec<&str> = trimmed.split(',').map(|s| s.trim()).collect();
    if !parts.is_empty() && parts.iter().all(|p| p.parse::<f64>().map(|n| n.is_finite()).unwrap_or(false)) {
        return parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                p.parse::<f64>().ok().map(|v| WaveformPoint {
                    channel: format!("CH{}", i + 1),
                    value: v,
                    timestamp_ms,
                })
            })
            .collect();
    }
    Vec::new()
}

/// Stateless helper kept for backwards compatibility and unit tests.
pub fn parse_justfloat_frames(raw: &[u8], timestamp_ms: u64) -> Vec<WaveformPoint> {
    let mut dec = JustFloatStreamDecoder::new();
    dec.feed(raw, timestamp_ms)
}

/// Stateful VOFA+ JustFloat stream decoder that handles frames split across USB-CDC chunks.
pub struct JustFloatStreamDecoder {
    buf: Vec<u8>,
}

impl Default for JustFloatStreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl JustFloatStreamDecoder {
    const TAIL: [u8; 4] = [0x00, 0x00, 0x80, 0x7F];

    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(512),
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn feed(&mut self, chunk: &[u8], timestamp_ms: u64) -> Vec<WaveformPoint> {
        self.buf.extend_from_slice(chunk);
        if self.buf.len() > 16_384 {
            let keep = 256.min(self.buf.len());
            let drain = self.buf.len() - keep;
            self.buf.drain(..drain);
        }
        let mut pts = Vec::new();
        let mut start = 0usize;
        let mut i = 0usize;
        while i + 4 <= self.buf.len() {
            if self.buf[i..i + 4] == Self::TAIL {
                let payload = &self.buf[start..i];
                if payload.len() >= 4 && payload.len() % 4 == 0 && payload.len() <= 128 {
                    for (ch, fbytes) in payload.chunks_exact(4).enumerate() {
                        let val = f32::from_le_bytes([fbytes[0], fbytes[1], fbytes[2], fbytes[3]]) as f64;
                        if val.is_finite() {
                            pts.push(WaveformPoint {
                                channel: format!("JF{}", ch + 1),
                                value: val,
                                timestamp_ms,
                            });
                        }
                    }
                }
                i += 4;
                start = i;
            } else {
                i += 1;
            }
        }
        if start > 0 {
            self.buf.drain(..start);
        }
        pts
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CustomProtoFieldKind {
    U8,
    I8,
    U16Le,
    I16Le,
    F32Le,
    Bool,
}

impl CustomProtoFieldKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::I8 => "i8",
            Self::U16Le => "u16",
            Self::I16Le => "i16",
            Self::F32Le => "f32",
            Self::Bool => "bool",
        }
    }

    pub fn byte_len(self) -> usize {
        match self {
            Self::U8 | Self::I8 | Self::Bool => 1,
            Self::U16Le | Self::I16Le => 2,
            Self::F32Le => 4,
        }
    }

    pub fn from_config_key(s: &str) -> Self {
        match s.trim() {
            "U8" | "u8" => Self::U8,
            "I8" | "i8" => Self::I8,
            "U16Le" | "u16" => Self::U16Le,
            "I16Le" | "i16" => Self::I16Le,
            "F32Le" | "f32" => Self::F32Le,
            "Bool" | "bool" => Self::Bool,
            _ => Self::U16Le,
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            Self::U8 => "U8",
            Self::I8 => "I8",
            Self::U16Le => "U16Le",
            Self::I16Le => "I16Le",
            Self::F32Le => "F32Le",
            Self::Bool => "Bool",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::U8 => Self::I8,
            Self::I8 => Self::U16Le,
            Self::U16Le => Self::I16Le,
            Self::I16Le => Self::F32Le,
            Self::F32Le => Self::Bool,
            Self::Bool => Self::U8,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CustomProtoField {
    pub name: String,
    pub kind: CustomProtoFieldKind,
    pub value: f64,
}

/// Bidirectional Custom Binary Protocol Schema for both TX encoding & RX telemetry decoding.
#[derive(Debug, Clone)]
pub struct CustomProtocolRxSchema {
    pub enabled: bool,
    pub header: Vec<u8>,
    pub tail: Vec<u8>,
    pub checksum: ChecksumAlgo,
    pub fields: Vec<(String, CustomProtoFieldKind)>,
}

impl CustomProtocolRxSchema {
    pub fn checksum_len(&self) -> usize {
        match self.checksum {
            ChecksumAlgo::None => 0,
            ChecksumAlgo::Sum8 | ChecksumAlgo::Xor8 => 1,
            ChecksumAlgo::Crc16Modbus | ChecksumAlgo::Crc16Ccitt => 2,
            ChecksumAlgo::Crc32 => 4,
        }
    }

    pub fn payload_len(&self) -> usize {
        self.fields.iter().map(|(_, k)| k.byte_len()).sum()
    }

    pub fn frame_len(&self) -> usize {
        self.header.len() + self.payload_len() + self.checksum_len() + self.tail.len()
    }
}

/// Stateful RX unpacker for custom binary protocol frames -> WaveformPoint channels.
pub struct CustomProtocolStreamDecoder {
    buf: Vec<u8>,
}

impl Default for CustomProtocolStreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomProtocolStreamDecoder {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(512),
        }
    }

    pub fn feed(
        &mut self,
        chunk: &[u8],
        schema: &CustomProtocolRxSchema,
        timestamp_ms: u64,
    ) -> Vec<WaveformPoint> {
        self.feed_with_override(chunk, schema, timestamp_ms, false)
    }

    pub fn feed_with_override(
        &mut self,
        chunk: &[u8],
        schema: &CustomProtocolRxSchema,
        timestamp_ms: u64,
        force_enabled: bool,
    ) -> Vec<WaveformPoint> {
        self.feed_extracting_unmatched(chunk, schema, timestamp_ms, force_enabled, false)
            .0
    }

    /// Decode custom binary protocol frames and return `(decoded_points, unmatched_passthrough_bytes)`
    /// so mixed streams in `TelemetryParserMode::Auto` never swallow co-located text/JustFloat data.
    pub fn feed_extracting_unmatched(
        &mut self,
        chunk: &[u8],
        schema: &CustomProtocolRxSchema,
        timestamp_ms: u64,
        force_enabled: bool,
        include_header_crc: bool,
    ) -> (Vec<WaveformPoint>, Vec<u8>) {
        if (!schema.enabled && !force_enabled) || schema.fields.is_empty() || schema.header.is_empty() {
            self.buf.clear();
            return (Vec::new(), chunk.to_vec());
        }
        let frame_len = schema.frame_len();
        if frame_len == 0 || frame_len > 2048 {
            return (Vec::new(), chunk.to_vec());
        }
        self.buf.extend_from_slice(chunk);
        let mut unmatched = Vec::new();
        if self.buf.len() > 16_384 {
            let drain = self.buf.len() - 512;
            unmatched.extend_from_slice(&self.buf[..drain]);
            self.buf.drain(..drain);
        }
        let mut pts = Vec::new();
        let mut cursor = 0usize;
        while cursor + frame_len <= self.buf.len() {
            if &self.buf[cursor..cursor + schema.header.len()] != schema.header.as_slice() {
                unmatched.push(self.buf[cursor]);
                cursor += 1;
                continue;
            }
            let payload_start = cursor + schema.header.len();
            let payload_end = payload_start + schema.payload_len();
            let ck_end = payload_end + schema.checksum_len();
            let frame_end = ck_end + schema.tail.len();
            if !schema.tail.is_empty() && &self.buf[ck_end..frame_end] != schema.tail.as_slice() {
                unmatched.push(self.buf[cursor]);
                cursor += 1;
                continue;
            }
            let payload = &self.buf[payload_start..payload_end];
            if schema.checksum != ChecksumAlgo::None {
                let crc_region = if include_header_crc {
                    &self.buf[cursor..payload_end]
                } else {
                    payload
                };
                let mut expected = crc_region.to_vec();
                append_checksum(&mut expected, schema.checksum);
                let expected_ck = &expected[crc_region.len()..];
                if expected_ck != &self.buf[payload_end..ck_end] {
                    unmatched.push(self.buf[cursor]);
                    cursor += 1;
                    continue;
                }
            }
            // Valid frame! Decode all fields into WaveformPoint channels.
            let mut off = 0usize;
            for (name, kind) in &schema.fields {
                let val_opt = match kind {
                    CustomProtoFieldKind::U8 => Some(payload[off] as f64),
                    CustomProtoFieldKind::I8 => Some(payload[off] as i8 as f64),
                    CustomProtoFieldKind::Bool => Some(if payload[off] != 0 { 1.0 } else { 0.0 }),
                    CustomProtoFieldKind::U16Le => {
                        Some(u16::from_le_bytes([payload[off], payload[off + 1]]) as f64)
                    }
                    CustomProtoFieldKind::I16Le => {
                        Some(i16::from_le_bytes([payload[off], payload[off + 1]]) as f64)
                    }
                    CustomProtoFieldKind::F32Le => {
                        let f = f32::from_le_bytes([
                            payload[off],
                            payload[off + 1],
                            payload[off + 2],
                            payload[off + 3],
                        ]) as f64;
                        if f.is_finite() { Some(f) } else { None }
                    }
                };
                off += kind.byte_len();
                if let Some(v) = val_opt {
                    pts.push(WaveformPoint {
                        channel: format!("P:{}", name),
                        value: v,
                        timestamp_ms,
                    });
                }
            }
            cursor = frame_end;
        }
        // Flush leading unmatched prefix up to potential partial header match at the tail of `self.buf`
        while cursor < self.buf.len() {
            let rem = &self.buf[cursor..];
            let prefix_len = rem.len().min(schema.header.len());
            if schema.header.starts_with(&rem[..prefix_len]) {
                break;
            }
            unmatched.push(self.buf[cursor]);
            cursor += 1;
        }
        if cursor > 0 {
            self.buf.drain(..cursor);
        }
        (pts, unmatched)
    }
}

/// Encode a custom binary protocol frame: [Header] + [Fields...] + [Checksum] + [Tail].
pub fn encode_custom_protocol_frame(
    header_hex: &str,
    fields: &[CustomProtoField],
    checksum: ChecksumAlgo,
    tail_hex: &str,
) -> Result<Vec<u8>, String> {
    encode_custom_protocol_frame_with_options(header_hex, fields, checksum, tail_hex, false)
}

/// Encode a custom binary protocol frame with configurable checksum coverage (`include_header_crc`).
pub fn encode_custom_protocol_frame_with_options(
    header_hex: &str,
    fields: &[CustomProtoField],
    checksum: ChecksumAlgo,
    tail_hex: &str,
    include_header_crc: bool,
) -> Result<Vec<u8>, String> {
    let mut frame = if header_hex.trim().is_empty() {
        Vec::new()
    } else {
        parse_hex_bytes(header_hex)?
    };
    let payload_start = frame.len();
    for f in fields {
        let v = if f.value.is_finite() { f.value } else { 0.0 };
        match f.kind {
            CustomProtoFieldKind::U8 => frame.push(v.clamp(0.0, 255.0) as u8),
            CustomProtoFieldKind::I8 => frame.push(v.clamp(i8::MIN as f64, i8::MAX as f64) as i8 as u8),
            CustomProtoFieldKind::Bool => frame.push(if v != 0.0 { 1 } else { 0 }),
            CustomProtoFieldKind::U16Le => {
                let n = v.clamp(0.0, 65535.0) as u16;
                frame.extend_from_slice(&n.to_le_bytes());
            }
            CustomProtoFieldKind::I16Le => {
                let n = v.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                frame.extend_from_slice(&n.to_le_bytes());
            }
            CustomProtoFieldKind::F32Le => {
                let n = v as f32;
                frame.extend_from_slice(&n.to_le_bytes());
            }
        }
    }
    if checksum != ChecksumAlgo::None {
        let crc_start = if include_header_crc { 0 } else { payload_start };
        let mut ck_data = frame[crc_start..].to_vec();
        let orig_len = ck_data.len();
        append_checksum(&mut ck_data, checksum);
        let ck_bytes = &ck_data[orig_len..];
        frame.extend_from_slice(ck_bytes);
    }
    if !tail_hex.trim().is_empty() {
        let tail = parse_hex_bytes(tail_hex)?;
        frame.extend_from_slice(&tail);
    }
    Ok(frame)
}

// ----------------------------------------------------------------------------
// XMODEM-CRC16 / YMODEM-1K Framing Helpers (Industrial Embedded Bootloader IAP)
// ----------------------------------------------------------------------------

pub fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Build one XMODEM-CRC (128B SOH) or XMODEM-1K / YMODEM (1024B STX) packet.
pub fn build_xmodem_packet(block_num: u8, payload: &[u8], use_1k: bool) -> Vec<u8> {
    let (header, blk_len) = if use_1k { (0x02u8, 1024usize) } else { (0x01u8, 128usize) };
    let mut pkt = Vec::with_capacity(3 + blk_len + 2);
    pkt.push(header);
    pkt.push(block_num);
    pkt.push(!block_num);
    let copy_len = payload.len().min(blk_len);
    pkt.extend_from_slice(&payload[..copy_len]);
    for _ in copy_len..blk_len {
        pkt.push(0x1A); // Standard XMODEM SUB padding
    }
    let crc = crc16_xmodem(&pkt[3..3 + blk_len]);
    pkt.push((crc >> 8) as u8);
    pkt.push((crc & 0xFF) as u8);
    pkt
}

/// Streaming UTF-8 decoder that buffers trailing incomplete multi-byte sequences across serial chunks.
#[derive(Default)]
pub struct Utf8StreamCarry {
    pending: Vec<u8>,
}

impl Utf8StreamCarry {
    pub fn decode(&mut self, incoming: &[u8]) -> String {
        let mut combined;
        let bytes: &[u8] = if self.pending.is_empty() {
            incoming
        } else {
            combined = Vec::with_capacity(self.pending.len() + incoming.len());
            combined.extend_from_slice(&self.pending);
            combined.extend_from_slice(incoming);
            self.pending.clear();
            &combined
        };
        let mut out = String::with_capacity(bytes.len());
        let mut idx = 0usize;
        while idx < bytes.len() {
            match std::str::from_utf8(&bytes[idx..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(e) => {
                    let valid_len = e.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(s) = std::str::from_utf8(&bytes[idx..idx + valid_len]) {
                            out.push_str(s);
                        }
                    }
                    idx += valid_len;
                    if let Some(err_len) = e.error_len() {
                        out.push('\u{FFFD}');
                        idx += err_len;
                    } else {
                        // Incomplete multi-byte sequence at chunk end: save for next chunk
                        self.pending.extend_from_slice(&bytes[idx..]);
                        break;
                    }
                }
            }
        }
        out
    }
}

/// Selectable serial telemetry parser mode (wired from WaveformPlotterView).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TelemetryParserMode {
    Auto = 0,
    FireWater = 1,
    JustFloat = 2,
    CustomBinary = 3,
}

impl TelemetryParserMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::FireWater,
            2 => Self::JustFloat,
            3 => Self::CustomBinary,
            _ => Self::Auto,
        }
    }
}

/// Build YMODEM header block 0 (`filename\0filesize\0` padded with 0x00).
/// Automatically upgrades to 1K STX block when metadata exceeds 128 bytes.
pub fn build_ymodem_header_packet(file_name: &str, file_size: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(file_name.len() + 24);
    data.extend_from_slice(file_name.as_bytes());
    data.push(0);
    data.extend_from_slice(file_size.to_string().as_bytes());
    data.push(0);
    let (hdr, blk_len) = if data.len() > 128 {
        (0x02u8, 1024usize)
    } else {
        (0x01u8, 128usize)
    };
    let mut pkt = Vec::with_capacity(3 + blk_len + 2);
    pkt.push(hdr);
    pkt.push(0x00); // Block 0
    pkt.push(0xFF);
    let copy_len = data.len().min(blk_len.saturating_sub(1));
    pkt.extend_from_slice(&data[..copy_len]);
    for _ in copy_len..blk_len {
        pkt.push(0x00);
    }
    let crc = crc16_xmodem(&pkt[3..3 + blk_len]);
    pkt.push((crc >> 8) as u8);
    pkt.push((crc & 0xFF) as u8);
    pkt
}

/// Build YMODEM standard end-of-batch Block 0 packet (128 all-zero payload bytes + CRC16).
pub fn build_ymodem_empty_trailer_packet() -> Vec<u8> {
    let mut pkt = Vec::with_capacity(3 + 128 + 2);
    pkt.push(0x01); // SOH
    pkt.push(0x00); // Block 0
    pkt.push(0xFF);
    pkt.resize(3 + 128, 0x00);
    let crc = crc16_xmodem(&pkt[3..3 + 128]);
    pkt.push((crc >> 8) as u8);
    pkt.push((crc & 0xFF) as u8);
    pkt
}

// ----------------------------------------------------------------------------
// Shared Serial Capture Journal (for Desktop UI <-> MCP Collaborative Bridge)
// ----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerialJournalEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub port: String,
    pub direction: String, // "RX" | "TX" | "INFO" | "ERROR"
    pub text: String,
    pub hex: String,
    #[serde(default)]
    pub raw_len: usize,
    #[serde(default)]
    pub hex_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerialSnapshotPage {
    pub events: Vec<SerialJournalEntry>,
    pub latest_seq: u64,
    pub gap: bool,
}

#[derive(Default)]
struct CaptureRing {
    next_seq: u64,
    entries: VecDeque<SerialJournalEntry>,
}

impl CaptureRing {
    fn push(&mut self, port: &str, direction: &str, raw: &[u8], text: String, timestamp_ms: u64) -> u64 {
        const MAX_HEX_BYTES: usize = 4096;
        self.next_seq += 1;
        let seq = self.next_seq;
        let hex_truncated = raw.len() > MAX_HEX_BYTES;
        let hex = raw
            .iter()
            .take(MAX_HEX_BYTES)
            .map(|b| format!("{:02X}", b))
            .collect::<Vec<_>>()
            .join(" ");
        self.entries.push_back(SerialJournalEntry {
            seq,
            timestamp_ms,
            port: port.to_string(),
            direction: direction.to_string(),
            text,
            hex,
            raw_len: raw.len(),
            hex_truncated,
        });
        while self.entries.len() > CAPTURE_JOURNAL_CAPACITY {
            self.entries.pop_front();
        }
        seq
    }

    fn snapshot(&self, port_filter: Option<&str>, after: u64, limit: usize) -> SerialSnapshotPage {
        let oldest_seq = self.entries.front().map(|e| e.seq).unwrap_or(self.next_seq + 1);
        let gap = after > 0 && after + 1 < oldest_seq;
        let norm_filter = port_filter.map(normalize_port_key);
        let events: Vec<SerialJournalEntry> = self
            .entries
            .iter()
            .filter(|e| {
                e.seq > after
                    && norm_filter
                        .as_deref()
                        .map(|f| normalize_port_key(&e.port) == f)
                        .unwrap_or(true)
            })
            .take(limit.clamp(1, 500))
            .cloned()
            .collect();
        SerialSnapshotPage {
            events,
            latest_seq: self.next_seq,
            gap,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSessionInfo {
    pub port: String,
    pub baud_rate: u32,
    pub framing: String,
    pub data_bits: u8,
    pub flow_control: String,
    pub is_daplink: bool,
    pub dtr: bool,
    pub rts: bool,
    pub session_id: u64,
}

pub fn normalize_port_key(port_name: &str) -> String {
    let trimmed = port_name.trim();
    #[cfg(windows)]
    {
        let stripped = trimmed.strip_prefix(r"\\.\").unwrap_or(trimmed);
        if stripped.len() >= 4
            && stripped[..3].eq_ignore_ascii_case("COM")
            && stripped[3..].chars().all(|c| c.is_ascii_digit())
        {
            return stripped.to_ascii_uppercase();
        }
        if stripped.eq_ignore_ascii_case("VCOM0") || stripped.eq_ignore_ascii_case("VCOM1") {
            return stripped.to_ascii_uppercase();
        }
        stripped.to_string()
    }
    #[cfg(not(windows))]
    {
        if trimmed.eq_ignore_ascii_case("VCOM0") || trimmed.eq_ignore_ascii_case("VCOM1") {
            return trimmed.to_ascii_uppercase();
        }
        trimmed.to_string()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default)]
pub struct PortTelemetryOverride {
    pub enabled: Option<bool>,
    pub mode: Option<TelemetryParserMode>,
    pub custom_rx_schema: Option<Option<CustomProtocolRxSchema>>,
    pub include_header_crc: Option<bool>,
}

fn resolve_effective_port_telemetry(
    port_key: &str,
    overrides: &Mutex<HashMap<String, PortTelemetryOverride>>,
    global_enabled: &AtomicBool,
    global_mode: &AtomicU8,
    global_schema: &Mutex<Option<CustomProtocolRxSchema>>,
    global_header_crc: &AtomicBool,
) -> (bool, TelemetryParserMode, Option<CustomProtocolRxSchema>, bool) {
    let ov = overrides
        .lock()
        .ok()
        .and_then(|g| g.get(port_key).cloned())
        .unwrap_or_default();
    let enabled = ov
        .enabled
        .unwrap_or_else(|| global_enabled.load(Ordering::Relaxed));
    let mode = ov
        .mode
        .unwrap_or_else(|| TelemetryParserMode::from_u8(global_mode.load(Ordering::Relaxed)));
    let schema = match ov.custom_rx_schema {
        Some(s) => s,
        None => global_schema.lock().ok().and_then(|g| g.clone()),
    };
    let include_header_crc = ov
        .include_header_crc
        .unwrap_or_else(|| global_header_crc.load(Ordering::Relaxed));
    (enabled, mode, schema, include_header_crc)
}

fn dispatch_port_telemetry_chunk(
    port_key: &str,
    raw_bytes: &[u8],
    fallback_decoded_text: &str,
    ts: u64,
    enabled: bool,
    mode: TelemetryParserMode,
    schema_opt: Option<&CustomProtocolRxSchema>,
    include_header_crc: bool,
    proto_dec: &mut CustomProtocolStreamDecoder,
    jf_dec: &mut JustFloatStreamDecoder,
    telemetry_utf8: &mut Utf8StreamCarry,
    line_acc: &mut String,
    events: &EventBus,
) {
    if !enabled {
        return;
    }
    let mut passthrough_bytes: Option<Vec<u8>> = None;
    if matches!(mode, TelemetryParserMode::Auto | TelemetryParserMode::CustomBinary) {
        if let Some(schema) = schema_opt {
            let force = mode == TelemetryParserMode::CustomBinary;
            if schema.enabled || force {
                let (cpts, unmatched) = proto_dec.feed_extracting_unmatched(
                    raw_bytes,
                    schema,
                    ts,
                    force,
                    include_header_crc,
                );
                if !cpts.is_empty() {
                    events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                        port: port_key.to_string(),
                        points: cpts,
                    }));
                }
                // In Auto mode, do NOT `continue` and drop the remaining bytes in the same chunk!
                passthrough_bytes = Some(unmatched);
            }
        }
        if mode == TelemetryParserMode::CustomBinary {
            return;
        }
    }

    let rem_bytes: &[u8] = passthrough_bytes.as_deref().unwrap_or(raw_bytes);
    if rem_bytes.is_empty() {
        return;
    }

    let jf_pts = if matches!(mode, TelemetryParserMode::Auto | TelemetryParserMode::JustFloat) {
        jf_dec.feed(rem_bytes, ts)
    } else {
        Vec::new()
    };
    if !jf_pts.is_empty() {
        events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
            port: port_key.to_string(),
            points: jf_pts,
        }));
    } else if matches!(mode, TelemetryParserMode::Auto | TelemetryParserMode::FireWater) {
        let text_cow;
        let text_for_lines = if passthrough_bytes.is_some() {
            text_cow = telemetry_utf8.decode(rem_bytes);
            text_cow.as_str()
        } else {
            fallback_decoded_text
        };
        line_acc.push_str(text_for_lines);
        if let Some(last_nl) = line_acc.rfind('\n') {
            let mut pts = Vec::new();
            for line in line_acc[..last_nl].split('\n') {
                pts.extend(parse_telemetry_line(line, ts));
            }
            let rem_start = last_nl + 1;
            if rem_start < line_acc.len() {
                let tail = line_acc[rem_start..].to_string();
                line_acc.clear();
                line_acc.push_str(&tail);
            } else {
                line_acc.clear();
            }
            if !pts.is_empty() {
                events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                    port: port_key.to_string(),
                    points: pts,
                }));
            }
        }
        if line_acc.len() > 8192 {
            line_acc.clear();
        }
    }
}

enum PortWriter {
    Physical(Arc<Mutex<Box<dyn SerialPort>>>),
    Virtual { peer: String },
}

struct ActivePort {
    session_id: u64,
    owner_tag: Option<String>,
    writer: PortWriter,
    running: Arc<AtomicBool>,
    reader_handle: Option<JoinHandle<()>>,
    baud_rate: u32,
    opts: SerialOpenOptions,
    dtr: bool,
    rts: bool,
}

struct VirtualLoopbackMsg {
    target_port: String,
    data: Vec<u8>,
    timestamp_ms: u64,
}

pub struct SerialService {
    sessions: Arc<Mutex<HashMap<String, ActivePort>>>,
    next_session_id: AtomicU64,
    events: EventBus,
    telemetry_enabled: Arc<AtomicBool>,
    telemetry_mode: Arc<AtomicU8>,
    custom_rx_schema: Arc<Mutex<Option<CustomProtocolRxSchema>>>,
    custom_include_header_crc: Arc<AtomicBool>,
    port_telemetry: Arc<Mutex<HashMap<String, PortTelemetryOverride>>>,
    journal: Arc<Mutex<CaptureRing>>,
    vcom_tx: Mutex<SyncSender<VirtualLoopbackMsg>>,
}

impl SerialService {
    pub fn new(events: EventBus) -> Self {
        let telemetry_enabled = Arc::new(AtomicBool::new(true));
        let telemetry_mode = Arc::new(AtomicU8::new(TelemetryParserMode::Auto as u8));
        let custom_rx_schema: Arc<Mutex<Option<CustomProtocolRxSchema>>> = Arc::new(Mutex::new(None));
        let custom_include_header_crc = Arc::new(AtomicBool::new(false));
        let port_telemetry: Arc<Mutex<HashMap<String, PortTelemetryOverride>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let journal = Arc::new(Mutex::new(CaptureRing::default()));

        // Dedicated bounded async loopback thread for VCOM0/VCOM1 with per-port decoders so
        // EventBus -> Trigger -> send() never deadlocks and VCOM0/VCOM1 never corrupt each other.
        let (vcom_tx, vcom_rx) = mpsc::sync_channel::<VirtualLoopbackMsg>(512);
        let ev_vcom = events.clone();
        let tel_vcom = Arc::clone(&telemetry_enabled);
        let mode_vcom = Arc::clone(&telemetry_mode);
        let schema_vcom = Arc::clone(&custom_rx_schema);
        let hcrc_vcom = Arc::clone(&custom_include_header_crc);
        let overrides_vcom = Arc::clone(&port_telemetry);
        let journal_vcom = Arc::clone(&journal);
        thread::Builder::new()
            .name("vcom-loopback-dispatcher".into())
            .spawn(move || {
                struct PortDecoders {
                    jf: JustFloatStreamDecoder,
                    proto: CustomProtocolStreamDecoder,
                    utf8: Utf8StreamCarry,
                    tel_utf8: Utf8StreamCarry,
                    line_acc: String,
                }
                let mut per_port: HashMap<String, PortDecoders> = HashMap::new();
                while let Ok(msg) = vcom_rx.recv() {
                    let port_key = normalize_port_key(&msg.target_port);
                    let dec = per_port.entry(port_key.clone()).or_insert_with(|| PortDecoders {
                        jf: JustFloatStreamDecoder::new(),
                        proto: CustomProtocolStreamDecoder::new(),
                        utf8: Utf8StreamCarry::default(),
                        tel_utf8: Utf8StreamCarry::default(),
                        line_acc: String::with_capacity(1024),
                    });
                    let decoded_text = dec.utf8.decode(&msg.data);
                    let payload: Arc<[u8]> = Arc::from(msg.data.clone().into_boxed_slice());
                    if let Ok(mut j) = journal_vcom.lock() {
                        j.push(
                            &port_key,
                            "RX",
                            &msg.data,
                            decoded_text.clone(),
                            msg.timestamp_ms,
                        );
                    }
                    ev_vcom.emit(BackendEvent::SerialRx(SerialRxEvent {
                        port: Arc::from(port_key.as_str()),
                        data: payload,
                        timestamp_ms: msg.timestamp_ms,
                    }));
                    let (en, mode, schema_opt, hcrc) = resolve_effective_port_telemetry(
                        &port_key,
                        &overrides_vcom,
                        &tel_vcom,
                        &mode_vcom,
                        &schema_vcom,
                        &hcrc_vcom,
                    );
                    dispatch_port_telemetry_chunk(
                        &port_key,
                        &msg.data,
                        &decoded_text,
                        msg.timestamp_ms,
                        en,
                        mode,
                        schema_opt.as_ref(),
                        hcrc,
                        &mut dec.proto,
                        &mut dec.jf,
                        &mut dec.tel_utf8,
                        &mut dec.line_acc,
                        &ev_vcom,
                    );
                }
            })
            .ok();

        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            next_session_id: AtomicU64::new(1),
            events,
            telemetry_enabled,
            telemetry_mode,
            custom_rx_schema,
            custom_include_header_crc,
            port_telemetry,
            journal,
            vcom_tx: Mutex::new(vcom_tx),
        }
    }

    pub fn set_telemetry_mode(&self, mode: TelemetryParserMode) {
        self.telemetry_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn telemetry_mode(&self) -> TelemetryParserMode {
        TelemetryParserMode::from_u8(self.telemetry_mode.load(Ordering::Relaxed))
    }

    pub fn set_telemetry_enabled(&self, enabled: bool) {
        self.telemetry_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_custom_protocol_rx_schema(&self, schema: Option<CustomProtocolRxSchema>) {
        *self.custom_rx_schema.lock().unwrap_or_else(|e| e.into_inner()) = schema;
    }

    pub fn set_custom_protocol_include_header_crc(&self, include_header: bool) {
        self.custom_include_header_crc
            .store(include_header, Ordering::Relaxed);
    }

    pub fn set_port_telemetry_enabled(&self, port_name: &str, enabled: bool) {
        let key = normalize_port_key(port_name);
        self.port_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .enabled = Some(enabled);
    }

    pub fn set_port_telemetry_mode(&self, port_name: &str, mode: TelemetryParserMode) {
        let key = normalize_port_key(port_name);
        self.port_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .mode = Some(mode);
    }

    pub fn set_port_custom_protocol_rx_schema(
        &self,
        port_name: &str,
        schema: Option<CustomProtocolRxSchema>,
        include_header_crc: bool,
    ) {
        let key = normalize_port_key(port_name);
        let mut guard = self
            .port_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key).or_default();
        entry.custom_rx_schema = Some(schema);
        entry.include_header_crc = Some(include_header_crc);
    }

    pub fn clear_port_telemetry_override(&self, port_name: &str) {
        let key = normalize_port_key(port_name);
        self.port_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    /// Query the current lease owner tag of an open port (e.g. `"tab-1"`, `"ble-hci"`, `"mcp"`).
    pub fn port_owner(&self, port_name: &str) -> Option<String> {
        let key = normalize_port_key(port_name);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .and_then(|s| s.owner_tag.clone())
    }

    pub fn snapshot(&self, port_filter: Option<&str>, after: u64, limit: usize) -> SerialSnapshotPage {
        self.journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(port_filter, after, limit)
    }

    pub fn active_sessions_info(&self) -> Vec<ActiveSessionInfo> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| ActiveSessionInfo {
                port: k.clone(),
                baud_rate: v.baud_rate,
                framing: v.opts.framing.label().into(),
                data_bits: v.opts.data_bits.as_u8(),
                flow_control: v.opts.flow_control.label().into(),
                is_daplink: v.opts.is_daplink,
                dtr: v.dtr,
                rts: v.rts,
                session_id: v.session_id,
            })
            .collect()
    }

    pub fn is_open(&self, port_name: &str) -> bool {
        let key = normalize_port_key(port_name);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key)
    }

    pub fn list_ports(&self) -> Vec<PortInfo> {
        let ports = serialport::available_ports().unwrap_or_default();
        let mut out: Vec<PortInfo> = ports
            .into_iter()
            .map(|p| {
                let (desc, vid, pid, mfg, prod, sn) = match p.port_type {
                    SerialPortType::UsbPort(info) => (
                        info.product.clone().unwrap_or_else(|| "USB Serial".into()),
                        Some(info.vid),
                        Some(info.pid),
                        info.manufacturer,
                        info.product,
                        info.serial_number,
                    ),
                    _ => ("Serial Port".into(), None, None, None, None, None),
                };
                let lower = format!(
                    "{} {} {}",
                    desc,
                    mfg.as_deref().unwrap_or(""),
                    prod.as_deref().unwrap_or("")
                )
                .to_lowercase();
                let is_daplink = lower.contains("dap")
                    || lower.contains("cmsis")
                    || (vid == Some(0x0D28) && pid == Some(0x0204));
                let is_jlink =
                    lower.contains("j-link") || lower.contains("segger") || vid == Some(0x1366);
                let device_kind = if is_daplink {
                    DeviceKind::Daplink
                } else if is_jlink {
                    DeviceKind::JLink
                } else {
                    DeviceKind::Generic
                };
                PortInfo {
                    port_name: p.port_name,
                    description: desc,
                    vid,
                    pid,
                    manufacturer: mfg,
                    product: prod,
                    serial_number: sn,
                    is_daplink,
                    device_kind,
                }
            })
            .collect();

        out.push(PortInfo {
            port_name: "VCOM0".into(),
            description: "Virtual Loopback A ↔ VCOM1 (内置虚拟串口)".into(),
            vid: None,
            pid: None,
            manufacturer: Some("AI-HIL".into()),
            product: Some("Virtual Serial A".into()),
            serial_number: Some("VCOM-PAIR-0".into()),
            is_daplink: false,
            device_kind: DeviceKind::Generic,
        });
        out.push(PortInfo {
            port_name: "VCOM1".into(),
            description: "Virtual Loopback B ↔ VCOM0 (内置虚拟串口)".into(),
            vid: None,
            pid: None,
            manufacturer: Some("AI-HIL".into()),
            product: Some("Virtual Serial B".into()),
            serial_number: Some("VCOM-PAIR-1".into()),
            is_daplink: false,
            device_kind: DeviceKind::Generic,
        });
        out
    }

    pub fn open(&self, port_name: &str, baud_rate: u32, is_daplink: bool) -> Result<(), String> {
        self.open_with_options(
            port_name,
            SerialOpenOptions {
                baud_rate,
                is_daplink,
                ..Default::default()
            },
        )
    }

    pub fn open_with_framing(
        &self,
        port_name: &str,
        baud_rate: u32,
        framing: SerialFraming,
        is_daplink: bool,
    ) -> Result<(), String> {
        self.open_with_options(
            port_name,
            SerialOpenOptions {
                baud_rate,
                framing,
                is_daplink,
                ..Default::default()
            },
        )
    }

    pub fn open_with_options(
        &self,
        port_name: &str,
        opts: SerialOpenOptions,
    ) -> Result<(), String> {
        self.open_internal(port_name, opts, None, true)
    }

    /// Open a serial port with exclusive lease ownership (`owner_tag`).
    /// Fails with `"PORT_BUSY: ..."` if another owner already holds the port open.
    pub fn open_with_owner(
        &self,
        port_name: &str,
        opts: SerialOpenOptions,
        owner_tag: impl Into<String>,
    ) -> Result<(), String> {
        let tag = owner_tag.into();
        self.open_internal(port_name, opts, Some(tag), false)
    }

    /// Explicitly take over an already-open serial port for `owner_tag`, disconnecting the previous owner cleanly.
    pub fn takeover_with_owner(
        &self,
        port_name: &str,
        opts: SerialOpenOptions,
        owner_tag: impl Into<String>,
    ) -> Result<(), String> {
        let tag = owner_tag.into();
        self.open_internal(port_name, opts, Some(tag), true)
    }

    fn open_internal(
        &self,
        port_name: &str,
        opts: SerialOpenOptions,
        owner_tag: Option<String>,
        allow_takeover: bool,
    ) -> Result<(), String> {
        let baud_rate = opts.baud_rate;
        if baud_rate == 0 || baud_rate > 12_000_000 {
            return Err(format!("非法波特率 {}（需在 1..=12000000 之间）", baud_rate));
        }
        let port_key = normalize_port_key(port_name);
        if !allow_takeover {
            let conflict = {
                let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                guard.get(&port_key).and_then(|existing| {
                    let existing_owner = existing.owner_tag.as_deref().unwrap_or("另一会话");
                    if owner_tag.as_deref() != Some(existing_owner) {
                        Some(existing_owner.to_string())
                    } else {
                        None
                    }
                })
            };
            if let Some(holder) = conflict {
                return Err(format!(
                    "PORT_BUSY: 串口 {} 已由 `{}` 占用，请跳转至对应会话或显式接管",
                    port_key, holder
                ));
            }
        }

        // Properly close & join any existing reader thread so OS COM handle is fully released first.
        let close_reason = match owner_tag.as_deref() {
            Some(new_owner) if allow_takeover => format!("端口已被 `{}` 接管", new_owner),
            _ => "用户主动断开".into(),
        };
        self.close_with_reason(&port_key, &close_reason);

        let session_id = self.next_session_id.fetch_add(1, Ordering::SeqCst);

        if port_key == "VCOM0" || port_key == "VCOM1" {
            let peer = if port_key == "VCOM0" { "VCOM1" } else { "VCOM0" }.to_string();
            let running = Arc::new(AtomicBool::new(true));
            self.sessions.lock().unwrap_or_else(|e| e.into_inner()).insert(
                port_key.clone(),
                ActivePort {
                    session_id,
                    owner_tag,
                    writer: PortWriter::Virtual { peer },
                    running,
                    reader_handle: None,
                    baud_rate,
                    opts,
                    dtr: false,
                    rts: false,
                },
            );
            self.events.emit(BackendEvent::SerialOpened {
                port: port_key,
                baud_rate,
            });
            return Ok(());
        }

        let (parity, stop_bits) = match opts.framing {
            SerialFraming::N81 => (serialport::Parity::None, serialport::StopBits::One),
            SerialFraming::E81 => (serialport::Parity::Even, serialport::StopBits::One),
            SerialFraming::O81 => (serialport::Parity::Odd, serialport::StopBits::One),
            SerialFraming::N82 => (serialport::Parity::None, serialport::StopBits::Two),
        };
        let port = serialport::new(&port_key, baud_rate)
            .data_bits(opts.data_bits.to_serialport())
            .parity(parity)
            .stop_bits(stop_bits)
            .flow_control(opts.flow_control.to_serialport())
            .timeout(Duration::from_millis(25))
            .open()
            .map_err(|e| format!("无法打开串口 {}: {}", port_key, e))?;
        let mut reader = port
            .try_clone()
            .map_err(|e| format!("无法克隆串口读取句柄: {}", e))?;
        let running = Arc::new(AtomicBool::new(true));
        let run_flag = Arc::clone(&running);
        let events = self.events.clone();
        let port_key_thread = port_key.clone();
        let port_arc: Arc<str> = Arc::from(port_key.as_str());
        let telemetry_enabled = Arc::clone(&self.telemetry_enabled);
        let custom_rx_schema = Arc::clone(&self.custom_rx_schema);
        let custom_include_header_crc = Arc::clone(&self.custom_include_header_crc);
        let port_telemetry = Arc::clone(&self.port_telemetry);
        let telemetry_mode = Arc::clone(&self.telemetry_mode);
        let journal = Arc::clone(&self.journal);
        let sessions = Arc::clone(&self.sessions);

        // Insert ActivePort BEFORE spawning reader thread so immediate I/O errors cannot leave a zombie session.
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).insert(
            port_key.clone(),
            ActivePort {
                session_id,
                owner_tag,
                writer: PortWriter::Physical(Arc::new(Mutex::new(port))),
                running: Arc::clone(&running),
                reader_handle: None,
                baud_rate,
                opts,
                dtr: false,
                rts: false,
            },
        );

        let reader_handle = match thread::Builder::new()
            .name(format!("serial-rx-{}", port_key))
            .spawn(move || {
                let mut buf = [0u8; 32768];
                let mut line_acc = String::with_capacity(4096);
                let mut utf8_carry = Utf8StreamCarry::default();
                let mut tel_utf8_carry = Utf8StreamCarry::default();
                let mut jf_dec = JustFloatStreamDecoder::new();
                let mut proto_dec = CustomProtocolStreamDecoder::new();
                while run_flag.load(Ordering::Relaxed) {
                    match reader.read(&mut buf) {
                        Ok(n) if n > 0 => {
                            let ts = now_ms();
                            let slice = &buf[..n];
                            let decoded_text = utf8_carry.decode(slice);
                            let shared_bytes: Arc<[u8]> = Arc::from(slice);
                            if let Ok(mut j) = journal.lock() {
                                j.push(
                                    &port_key_thread,
                                    "RX",
                                    slice,
                                    decoded_text.clone(),
                                    ts,
                                );
                            }
                            events.emit(BackendEvent::SerialRx(SerialRxEvent {
                                port: Arc::clone(&port_arc),
                                data: Arc::clone(&shared_bytes),
                                timestamp_ms: ts,
                            }));
                            let (en, mode, schema_opt, hcrc) = resolve_effective_port_telemetry(
                                &port_key_thread,
                                &port_telemetry,
                                &telemetry_enabled,
                                &telemetry_mode,
                                &custom_rx_schema,
                                &custom_include_header_crc,
                            );
                            dispatch_port_telemetry_chunk(
                                &port_key_thread,
                                &shared_bytes,
                                &decoded_text,
                                ts,
                                en,
                                mode,
                                schema_opt.as_ref(),
                                hcrc,
                                &mut proto_dec,
                                &mut jf_dec,
                                &mut tel_utf8_carry,
                                &mut line_acc,
                                &events,
                            );
                        }
                        Ok(_) => {}
                        Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                        Err(e) => {
                            run_flag.store(false, Ordering::Relaxed);
                            // Generation-checked removal: stale thread MUST NEVER remove a newer session!
                            let removed_current = {
                                let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());
                                if guard
                                    .get(&port_key_thread)
                                    .map(|s| s.session_id == session_id)
                                    .unwrap_or(false)
                                {
                                    guard.remove(&port_key_thread);
                                    true
                                } else {
                                    false
                                }
                            };
                            if removed_current {
                                events.emit(BackendEvent::SerialDisconnected {
                                    port: port_key_thread.clone(),
                                    reason: e.to_string(),
                                });
                            }
                            break;
                        }
                    }
                }
            }) {
            Ok(h) => h,
            Err(e) => {
                running.store(false, Ordering::SeqCst);
                let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                if guard.get(&port_key).map(|s| s.session_id == session_id).unwrap_or(false) {
                    guard.remove(&port_key);
                }
                return Err(format!("无法启动串口接收线程: {}", e));
            }
        };

        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = guard.get_mut(&port_key).filter(|s| s.session_id == session_id) {
                sess.reader_handle = Some(reader_handle);
            } else {
                drop(guard);
                let _ = reader_handle.join();
                return Err(format!("串口 {} 在打开过程中已断开", port_key));
            }
        }
        self.events.emit(BackendEvent::SerialOpened {
            port: port_key,
            baud_rate,
        });
        Ok(())
    }

    fn close_with_reason(&self, port_name: &str, reason: &str) {
        let key = normalize_port_key(port_name);
        let removed = self.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        if let Some(mut sess) = removed {
            sess.running.store(false, Ordering::SeqCst);
            // Drop writer handle before joining reader so OS unblocks promptly.
            drop(sess.writer);
            if let Some(handle) = sess.reader_handle.take() {
                let _ = handle.join();
            }
            self.events.emit(BackendEvent::SerialDisconnected {
                port: key,
                reason: reason.to_string(),
            });
        }
    }

    pub fn close(&self, port_name: &str) {
        self.close_with_reason(port_name, "用户主动断开");
    }

    /// Close `port_name` ONLY if its active lease owner matches `owner_tag` (safe for pane `Drop`).
    pub fn close_for_owner(&self, port_name: &str, owner_tag: &str) -> bool {
        let key = normalize_port_key(port_name);
        let should_close = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&key)
                .map(|s| s.owner_tag.as_deref() == Some(owner_tag))
                .unwrap_or(false)
        };
        if should_close {
            self.close(&key);
            true
        } else {
            false
        }
    }

    pub fn close_all(&self) {
        let keys: Vec<String> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        for k in keys {
            self.close(&k);
        }
    }

    pub fn active_ports(&self) -> Vec<(String, u32)> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.baud_rate))
            .collect()
    }

    pub fn reconfigure(
        &self,
        port_name: &str,
        baud_rate: Option<u32>,
        data_bits: Option<SerialDataBits>,
        framing: Option<SerialFraming>,
        flow_control: Option<SerialFlowControl>,
    ) -> Result<ActiveSessionInfo, String> {
        if let Some(b) = baud_rate {
            if b == 0 || b > 12_000_000 {
                return Err(format!("非法波特率 {}（需在 1..=12000000 之间）", b));
            }
        }
        let key = normalize_port_key(port_name);
        let (phys_opt, mut applied_opts) = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .get(&key)
                .ok_or_else(|| format!("串口 {} 未连接", key))?;
            let phys = match &sess.writer {
                PortWriter::Physical(w) => Some(Arc::clone(w)),
                PortWriter::Virtual { .. } => None,
            };
            (phys, sess.opts)
        };
        // Apply parameters in-place and persist incrementally so partial failures never drift session state.
        let apply_res: Result<(), String> = if let Some(phys) = phys_opt {
            let mut w = phys.lock().unwrap_or_else(|e| e.into_inner());
            (|| -> Result<(), String> {
                if let Some(b) = baud_rate {
                    w.set_baud_rate(b)
                        .map_err(|e| format!("原地修改波特率失败: {}", e))?;
                    applied_opts.baud_rate = b;
                }
                if let Some(d) = data_bits {
                    w.set_data_bits(d.to_serialport())
                        .map_err(|e| format!("原地修改数据位失败: {}", e))?;
                    applied_opts.data_bits = d;
                }
                if let Some(f) = framing {
                    let (parity, stop) = match f {
                        SerialFraming::N81 => (serialport::Parity::None, serialport::StopBits::One),
                        SerialFraming::E81 => (serialport::Parity::Even, serialport::StopBits::One),
                        SerialFraming::O81 => (serialport::Parity::Odd, serialport::StopBits::One),
                        SerialFraming::N82 => (serialport::Parity::None, serialport::StopBits::Two),
                    };
                    w.set_parity(parity)
                        .map_err(|e| format!("原地修改校验位失败: {}", e))?;
                    w.set_stop_bits(stop)
                        .map_err(|e| format!("原地修改停止位失败: {}", e))?;
                    applied_opts.framing = f;
                }
                if let Some(fc) = flow_control {
                    w.set_flow_control(fc.to_serialport())
                        .map_err(|e| format!("原地修改流控失败: {}", e))?;
                    applied_opts.flow_control = fc;
                }
                Ok(())
            })()
        } else {
            if let Some(b) = baud_rate { applied_opts.baud_rate = b; }
            if let Some(d) = data_bits { applied_opts.data_bits = d; }
            if let Some(f) = framing { applied_opts.framing = f; }
            if let Some(fc) = flow_control { applied_opts.flow_control = fc; }
            Ok(())
        };
        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = guard.get_mut(&key) {
                sess.baud_rate = applied_opts.baud_rate;
                sess.opts = applied_opts;
            }
        }
        apply_res?;
        self.active_sessions_info()
            .into_iter()
            .find(|s| s.port == key)
            .ok_or_else(|| format!("重配置串口 {} 后未找到活跃会话", key))
    }

    /// Execute a real RX-driven XMODEM-CRC (128B) or YMODEM-1K (1024B) file transfer with
    /// `'C'` / `ACK` / `NAK` / `CAN` / `EOT` handshake, retry cap, progress callback, and cancellation.
    pub fn transfer_xmodem_ymodem<F>(
        &self,
        port_name: &str,
        file_name: &str,
        data: &[u8],
        use_ymodem: bool,
        cancel: Arc<AtomicBool>,
        handshake_timeout: Duration,
        mut on_progress: F,
    ) -> Result<usize, String>
    where
        F: FnMut(usize, usize, &str),
    {
        const ACK: u8 = 0x06;
        const NAK: u8 = 0x15;
        const CAN: u8 = 0x18;
        const EOT: u8 = 0x04;
        const CRC_REQ: u8 = b'C';
        const MAX_RETRIES: usize = 10;

        let key = normalize_port_key(port_name);
        if !self.is_open(&key) {
            return Err(format!("串口 {} 未打开，无法启动文件传输", key));
        }

        // Bounded chunk channel prevents unbounded per-byte memory growth under noisy UART streams.
        let (rx_tx, rx_rx) = mpsc::sync_channel::<Vec<u8>>(256);
        let key_sub = key.clone();
        let sub_id = self.events.subscribe(move |ev| {
            if let BackendEvent::SerialRx(rx) = ev {
                if normalize_port_key(&rx.port) == key_sub && !rx.data.is_empty() {
                    let _ = rx_tx.try_send(rx.data.to_vec());
                }
            }
        });

        struct SubGuard {
            events: EventBus,
            id: u64,
        }
        impl Drop for SubGuard {
            fn drop(&mut self) {
                self.events.unsubscribe(self.id);
            }
        }
        let _guard = SubGuard {
            events: self.events.clone(),
            id: sub_id,
        };

        let pending_bytes: std::cell::RefCell<VecDeque<u8>> = std::cell::RefCell::new(VecDeque::new());
        let wait_byte = |want: &[u8], timeout: Duration| -> Result<u8, String> {
            let deadline = Instant::now() + timeout;
            let mut can_count = 0usize;
            while Instant::now() < deadline {
                if cancel.load(Ordering::Relaxed) {
                    let _ = self.send(&key, &[CAN, CAN]);
                    return Err("用户已取消传输".into());
                }
                if let Some(b) = pending_bytes.borrow_mut().pop_front() {
                    if b == CAN {
                        can_count += 1;
                        if can_count >= 2 {
                            return Err("接收端发送 CAN 中止传输".into());
                        }
                        continue;
                    }
                    can_count = 0;
                    if want.contains(&b) {
                        return Ok(b);
                    }
                    continue;
                }
                let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
                match rx_rx.recv_timeout(rem) {
                    Ok(chunk) => pending_bytes.borrow_mut().extend(chunk),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("串口接收订阅已断开".into());
                    }
                }
            }
            Err(format!("等待接收端握手超时 ({:.1}s)", timeout.as_secs_f32()))
        };

        let block_size = if use_ymodem { 1024usize } else { 128usize };
        let total_blocks = (data.len() + block_size - 1) / block_size.max(1);
        on_progress(0, total_blocks.max(1), "等待接收端发送 'C' 启动握手...");
        wait_byte(&[CRC_REQ], handshake_timeout)?;

        let send_packet_with_retry = |pkt: &[u8], label: &str| -> Result<(), String> {
            for attempt in 1..=MAX_RETRIES {
                if cancel.load(Ordering::Relaxed) {
                    let _ = self.send(&key, &[CAN, CAN]);
                    return Err("用户已取消传输".into());
                }
                self.send(&key, pkt)?;
                match wait_byte(&[ACK, NAK], Duration::from_secs(3)) {
                    Ok(ACK) => return Ok(()),
                    Ok(NAK) => {
                        if attempt == MAX_RETRIES {
                            return Err(format!("{} 连续 {} 次收到 NAK，传输失败", label, MAX_RETRIES));
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if attempt == MAX_RETRIES || e.contains("取消") || e.contains("CAN") {
                            return Err(format!("{}: {}", label, e));
                        }
                    }
                }
            }
            Err(format!("{} 重试耗尽", label))
        };

        // YMODEM Phase 1: Send Block 0 header (`filename\0filesize\0`) -> ACK -> wait for second 'C'
        if use_ymodem {
            on_progress(0, total_blocks.max(1), "发送 YMODEM Block 0 文件头...");
            let hdr = build_ymodem_header_packet(file_name, data.len());
            send_packet_with_retry(&hdr, "YMODEM Header")?;
            wait_byte(&[CRC_REQ], handshake_timeout)?;
        }

        // Data blocks (1-based wrapping u8)
        let mut blk_num = 1u8;
        let mut sent_blocks = 0usize;
        for chunk in data.chunks(block_size) {
            let pkt = build_xmodem_packet(blk_num, chunk, use_ymodem);
            send_packet_with_retry(&pkt, &format!("Block #{}", sent_blocks + 1))?;
            sent_blocks += 1;
            blk_num = blk_num.wrapping_add(1);
            on_progress(sent_blocks, total_blocks.max(1), "传输中");
        }

        // EOT handshake
        on_progress(sent_blocks, total_blocks.max(1), "发送 EOT 结束握手...");
        for attempt in 1..=MAX_RETRIES {
            if cancel.load(Ordering::Relaxed) {
                let _ = self.send(&key, &[CAN, CAN]);
                return Err("用户已取消传输".into());
            }
            self.send(&key, &[EOT])?;
            match wait_byte(&[ACK, NAK], Duration::from_secs(3)) {
                Ok(ACK) => break,
                Ok(NAK) if attempt < MAX_RETRIES => continue,
                Err(e) if e.contains("取消") || e.contains("CAN") => return Err(e),
                other => return Err(format!("EOT 握手失败: {:?}", other)),
            }
        }

        // YMODEM Phase 3: standard all-zero Block 0 termination after receiver 'C'
        if use_ymodem {
            if let Err(e) = wait_byte(&[CRC_REQ], Duration::from_secs(3)) {
                if e.contains("取消") || e.contains("CAN") {
                    return Err(e);
                }
            }
            let empty_hdr = build_ymodem_empty_trailer_packet();
            send_packet_with_retry(&empty_hdr, "YMODEM End-of-Batch")?;
        }

        on_progress(sent_blocks, total_blocks.max(1), "传输校验完成");
        Ok(data.len())
    }

    pub fn send(&self, port_name: &str, data: &[u8]) -> Result<usize, String> {
        if data.is_empty() {
            return Ok(0);
        }
        let key = normalize_port_key(port_name);
        let (writer, baud_rate) = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .get(&key)
                .ok_or_else(|| format!("串口 {} 未连接", key))?;
            let w = match &sess.writer {
                PortWriter::Physical(w) => Ok(Arc::clone(w)),
                PortWriter::Virtual { peer } => Err(peer.clone()),
            };
            (w, sess.baud_rate)
        };
        let ts = now_ms();

        match writer {
            Ok(phys) => {
                let mut w = phys.lock().unwrap_or_else(|e| e.into_inner());
                // Baudrate-proportional write deadline (minimum 3s + 3x wire time) so slow baudrates
                // or brief hardware flow-control pauses never abort mid-chunk on the 25ms read timeout.
                let wire_ms = ((data.len() as u64).saturating_mul(11_000)) / (baud_rate.max(300) as u64);
                let deadline = Instant::now() + Duration::from_millis(3000 + wire_ms.saturating_mul(3));
                let mut total_written = 0usize;
                for chunk in data.chunks(4096) {
                    let mut off = 0usize;
                    while off < chunk.len() {
                        match w.write(&chunk[off..]) {
                            Ok(0) => {
                                return Err(format!(
                                    "发送中断（已写入 {}/{} B）：串口写入返回 0",
                                    total_written,
                                    data.len()
                                ));
                            }
                            Ok(n) => {
                                off += n;
                                total_written += n;
                            }
                            Err(ref e)
                                if e.kind() == std::io::ErrorKind::TimedOut
                                    || e.kind() == std::io::ErrorKind::Interrupted
                                    || e.kind() == std::io::ErrorKind::WouldBlock =>
                            {
                                if Instant::now() >= deadline {
                                    return Err(format!(
                                        "发送超时（已写入 {}/{} B）：可能触发流控或驱动阻塞",
                                        total_written,
                                        data.len()
                                    ));
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                            Err(e) => {
                                return Err(format!(
                                    "发送失败（已写入 {}/{} B）: {}",
                                    total_written,
                                    data.len(),
                                    e
                                ));
                            }
                        }
                    }
                }
                let _ = w.flush();
                if let Ok(mut j) = self.journal.lock() {
                    j.push(&key, "TX", data, String::from_utf8_lossy(data).to_string(), ts);
                }
                Ok(total_written)
            }
            Err(peer) => {
                if let Ok(mut j) = self.journal.lock() {
                    j.push(&key, "TX", data, String::from_utf8_lossy(data).to_string(), ts);
                }
                let peer_open = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&peer);
                let msg = if peer_open {
                    VirtualLoopbackMsg {
                        target_port: peer,
                        data: data.to_vec(),
                        timestamp_ms: ts,
                    }
                } else {
                    VirtualLoopbackMsg {
                        target_port: key,
                        data: Self::simulate_virtual_mcu_reply(data),
                        timestamp_ms: ts,
                    }
                };
                if let Ok(tx) = self.vcom_tx.lock() {
                    if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(msg) {
                        return Err("虚拟串口 VCOM 回环队列已满（触发背压保护，防止自动回复环路死锁）".into());
                    }
                }
                Ok(data.len())
            }
        }
    }

    fn simulate_virtual_mcu_reply(data: &[u8]) -> Vec<u8> {
        if data == [0x03] {
            return b"^C\r\n\x1b[1;32mroot@ingchips\x1b[0m:\x1b[1;34m~\x1b[0m# ".to_vec();
        }
        if data == [0x09] {
            return b"\r\n\x1b[36mhelp  ls  ansi  AT+VER  AT+STAT?  clear\x1b[0m\r\n\x1b[1;32mroot@ingchips\x1b[0m:\x1b[1;34m~\x1b[0m# ".to_vec();
        }
        if data == [0x0C] {
            return b"\x1b[2J\x1b[1;32mroot@ingchips\x1b[0m:\x1b[1;34m~\x1b[0m# ".to_vec();
        }
        if data == b"\r" || data == b"\n" {
            return b"\r\n\x1b[1;32mroot@ingchips\x1b[0m:\x1b[1;34m~\x1b[0m# ".to_vec();
        }
        if data.len() >= 2 && data[0] == 0xAA && data[1] == 0x55 {
            return format!(
                "\x1b[1;32m[VMCU ACK]\x1b[0m Custom Frame OK ({} B)\r\n",
                data.len()
            )
            .into_bytes();
        }
        let s = String::from_utf8_lossy(data);
        let trimmed = s.trim();
        let reply = if trimmed.eq_ignore_ascii_case("AT") {
            "\x1b[32mOK\x1b[0m\r\n".to_string()
        } else if trimmed.eq_ignore_ascii_case("AT+VER") {
            "\x1b[1;36mING9188xx-HIL-Sim v1.4.0\x1b[0m | \x1b[1;32mREADY\x1b[0m\r\n".to_string()
        } else if trimmed.eq_ignore_ascii_case("AT+STAT?") {
            "vbat:3.31, temp:26.4, pwm:350\r\n".to_string()
        } else if trimmed.eq_ignore_ascii_case("ls") {
            "\x1b[1;34mbin/\x1b[0m  \x1b[1;34mdev/\x1b[0m  \x1b[1;32mfirmware.elf*\x1b[0m  \x1b[33mconfig.json\x1b[0m\r\n\x1b[1;32mroot@ingchips\x1b[0m:\x1b[1;34m~\x1b[0m# ".to_string()
        } else if trimmed.eq_ignore_ascii_case("ansi") {
            "\x1b[31mRED\x1b[0m \x1b[32mGREEN\x1b[0m \x1b[33mYELLOW\x1b[0m \x1b[34mBLUE\x1b[0m \x1b[35mMAGENTA\x1b[0m \x1b[36mCYAN\x1b[0m \x1b[1;37mBOLD\x1b[0m\r\n".to_string()
        } else if trimmed.eq_ignore_ascii_case("help") {
            "\x1b[1;36m[INGChips Shell]\x1b[0m Commands: \x1b[32mls\x1b[0m, \x1b[32mansi\x1b[0m, \x1b[32mAT+VER\x1b[0m, \x1b[32mAT+STAT?\x1b[0m, \x1b[33mCtrl+C\x1b[0m\r\n".to_string()
        } else if trimmed.starts_with("PWM=")
            || trimmed.starts_with("KP=")
            || trimmed.starts_with("LED=")
            || trimmed.starts_with("MOTOR=")
        {
            format!("\x1b[32m[VMCU]\x1b[0m Applied \x1b[1;33m{}\x1b[0m | OK\r\n", trimmed)
        } else if data.len() == 1 {
            return data.to_vec();
        } else {
            format!("[VMCU ECHO] {}\r\n", trimmed)
        };
        reply.into_bytes()
    }

    pub fn set_dtr(&self, port_name: &str, level: bool) -> Result<(), String> {
        let key = normalize_port_key(port_name);
        let phys = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .get(&key)
                .ok_or_else(|| format!("串口 {} 未连接", key))?;
            match &sess.writer {
                PortWriter::Physical(w) => Some(Arc::clone(w)),
                PortWriter::Virtual { .. } => None,
            }
        };
        if let Some(w) = phys {
            w.lock()
                .unwrap_or_else(|e| e.into_inner())
                .write_data_terminal_ready(level)
                .map_err(|e| e.to_string())?;
        }
        if let Some(sess) = self.sessions.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
            sess.dtr = level;
        }
        Ok(())
    }

    pub fn set_rts(&self, port_name: &str, level: bool) -> Result<(), String> {
        let key = normalize_port_key(port_name);
        let phys = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .get(&key)
                .ok_or_else(|| format!("串口 {} 未连接", key))?;
            match &sess.writer {
                PortWriter::Physical(w) => Some(Arc::clone(w)),
                PortWriter::Virtual { .. } => None,
            }
        };
        if let Some(w) = phys {
            w.lock()
                .unwrap_or_else(|e| e.into_inner())
                .write_request_to_send(level)
                .map_err(|e| e.to_string())?;
        }
        if let Some(sess) = self.sessions.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
            sess.rts = level;
        }
        Ok(())
    }

    pub fn execute_reset_sequence(&self, port_name: &str, bootloader: bool) -> Result<(), String> {
        let key = normalize_port_key(port_name);
        let (writer, is_daplink) = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .get(&key)
                .ok_or_else(|| format!("串口 {} 未连接", key))?;
            match &sess.writer {
                PortWriter::Physical(w) => (Arc::clone(w), sess.opts.is_daplink),
                PortWriter::Virtual { .. } => {
                    return Err("安全拦截：仅 DAPLink 物理设备支持硬件 RTS/DTR 复位时序".into())
                }
            }
        };
        if !is_daplink {
            return Err("安全拦截：仅 DAPLink 设备支持硬件 RTS/DTR 复位时序".into());
        }
        {
            let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
            if bootloader {
                w.write_request_to_send(true)
                    .map_err(|e| format!("拉高 RTS 进入 BOOT 失败: {}", e))?;
                thread::sleep(Duration::from_millis(500));
                w.write_data_terminal_ready(true)
                    .map_err(|e| format!("拉低 DTR 复位脉冲失败: {}", e))?;
                thread::sleep(Duration::from_millis(100));
                w.write_data_terminal_ready(false)
                    .map_err(|e| format!("释放 DTR 失败: {}", e))?;
                thread::sleep(Duration::from_millis(100));
                let _ = w.write_request_to_send(false);
            } else {
                w.write_request_to_send(false)
                    .map_err(|e| format!("设置 RTS 失败: {}", e))?;
                thread::sleep(Duration::from_millis(50));
                w.write_data_terminal_ready(true)
                    .map_err(|e| format!("拉低 DTR 复位脉冲失败: {}", e))?;
                thread::sleep(Duration::from_millis(100));
                w.write_data_terminal_ready(false)
                    .map_err(|e| format!("释放 DTR 失败: {}", e))?;
            }
        }
        if let Some(sess) = self.sessions.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
            sess.dtr = false;
            sess.rts = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_commands_and_parses_stateful_justfloat_and_custom_protocol() {
        let encoded = encode_command("AT+VER", LineEnding::Crlf, ChecksumAlgo::None).unwrap();
        assert_eq!(encoded, b"AT+VER\r\n");
        let with_ck = encode_command("AB", LineEnding::Crlf, ChecksumAlgo::Xor8).unwrap();
        // Checksum (0x41 ^ 0x42 = 0x03) precedes \r\n
        assert_eq!(with_ck, vec![b'A', b'B', 0x03, b'\r', b'\n']);
        let hex = encode_command("AA 55 01", LineEnding::Hex, ChecksumAlgo::Sum8).unwrap();
        assert_eq!(hex, vec![0xAA, 0x55, 0x01, 0x00]);

        let csv_pts = parse_telemetry_line("12.5, -3.2, 0.5", 100);
        assert_eq!(csv_pts.len(), 3);
        let kv_pts = parse_telemetry_line("roll:12.3, pitch:-4.5", 100);
        assert_eq!(kv_pts.len(), 2);
        let json_pts = parse_telemetry_line(r#"{"temp": 25.4, "vbat": 3.31}"#, 100);
        assert_eq!(json_pts.len(), 2);

        // Split VOFA+ JustFloat across two USB-CDC chunks
        let mut jf = Vec::new();
        jf.extend_from_slice(&1.5f32.to_le_bytes());
        jf.extend_from_slice(&(-2.25f32).to_le_bytes());
        jf.extend_from_slice(&[0x00, 0x00, 0x80, 0x7F]);
        let mut dec = JustFloatStreamDecoder::new();
        assert!(dec.feed(&jf[..5], 200).is_empty());
        let jf_pts = dec.feed(&jf[5..], 201);
        assert_eq!(jf_pts.len(), 2);
        assert!((jf_pts[0].value - 1.5).abs() < 1e-4);
        assert!((jf_pts[1].value + 2.25).abs() < 1e-4);

        // Bidirectional Custom Binary Protocol TX -> RX decode
        let fields = vec![
            CustomProtoField { name: "CMD".into(), kind: CustomProtoFieldKind::U8, value: 1.0 },
            CustomProtoField { name: "PWM".into(), kind: CustomProtoFieldKind::U16Le, value: 350.0 },
            CustomProtoField { name: "LED".into(), kind: CustomProtoFieldKind::Bool, value: 1.0 },
        ];
        let frame = encode_custom_protocol_frame("AA 55", &fields, ChecksumAlgo::Sum8, "0D 0A").unwrap();
        let schema = CustomProtocolRxSchema {
            enabled: true,
            header: vec![0xAA, 0x55],
            tail: vec![0x0D, 0x0A],
            checksum: ChecksumAlgo::Sum8,
            fields: vec![
                ("CMD".into(), CustomProtoFieldKind::U8),
                ("PWM".into(), CustomProtoFieldKind::U16Le),
                ("LED".into(), CustomProtoFieldKind::Bool),
            ],
        };
        let mut pdec = CustomProtocolStreamDecoder::new();
        let rx_pts = pdec.feed(&frame, &schema, 300);
        assert_eq!(rx_pts.len(), 3);
        assert_eq!(rx_pts[1].channel, "P:PWM");
        assert!((rx_pts[1].value - 350.0).abs() < 1e-6);
    }

    #[test]
    fn xmodem_and_ymodem_packets_have_valid_crc16() {
        let pkt = build_xmodem_packet(1, b"HELLO", false);
        assert_eq!(pkt.len(), 133);
        assert_eq!(pkt[0], 0x01);
        assert_eq!(pkt[1], 1);
        assert_eq!(pkt[2], 0xFE);
        let crc = crc16_xmodem(&pkt[3..131]);
        assert_eq!(pkt[131], (crc >> 8) as u8);
        assert_eq!(pkt[132], (crc & 0xFF) as u8);

        let yhdr = build_ymodem_header_packet("app.bin", 4096);
        assert_eq!(yhdr.len(), 133);
        assert_eq!(yhdr[1], 0x00);
    }

    #[test]
    fn virtual_loopback_serial_pair_is_async_and_non_deadlocking() {
        let bus = EventBus::new();
        let mgr = Arc::new(SerialService::new(bus.clone()));
        let received = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rx_clone = Arc::clone(&received);
        bus.subscribe(move |ev| {
            if let BackendEvent::SerialRx(rx) = ev {
                rx_clone.lock().unwrap().push((
                    rx.port.to_string(),
                    String::from_utf8_lossy(&rx.data).to_string(),
                ));
            }
        });

        mgr.open("VCOM0", 115200, false).unwrap();
        mgr.send("VCOM0", b"AT+VER\r\n").unwrap();
        mgr.open("VCOM1", 115200, false).unwrap();
        mgr.send("VCOM0", b"PWM=500\r\n").unwrap();
        mgr.send("VCOM1", b"ACK_FROM_B\r\n").unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while received.lock().unwrap().len() < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let log = received.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert!(log[0].1.contains("READY"));
        assert_eq!(log[1], ("VCOM1".into(), "PWM=500\r\n".into()));
        assert_eq!(log[2], ("VCOM0".into(), "ACK_FROM_B\r\n".into()));
        drop(log);

        // Verify CaptureJournal captured both TX & RX for MCP bridge
        let snap = mgr.snapshot(Some("VCOM0"), 0, 50);
        assert!(!snap.events.is_empty());
        mgr.close_all();
    }

    #[test]
    fn serial_options_and_auto_logger_work_reliably() {
        let log_path = std::env::temp_dir().join("test_ai_hil_autolog_v2.log");
        let _ = std::fs::remove_file(&log_path);
        let mut logger = AutoLogger::new();
        logger.start(log_path.clone()).unwrap();
        assert!(logger.is_active());
        logger.write_entry("12:00:00.000", "RX", "BOOT OK");
        logger.write_entry("12:00:00.100", "TX", "AT+VER");
        logger.stop();
        assert!(!logger.is_active());
        assert!(logger.bytes_written() > 20);
        assert!(logger.last_error().is_none());
        let content = std::fs::read_to_string(&log_path).unwrap();
        let _ = std::fs::remove_file(&log_path);
        assert!(content.contains("[RX] BOOT OK"));
        assert!(content.contains("[TX] AT+VER"));
    }

    #[test]
    fn utf8_stream_carry_reconstructs_split_multibyte_characters() {
        let mut carry = Utf8StreamCarry::default();
        let src = "串口调试正常🎉".as_bytes();
        let mut out = String::new();
        for chunk in src.chunks(2) {
            out.push_str(&carry.decode(chunk));
        }
        assert_eq!(out, "串口调试正常🎉");
    }

    #[test]
    fn xmodem_handshake_completes_over_virtual_loopback() {
        let bus = EventBus::new();
        let mgr = Arc::new(SerialService::new(bus.clone()));
        mgr.open("VCOM0", 115200, false).unwrap();
        mgr.open("VCOM1", 115200, false).unwrap();

        // Simulated receiver on VCOM1: responds 'C', then ACKs each SOH/EOT packet
        let mgr_rx = Arc::clone(&mgr);
        let sub_id = bus.subscribe(move |ev| {
            if let BackendEvent::SerialRx(rx) = ev {
                if rx.port.as_ref() == "VCOM1" && !rx.data.is_empty() {
                    let _ = mgr_rx.send("VCOM1", &[0x06]); // ACK
                }
            }
        });
        // Trigger initial 'C' handshake from receiver shortly after transfer starts
        let mgr_c = Arc::clone(&mgr);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let _ = mgr_c.send("VCOM1", &[b'C']);
        });

        let payload = vec![0xA5u8; 200]; // 2 XMODEM-128 blocks
        let cancel = Arc::new(AtomicBool::new(false));
        let mut last_blocks = 0usize;
        let sent = mgr
            .transfer_xmodem_ymodem(
                "VCOM0",
                "fw.bin",
                &payload,
                false,
                cancel,
                Duration::from_secs(3),
                |done, _, _| last_blocks = done,
            )
            .unwrap();
        bus.unsubscribe(sub_id);
        mgr.close_all();
        assert_eq!(sent, 200);
        assert_eq!(last_blocks, 2);
    }

    #[test]
    fn parses_vofa_firewater_prefixed_multichannel_csv_and_ymodem_empty_trailer() {
        let pts = parse_telemetry_line("imu:1.25,-2.5,3.75", 100);
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0].channel, "imu_1");
        assert!((pts[0].value - 1.25).abs() < 1e-6);
        assert_eq!(pts[2].channel, "imu_3");
        assert!((pts[2].value - 3.75).abs() < 1e-6);

        let trailer = build_ymodem_empty_trailer_packet();
        assert_eq!(trailer.len(), 133);
        assert_eq!(trailer[0], 0x01); // SOH
        assert_eq!(trailer[1], 0x00); // blk 0
        assert_eq!(trailer[2], 0xFF); // ~0
        assert!(trailer[3..131].iter().all(|&b| b == 0));
    }

    #[test]
    fn orthogonal_tx_encoding_port_leases_and_mixed_chunk_telemetry_work() {
        // 1. Orthogonal TxFormat & TxEol
        assert_eq!(
            encode_tx_payload("AT+VER", TxFormat::Ascii, TxEol::Crlf, ChecksumAlgo::None).unwrap(),
            b"AT+VER\r\n"
        );
        assert_eq!(
            encode_tx_payload("AA 55 01", TxFormat::Hex, TxEol::Crlf, ChecksumAlgo::Sum8).unwrap(),
            vec![0xAA, 0x55, 0x01, 0x00]
        );

        // 2. Custom protocol with include_header_crc=true AND mixed text telemetry in the same chunk!
        let fields = vec![CustomProtoField {
            name: "RPM".into(),
            kind: CustomProtoFieldKind::U16Le,
            value: 1200.0,
        }];
        let frame = encode_custom_protocol_frame_with_options(
            "AA 55",
            &fields,
            ChecksumAlgo::Crc16Modbus,
            "0D 0A",
            true,
        )
        .unwrap();
        let mut mixed_chunk = frame;
        mixed_chunk.extend_from_slice(b"temp=36.5\n");

        let bus = EventBus::new();
        let svc = SerialService::new(bus.clone());
        let schema = CustomProtocolRxSchema {
            enabled: true,
            header: vec![0xAA, 0x55],
            tail: vec![0x0D, 0x0A],
            checksum: ChecksumAlgo::Crc16Modbus,
            fields: vec![("RPM".into(), CustomProtoFieldKind::U16Le)],
        };
        svc.set_port_custom_protocol_rx_schema("VCOM1", Some(schema), true);

        let wave_pts = Arc::new(Mutex::new(Vec::<WaveformPoint>::new()));
        let wp_ref = Arc::clone(&wave_pts);
        let sub_id = bus.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                if wp.port == "VCOM1" {
                    wp_ref.lock().unwrap().extend(wp.points.clone());
                }
            }
        });

        // 3. Port lease owner arbitration
        svc.open_with_owner("VCOM0", SerialOpenOptions::default(), "tab-1")
            .unwrap();
        assert_eq!(svc.port_owner("VCOM0").as_deref(), Some("tab-1"));
        let busy_err = svc
            .open_with_owner("VCOM0", SerialOpenOptions::default(), "tab-2")
            .unwrap_err();
        assert!(busy_err.starts_with("PORT_BUSY:"));
        // Stale tab-2 drop must NOT close tab-1's port!
        assert!(!svc.close_for_owner("VCOM0", "tab-2"));
        assert!(svc.is_open("VCOM0"));
        // Explicit takeover transfers ownership to tab-2
        svc.takeover_with_owner("VCOM0", SerialOpenOptions::default(), "tab-2")
            .unwrap();
        assert_eq!(svc.port_owner("VCOM0").as_deref(), Some("tab-2"));

        svc.open_with_owner("VCOM1", SerialOpenOptions::default(), "wave")
            .unwrap();
        svc.send("VCOM0", &mixed_chunk).unwrap();
        thread::sleep(Duration::from_millis(60));
        bus.flush();

        let collected = wave_pts.lock().unwrap().clone();
        assert!(
            collected.iter().any(|p| p.channel == "P:RPM" && (p.value - 1200.0).abs() < 1e-6),
            "missing P:RPM in {:?}",
            collected
        );
        assert!(
            collected.iter().any(|p| p.channel == "temp" && (p.value - 36.5).abs() < 1e-6),
            "same-chunk text telemetry swallowed! got {:?}",
            collected
        );

        bus.unsubscribe(sub_id);
        assert!(svc.close_for_owner("VCOM0", "tab-2"));
        svc.close_all();
    }
}
