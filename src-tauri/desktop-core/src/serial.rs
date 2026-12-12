use crate::checksum::{append_checksum, parse_hex_bytes, ChecksumAlgo};
use crate::event_bus::{BackendEvent, EventBus, SerialRxEvent, WaveformPoint, WaveformPointsEvent};
use serde::{Deserialize, Serialize};
use serialport::{SerialPort, SerialPortType};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// Real-time crash-safe buffered serial logger for long soak/burn-in testing.
pub struct AutoLogger {
    writer: Option<BufWriter<File>>,
    path: Option<PathBuf>,
    bytes_written: u64,
    pending_since_flush: usize,
    last_flush: Instant,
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
            pending_since_flush: 0,
            last_flush: Instant::now(),
        }
    }

    pub fn start(&mut self, path: PathBuf) -> Result<(), String> {
        self.stop();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建日志目录失败: {}", e))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("打开实时日志文件失败: {}", e))?;
        self.writer = Some(BufWriter::with_capacity(8192, file));
        self.path = Some(path);
        self.bytes_written = 0;
        self.pending_since_flush = 0;
        self.last_flush = Instant::now();
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.flush();
        }
        self.path = None;
        self.pending_since_flush = 0;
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

    pub fn write_entry(&mut self, ts_label: &str, dir: &str, text: &str) {
        let Some(w) = self.writer.as_mut() else {
            return;
        };
        let line = format!("[{}] [{}] {}\n", ts_label, dir, text);
        let bytes = line.as_bytes();
        if w.write_all(bytes).is_ok() {
            self.bytes_written = self.bytes_written.saturating_add(bytes.len() as u64);
            self.pending_since_flush = self.pending_since_flush.saturating_add(bytes.len());
            if self.pending_since_flush >= 4096 || self.last_flush.elapsed() >= Duration::from_millis(500) {
                let _ = w.flush();
                self.pending_since_flush = 0;
                self.last_flush = Instant::now();
            }
        }
    }

    pub fn flush(&mut self) {
        if let Some(w) = self.writer.as_mut() {
            let _ = w.flush();
            self.pending_since_flush = 0;
            self.last_flush = Instant::now();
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

pub fn encode_command(input: &str, mode: LineEnding, checksum: ChecksumAlgo) -> Result<Vec<u8>, String> {
    let mut bytes = match mode {
        LineEnding::Hex => parse_hex_bytes(input)?,
        LineEnding::Raw => input.as_bytes().to_vec(),
        LineEnding::Lf => {
            let mut b = input.as_bytes().to_vec();
            b.push(b'\n');
            b
        }
        LineEnding::Cr => {
            let mut b = input.as_bytes().to_vec();
            b.push(b'\r');
            b
        }
        LineEnding::Crlf => {
            let mut b = input.as_bytes().to_vec();
            b.extend_from_slice(b"\r\n");
            b
        }
    };
    append_checksum(&mut bytes, checksum);
    Ok(bytes)
}

pub fn parse_telemetry_line(line: &str, timestamp_ms: u64) -> Vec<WaveformPoint> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    // 1. JSON object: {"ch1": 1.23, "ch2": -4.5}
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
    // 2. Key-Value pairs: roll:12.3, pitch:45.6 or temp=24.5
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
    // 3. Pure CSV numbers: 12.3, 45.6, -7.8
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

/// Parse VOFA+ JustFloat binary stream: little-endian f32 channels terminated by [0x00, 0x00, 0x80, 0x7F].
pub fn parse_justfloat_frames(raw: &[u8], timestamp_ms: u64) -> Vec<WaveformPoint> {
    const TAIL: [u8; 4] = [0x00, 0x00, 0x80, 0x7F];
    let mut pts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 4 <= raw.len() {
        if raw[i..i + 4] == TAIL {
            let payload = &raw[start..i];
            if payload.len() >= 4 && payload.len() % 4 == 0 {
                for (ch, chunk) in payload.chunks_exact(4).enumerate() {
                    let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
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
    pts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomProtoFieldKind {
    U8,
    U16Le,
    I16Le,
    F32Le,
    Bool,
}

impl CustomProtoFieldKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16Le => "u16",
            Self::I16Le => "i16",
            Self::F32Le => "f32",
            Self::Bool => "bool",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CustomProtoField {
    pub name: String,
    pub kind: CustomProtoFieldKind,
    pub value: f64,
}

/// Encode a custom binary protocol frame: [Header] + [Fields...] + [Checksum] + [Tail].
pub fn encode_custom_protocol_frame(
    header_hex: &str,
    fields: &[CustomProtoField],
    checksum: ChecksumAlgo,
    tail_hex: &str,
) -> Result<Vec<u8>, String> {
    let mut frame = if header_hex.trim().is_empty() {
        Vec::new()
    } else {
        parse_hex_bytes(header_hex)?
    };
    let payload_start = frame.len();
    for f in fields {
        match f.kind {
            CustomProtoFieldKind::U8 => frame.push(f.value.clamp(0.0, 255.0) as u8),
            CustomProtoFieldKind::Bool => frame.push(if f.value != 0.0 { 1 } else { 0 }),
            CustomProtoFieldKind::U16Le => {
                let v = f.value.clamp(0.0, 65535.0) as u16;
                frame.extend_from_slice(&v.to_le_bytes());
            }
            CustomProtoFieldKind::I16Le => {
                let v = f.value.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                frame.extend_from_slice(&v.to_le_bytes());
            }
            CustomProtoFieldKind::F32Le => {
                let v = f.value as f32;
                frame.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    if checksum != ChecksumAlgo::None {
        let mut ck_data = frame[payload_start..].to_vec();
        append_checksum(&mut ck_data, checksum);
        let ck_bytes = &ck_data[frame.len() - payload_start..];
        frame.extend_from_slice(ck_bytes);
    }
    if !tail_hex.trim().is_empty() {
        let tail = parse_hex_bytes(tail_hex)?;
        frame.extend_from_slice(&tail);
    }
    Ok(frame)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

enum PortWriter {
    Physical(Arc<Mutex<Box<dyn SerialPort>>>),
    Virtual { peer: String },
}

struct ActivePort {
    writer: PortWriter,
    running: Arc<AtomicBool>,
    baud_rate: u32,
    is_daplink: bool,
    dtr: bool,
    rts: bool,
}

pub struct SerialService {
    sessions: Arc<Mutex<HashMap<String, ActivePort>>>,
    events: EventBus,
    telemetry_enabled: Arc<AtomicBool>,
}

impl SerialService {
    pub fn new(events: EventBus) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            events,
            telemetry_enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn set_telemetry_enabled(&self, enabled: bool) {
        self.telemetry_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn list_ports(&self) -> Vec<PortInfo> {
        let ports = serialport::available_ports().unwrap_or_default();
        let ports_vec = ports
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
                let is_jlink = lower.contains("j-link") || lower.contains("segger") || vid == Some(0x1366);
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
            .collect::<Vec<_>>();
        let mut out = ports_vec;
        // Built-in zero-driver virtual loopback serial pair for instant testing & split-screen regression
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
        let baud_rate = opts.baud_rate;
        let framing = opts.framing;
        let is_daplink = opts.is_daplink;
        self.close(port_name);

        // Built-in Virtual Loopback Pair (VCOM0 <-> VCOM1)
        if port_name == "VCOM0" || port_name == "VCOM1" {
            let peer = if port_name == "VCOM0" { "VCOM1" } else { "VCOM0" }.to_string();
            let running = Arc::new(AtomicBool::new(true));
            self.sessions.lock().unwrap().insert(
                port_name.to_string(),
                ActivePort {
                    writer: PortWriter::Virtual { peer },
                    running,
                    baud_rate,
                    is_daplink: false,
                    dtr: false,
                    rts: false,
                },
            );
            self.events.emit(BackendEvent::SerialOpened {
                port: port_name.to_string(),
                baud_rate,
            });
            return Ok(());
        }

        let (parity, stop_bits) = match framing {
            SerialFraming::N81 => (serialport::Parity::None, serialport::StopBits::One),
            SerialFraming::E81 => (serialport::Parity::Even, serialport::StopBits::One),
            SerialFraming::O81 => (serialport::Parity::Odd, serialport::StopBits::One),
            SerialFraming::N82 => (serialport::Parity::None, serialport::StopBits::Two),
        };
        let port = serialport::new(port_name, baud_rate)
            .data_bits(opts.data_bits.to_serialport())
            .parity(parity)
            .stop_bits(stop_bits)
            .flow_control(opts.flow_control.to_serialport())
            .timeout(Duration::from_millis(30))
            .open()
            .map_err(|e| format!("无法打开串口 {}: {}", port_name, e))?;
        let mut reader = port
            .try_clone()
            .map_err(|e| format!("无法克隆串口读取句柄: {}", e))?;
        let running = Arc::new(AtomicBool::new(true));
        let run_flag = Arc::clone(&running);
        let events = self.events.clone();
        let port_key = port_name.to_string();
        let port_arc: Arc<str> = Arc::from(port_name);
        let telemetry_enabled = Arc::clone(&self.telemetry_enabled);
        let sessions = Arc::clone(&self.sessions);

        self.sessions.lock().unwrap().insert(
            port_key.clone(),
            ActivePort {
                writer: PortWriter::Physical(Arc::new(Mutex::new(port))),
                running,
                baud_rate,
                is_daplink,
                dtr: false,
                rts: false,
            },
        );
        self.events.emit(BackendEvent::SerialOpened {
            port: port_key.clone(),
            baud_rate,
        });

        thread::spawn(move || {
            let mut buf = [0u8; 32768];
            let mut line_acc = String::with_capacity(4096);
            while run_flag.load(Ordering::Relaxed) {
                match reader.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        let ts = now_ms();
                        let shared_bytes: Arc<[u8]> = Arc::from(&buf[..n]);
                        events.emit(BackendEvent::SerialRx(SerialRxEvent {
                            port: Arc::clone(&port_arc),
                            data: Arc::clone(&shared_bytes),
                            timestamp_ms: ts,
                        }));
                        // O(N) telemetry extraction: supports both VOFA+ JustFloat binary & FireWater/CSV/KV/JSON
                        if telemetry_enabled.load(Ordering::Relaxed) {
                            let jf_pts = parse_justfloat_frames(&shared_bytes, ts);
                            if !jf_pts.is_empty() {
                                events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                    port: port_key.clone(),
                                    points: jf_pts,
                                }));
                            } else {
                                let text = String::from_utf8_lossy(&shared_bytes);
                                line_acc.push_str(&text);
                                if line_acc.len() > 8192 {
                                    // Drop runaway non-newline binary flood safely
                                    line_acc.clear();
                                } else if let Some(last_nl) = line_acc.rfind('\n') {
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
                                            port: port_key.clone(),
                                            points: pts,
                                        }));
                                    }
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(e) => {
                        run_flag.store(false, Ordering::Relaxed);
                        sessions.lock().unwrap().remove(&port_key);
                        events.emit(BackendEvent::SerialDisconnected {
                            port: port_key.clone(),
                            reason: e.to_string(),
                        });
                        break;
                    }
                }
            }
        });
        Ok(())
    }

    pub fn close(&self, port_name: &str) {
        if let Some(sess) = self.sessions.lock().unwrap().remove(port_name) {
            sess.running.store(false, Ordering::Relaxed);
            self.events.emit(BackendEvent::SerialDisconnected {
                port: port_name.to_string(),
                reason: "用户主动断开".into(),
            });
        }
    }

    pub fn close_all(&self) {
        let keys: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for k in keys {
            self.close(&k);
        }
    }

    pub fn active_ports(&self) -> Vec<(String, u32)> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.baud_rate))
            .collect()
    }

    pub fn send(&self, port_name: &str, data: &[u8]) -> Result<usize, String> {
        if data.is_empty() {
            return Ok(0);
        }
        let writer = {
            let guard = self.sessions.lock().unwrap();
            let sess = guard
                .get(port_name)
                .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
            match &sess.writer {
                PortWriter::Physical(w) => Ok(Arc::clone(w)),
                PortWriter::Virtual { peer } => Err(peer.clone()),
            }
        };
        match writer {
            Ok(phys) => {
                let mut w = phys.lock().unwrap();
                // Chunk large payloads (4KB) to avoid OS driver TX buffer stalls
                for chunk in data.chunks(4096) {
                    w.write_all(chunk).map_err(|e| format!("发送失败: {}", e))?;
                }
                let _ = w.flush();
                Ok(data.len())
            }
            Err(peer) => {
                let ts = now_ms();
                let peer_open = self.sessions.lock().unwrap().contains_key(&peer);
                if peer_open {
                    // Full-duplex virtual loopback: VCOM0 -> VCOM1 (or VCOM1 -> VCOM0)
                    let payload: Arc<[u8]> = Arc::from(data.to_vec().into_boxed_slice());
                    self.events.emit(BackendEvent::SerialRx(SerialRxEvent {
                        port: Arc::from(peer.as_str()),
                        data: payload,
                        timestamp_ms: ts,
                    }));
                    self.emit_telemetry_if_enabled(&peer, data, ts);
                } else {
                    // Single-port virtual MCU echo simulator
                    let reply = Self::simulate_virtual_mcu_reply(data);
                    let payload: Arc<[u8]> = Arc::from(reply.clone().into_boxed_slice());
                    self.events.emit(BackendEvent::SerialRx(SerialRxEvent {
                        port: Arc::from(port_name),
                        data: payload,
                        timestamp_ms: ts,
                    }));
                    self.emit_telemetry_if_enabled(port_name, &reply, ts);
                }
                Ok(data.len())
            }
        }
    }

    fn emit_telemetry_if_enabled(&self, port_name: &str, data: &[u8], ts: u64) {
        if !self.telemetry_enabled.load(Ordering::Relaxed) {
            return;
        }
        let jf_pts = parse_justfloat_frames(data, ts);
        if !jf_pts.is_empty() {
            self.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                port: port_name.to_string(),
                points: jf_pts,
            }));
            return;
        }
        let text = String::from_utf8_lossy(data);
        let mut batch = Vec::new();
        for line in text.lines() {
            batch.extend(parse_telemetry_line(line, ts));
        }
        if !batch.is_empty() {
            self.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                port: port_name.to_string(),
                points: batch,
            }));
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
            return format!("\x1b[1;32m[VMCU ACK]\x1b[0m Custom Frame OK ({} B)\r\n", data.len()).into_bytes();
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
        } else if trimmed.starts_with("PWM=") || trimmed.starts_with("KP=") || trimmed.starts_with("LED=") || trimmed.starts_with("MOTOR=") {
            format!("\x1b[32m[VMCU]\x1b[0m Applied \x1b[1;33m{}\x1b[0m | OK\r\n", trimmed)
        } else if data.len() == 1 {
            // Single keystroke echo in TTY mode
            return data.to_vec();
        } else {
            format!("[VMCU ECHO] {}\r\n", trimmed)
        };
        reply.into_bytes()
    }

    pub fn set_dtr(&self, port_name: &str, level: bool) -> Result<(), String> {
        let mut guard = self.sessions.lock().unwrap();
        let sess = guard
            .get_mut(port_name)
            .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
        if let PortWriter::Physical(ref w) = sess.writer {
            w.lock()
                .unwrap()
                .write_data_terminal_ready(level)
                .map_err(|e| e.to_string())?;
        }
        sess.dtr = level;
        Ok(())
    }

    pub fn set_rts(&self, port_name: &str, level: bool) -> Result<(), String> {
        let mut guard = self.sessions.lock().unwrap();
        let sess = guard
            .get_mut(port_name)
            .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
        if let PortWriter::Physical(ref w) = sess.writer {
            w.lock()
                .unwrap()
                .write_request_to_send(level)
                .map_err(|e| e.to_string())?;
        }
        sess.rts = level;
        Ok(())
    }

    pub fn execute_reset_sequence(&self, port_name: &str, bootloader: bool) -> Result<(), String> {
        let (writer, is_daplink) = {
            let guard = self.sessions.lock().unwrap();
            let sess = guard
                .get(port_name)
                .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
            match &sess.writer {
                PortWriter::Physical(w) => (Arc::clone(w), sess.is_daplink),
                PortWriter::Virtual { .. } => {
                    return Err("安全拦截：仅 DAPLink 物理设备支持硬件 RTS/DTR 复位时序".into())
                }
            }
        };
        if !is_daplink {
            return Err("安全拦截：仅 DAPLink 设备支持硬件 RTS/DTR 复位时序".into());
        }
        let mut w = writer.lock().unwrap();
        if bootloader {
            let _ = w.write_request_to_send(true);
            thread::sleep(Duration::from_millis(500));
            let _ = w.write_data_terminal_ready(true);
            thread::sleep(Duration::from_millis(100));
            let _ = w.write_data_terminal_ready(false);
        } else {
            let _ = w.write_request_to_send(false);
            thread::sleep(Duration::from_millis(50));
            let _ = w.write_data_terminal_ready(true);
            thread::sleep(Duration::from_millis(100));
            let _ = w.write_data_terminal_ready(false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_commands_and_parses_telemetry() {
        let encoded = encode_command("AT+VER", LineEnding::Crlf, ChecksumAlgo::None).unwrap();
        assert_eq!(encoded, b"AT+VER\r\n");
        let hex = encode_command("AA 55 01", LineEnding::Hex, ChecksumAlgo::Sum8).unwrap();
        assert_eq!(hex, vec![0xAA, 0x55, 0x01, 0x00]);

        let csv_pts = parse_telemetry_line("12.5, -3.2, 0.5", 100);
        assert_eq!(csv_pts.len(), 3);
        assert_eq!(csv_pts[0].channel, "CH1");

        let kv_pts = parse_telemetry_line("roll:12.3, pitch:-4.5", 100);
        assert_eq!(kv_pts.len(), 2);
        assert_eq!(kv_pts[0].channel, "roll");

        let json_pts = parse_telemetry_line(r#"{"temp": 25.4, "vbat": 3.31}"#, 100);
        assert_eq!(json_pts.len(), 2);

        // VOFA+ JustFloat binary stream test (2 float32 channels + 00 00 80 7F tail)
        let mut jf = Vec::new();
        jf.extend_from_slice(&1.5f32.to_le_bytes());
        jf.extend_from_slice(&(-2.25f32).to_le_bytes());
        jf.extend_from_slice(&[0x00, 0x00, 0x80, 0x7F]);
        let jf_pts = parse_justfloat_frames(&jf, 200);
        assert_eq!(jf_pts.len(), 2);
        assert!((jf_pts[0].value - 1.5).abs() < 1e-4);
        assert!((jf_pts[1].value + 2.25).abs() < 1e-4);

        // Custom protocol binary frame encoding test
        let fields = vec![
            CustomProtoField { name: "CMD".into(), kind: CustomProtoFieldKind::U8, value: 1.0 },
            CustomProtoField { name: "PWM".into(), kind: CustomProtoFieldKind::U16Le, value: 350.0 },
            CustomProtoField { name: "LED".into(), kind: CustomProtoFieldKind::Bool, value: 1.0 },
        ];
        let frame = encode_custom_protocol_frame("AA 55", &fields, ChecksumAlgo::Sum8, "0D 0A").unwrap();
        assert_eq!(&frame[0..2], &[0xAA, 0x55]);
        assert_eq!(&frame[frame.len() - 2..], &[0x0D, 0x0A]);
    }

    #[test]
    fn virtual_loopback_serial_pair_full_duplex_and_mcu_sim() {
        let bus = EventBus::new();
        let mgr = SerialService::new(bus.clone());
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

        // 1. Single-port virtual MCU echo mode
        mgr.open("VCOM0", 115200, false).unwrap();
        mgr.send("VCOM0", b"AT+VER\r\n").unwrap();
        {
            let log = received.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].0, "VCOM0");
            assert!(log[0].1.contains("READY"));
        }

        // 2. Full-duplex VCOM0 <-> VCOM1 loopback mode
        mgr.open("VCOM1", 115200, false).unwrap();
        mgr.send("VCOM0", b"PWM=500\r\n").unwrap();
        mgr.send("VCOM1", b"ACK_FROM_B\r\n").unwrap();
        {
            let log = received.lock().unwrap();
            assert_eq!(log.len(), 3);
            assert_eq!(log[1], ("VCOM1".into(), "PWM=500\r\n".into()));
            assert_eq!(log[2], ("VCOM0".into(), "ACK_FROM_B\r\n".into()));
        }
        mgr.close_all();
    }

    #[test]
    fn serial_options_and_auto_logger_work_reliably() {
        assert_eq!(SerialDataBits::from_u8(7), SerialDataBits::Seven);
        assert_eq!(SerialFlowControl::from_label("RTS/CTS"), SerialFlowControl::Hardware);
        assert_eq!(SerialFlowControl::from_label("XON/XOFF"), SerialFlowControl::Software);
        assert_eq!(SerialFraming::from_label("8E1"), SerialFraming::E81);

        let bus = EventBus::new();
        let mgr = SerialService::new(bus);
        mgr.open_with_options(
            "VCOM0",
            SerialOpenOptions {
                baud_rate: 921600,
                data_bits: SerialDataBits::Seven,
                framing: SerialFraming::E81,
                flow_control: SerialFlowControl::Hardware,
                is_daplink: false,
            },
        )
        .unwrap();
        mgr.close_all();

        let log_path = std::env::temp_dir().join("test_ai_hil_autolog.log");
        let _ = std::fs::remove_file(&log_path);
        let mut logger = AutoLogger::new();
        logger.start(log_path.clone()).unwrap();
        assert!(logger.is_active());
        logger.write_entry("12:00:00.000", "RX", "BOOT OK");
        logger.write_entry("12:00:00.100", "TX", "AT+VER");
        logger.stop();
        assert!(!logger.is_active());
        assert!(logger.bytes_written() > 20);
        let content = std::fs::read_to_string(&log_path).unwrap();
        let _ = std::fs::remove_file(&log_path);
        assert!(content.contains("[RX] BOOT OK"));
        assert!(content.contains("[TX] AT+VER"));
    }
}
