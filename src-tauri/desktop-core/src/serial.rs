use crate::checksum::{append_checksum, parse_hex_bytes, ChecksumAlgo};
use crate::event_bus::{BackendEvent, EventBus, SerialRxEvent, WaveformPoint, WaveformPointsEvent};
use serde::{Deserialize, Serialize};
use serialport::{SerialPort, SerialPortType};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct ActivePort {
    writer: Arc<Mutex<Box<dyn SerialPort>>>,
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
        let Ok(ports) = serialport::available_ports() else {
            return Vec::new();
        };
        ports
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
            .collect()
    }

    pub fn open(&self, port_name: &str, baud_rate: u32, is_daplink: bool) -> Result<(), String> {
        self.open_with_framing(port_name, baud_rate, SerialFraming::N81, is_daplink)
    }

    pub fn open_with_framing(
        &self,
        port_name: &str,
        baud_rate: u32,
        framing: SerialFraming,
        is_daplink: bool,
    ) -> Result<(), String> {
        self.close(port_name);
        let (parity, stop_bits) = match framing {
            SerialFraming::N81 => (serialport::Parity::None, serialport::StopBits::One),
            SerialFraming::E81 => (serialport::Parity::Even, serialport::StopBits::One),
            SerialFraming::O81 => (serialport::Parity::Odd, serialport::StopBits::One),
            SerialFraming::N82 => (serialport::Parity::None, serialport::StopBits::Two),
        };
        let port = serialport::new(port_name, baud_rate)
            .data_bits(serialport::DataBits::Eight)
            .parity(parity)
            .stop_bits(stop_bits)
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
                writer: Arc::new(Mutex::new(port)),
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
            let mut buf = [0u8; 8192];
            let mut line_acc = String::with_capacity(1024);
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
                        // O(N) telemetry extraction (skipped when disabled)
                        if telemetry_enabled.load(Ordering::Relaxed) {
                            let text = String::from_utf8_lossy(&shared_bytes);
                            line_acc.push_str(&text);
                            if line_acc.len() > 16384 {
                                line_acc.clear();
                            }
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
                                        port: port_key.clone(),
                                        points: pts,
                                    }));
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
        let writer = {
            let guard = self.sessions.lock().unwrap();
            let sess = guard
                .get(port_name)
                .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
            Arc::clone(&sess.writer)
        };
        let mut w = writer.lock().unwrap();
        w.write_all(data).map_err(|e| format!("发送失败: {}", e))?;
        let _ = w.flush();
        Ok(data.len())
    }

    pub fn set_dtr(&self, port_name: &str, level: bool) -> Result<(), String> {
        let mut guard = self.sessions.lock().unwrap();
        let sess = guard
            .get_mut(port_name)
            .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
        sess.writer
            .lock()
            .unwrap()
            .write_data_terminal_ready(level)
            .map_err(|e| e.to_string())?;
        sess.dtr = level;
        Ok(())
    }

    pub fn set_rts(&self, port_name: &str, level: bool) -> Result<(), String> {
        let mut guard = self.sessions.lock().unwrap();
        let sess = guard
            .get_mut(port_name)
            .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
        sess.writer
            .lock()
            .unwrap()
            .write_request_to_send(level)
            .map_err(|e| e.to_string())?;
        sess.rts = level;
        Ok(())
    }

    pub fn execute_reset_sequence(&self, port_name: &str, bootloader: bool) -> Result<(), String> {
        let (writer, is_daplink) = {
            let guard = self.sessions.lock().unwrap();
            let sess = guard
                .get(port_name)
                .ok_or_else(|| format!("串口 {} 未连接", port_name))?;
            (Arc::clone(&sess.writer), sess.is_daplink)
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
    }
}
