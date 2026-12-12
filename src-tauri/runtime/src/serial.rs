//! Device owner shared by desktop adapters and native HIL. No Tauri dependency.
use crate::stream::Journal;
use hil_debug_core::capture::Capture;
use std::io::{Read, Write};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
pub type Observer = Arc<dyn Fn(&[u8], f64) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SerialConfigSnapshot {
    pub baudrate: u32,
    pub data_bits: u8,
    pub stop_bits: u8,
    pub parity: String,
    pub dtr: bool,
    pub rts: bool,
}

fn validate_baudrate(baud: u32) -> Result<u32, String> {
    if baud < 300 || baud > 4_000_000 {
        return Err("Invalid serial baudrate (expected 300..=4000000)".into());
    }
    Ok(baud)
}

fn parse_data_bits(val: u64) -> Result<(u8, serialport::DataBits), String> {
    match val {
        5 => Ok((5, serialport::DataBits::Five)),
        6 => Ok((6, serialport::DataBits::Six)),
        7 => Ok((7, serialport::DataBits::Seven)),
        8 => Ok((8, serialport::DataBits::Eight)),
        _ => Err("data_bits must be 5..8".into()),
    }
}

fn parse_parity(val: &str) -> Result<(String, serialport::Parity), String> {
    match val.trim().to_uppercase().as_str() {
        "N" | "NONE" => Ok(("N".into(), serialport::Parity::None)),
        "E" | "EVEN" => Ok(("E".into(), serialport::Parity::Even)),
        "O" | "ODD" => Ok(("O".into(), serialport::Parity::Odd)),
        _ => Err("Native serial parity supports N/E/O; mark/space unsupported".into()),
    }
}

fn parse_stop_bits(val: f64) -> Result<(u8, serialport::StopBits), String> {
    if val == 1.0 {
        Ok((1, serialport::StopBits::One))
    } else if val == 2.0 {
        Ok((2, serialport::StopBits::Two))
    } else {
        Err("Native serial stop_bits supports 1/2".into())
    }
}

pub struct ValidatedSerialReconfigure {
    pub baudrate: Option<u32>,
    pub data_bits: Option<(u8, serialport::DataBits)>,
    pub stop_bits: Option<(u8, serialport::StopBits)>,
    pub parity: Option<(String, serialport::Parity)>,
}

impl ValidatedSerialReconfigure {
    pub fn parse(
        baudrate: Option<u32>,
        data_bits: Option<u64>,
        stop_bits: Option<f64>,
        parity: Option<&str>,
    ) -> Result<Self, String> {
        if baudrate.is_none() && data_bits.is_none() && stop_bits.is_none() && parity.is_none() {
            return Err("At least one parameter (baudrate, data_bits, stop_bits, parity) is required".into());
        }
        Ok(Self {
            baudrate: match baudrate {
                Some(b) => Some(validate_baudrate(b)?),
                None => None,
            },
            data_bits: match data_bits {
                Some(bits) => Some(parse_data_bits(bits)?),
                None => None,
            },
            stop_bits: match stop_bits {
                Some(stop) => Some(parse_stop_bits(stop)?),
                None => None,
            },
            parity: match parity {
                Some(p) => Some(parse_parity(p)?),
                None => None,
            },
        })
    }
}

pub struct SerialSession {
    pub port_name: String,
    config: Mutex<SerialConfigSnapshot>,
    pub capture: Arc<Mutex<Capture>>,
    pub journal: Arc<Mutex<Journal>>,
    pub running: Arc<AtomicBool>,
    writer: Mutex<Box<dyn serialport::SerialPort>>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    started: Instant,
}
impl SerialSession {
    pub fn open(port: &str, baud: u32, observer: Option<Observer>) -> Result<Arc<Self>, String> {
        Self::open_options(port, baud, observer, &serde_json::json!({}))
    }
    pub fn open_options(
        port: &str,
        baud: u32,
        observer: Option<Observer>,
        options: &serde_json::Value,
    ) -> Result<Arc<Self>, String> {
        if port.is_empty() {
            return Err("Invalid serial configuration".into());
        }
        validate_baudrate(baud).map_err(|_| "Invalid serial configuration".to_string())?;
        let (data_bits_num, bits) = parse_data_bits(options["data_bits"].as_u64().unwrap_or(8))?;
        let (parity_str, parity) = parse_parity(options["parity"].as_str().unwrap_or("N"))?;
        let (stop_bits_num, stop) = parse_stop_bits(options["stop_bits"].as_f64().unwrap_or(1.))?;
        let dtr_explicit = options.get("initial_dtr").and_then(|v| v.as_bool()).is_some();
        let rts_explicit = options.get("initial_rts").and_then(|v| v.as_bool()).is_some();
        let initial_dtr = options["initial_dtr"].as_bool().unwrap_or(false);
        let initial_rts = options["initial_rts"].as_bool().unwrap_or(false);
        let mut writer = serialport::new(port, baud)
            .data_bits(bits)
            .parity(parity)
            .stop_bits(stop)
            .timeout(Duration::from_millis(20))
            .open()
            .map_err(|e| e.to_string())?;
        if let Err(e) = writer.write_data_terminal_ready(initial_dtr) {
            if dtr_explicit {
                return Err(e.to_string());
            }
        }
        if let Err(e) = writer.write_request_to_send(initial_rts) {
            if rts_explicit {
                return Err(e.to_string());
            }
        }
        let mut reader = writer.try_clone().map_err(|e| e.to_string())?;
        let capture = Arc::new(Mutex::new(Capture::new(port)));
        let journal = Arc::new(Mutex::new(Journal::default()));
        let running = Arc::new(AtomicBool::new(true));
        let started = Instant::now();
        let session = Arc::new(Self {
            port_name: port.into(),
            config: Mutex::new(SerialConfigSnapshot {
                baudrate: baud,
                data_bits: data_bits_num,
                stop_bits: stop_bits_num,
                parity: parity_str,
                dtr: initial_dtr,
                rts: initial_rts,
            }),
            capture: capture.clone(),
            journal: journal.clone(),
            running: running.clone(),
            writer: Mutex::new(writer),
            reader: Mutex::new(None),
            started,
        });
        let handle = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while running.load(Ordering::SeqCst) {
                match reader.read(&mut buffer) {
                    Ok(0) => {}
                    Ok(n) => {
                        let stamp = started.elapsed().as_secs_f64() * 1000.;
                        capture.lock().unwrap().append("RX", &buffer[..n], None);
                        journal.lock().unwrap().append(&buffer[..n], stamp);
                        if let Some(callback) = &observer {
                            callback(&buffer[..n], stamp);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(e) => {
                        journal.lock().unwrap().error = Some(e.to_string());
                        break;
                    }
                }
            }
            running.store(false, Ordering::SeqCst);
            capture
                .lock()
                .unwrap()
                .append("INFO", &[], Some("Connection closed".into()));
            let _ = capture.lock().unwrap().stop();
        });
        *session.reader.lock().unwrap() = Some(handle);
        Ok(session)
    }
    pub fn elapsed_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.
    }
    pub fn write(&self, data: &[u8]) -> Result<usize, String> {
        if !self.running.load(Ordering::SeqCst) {
            return Err("Serial disconnected".into());
        }
        let mut port = self.writer.lock().unwrap();
        let result = write_all_abortable(&mut *port, data, &self.running, Duration::from_secs(5));
        match result {
            Ok(written) => {
                self.capture.lock().unwrap().append("TX", &data[..written], None);
                Ok(written)
            }
            Err((written, e)) => {
                if written > 0 {
                    self.capture.lock().unwrap().append("TX", &data[..written], None);
                }
                self.capture.lock().unwrap().append(
                    "ERROR",
                    &data[written..],
                    Some(format!("TX outcome unknown after {written} bytes: {e}")),
                );
                Err(e)
            }
        }
    }
    pub fn baudrate(&self) -> u32 {
        self.config.lock().unwrap().baudrate
    }
    pub fn config_snapshot(&self) -> SerialConfigSnapshot {
        self.config.lock().unwrap().clone()
    }
    pub fn reconfigure(
        &self,
        baudrate: Option<u32>,
        data_bits: Option<u64>,
        stop_bits: Option<f64>,
        parity: Option<&str>,
    ) -> Result<SerialConfigSnapshot, String> {
        let parsed = ValidatedSerialReconfigure::parse(baudrate, data_bits, stop_bits, parity)?;
        if !self.running.load(Ordering::SeqCst) {
            return Err("Serial disconnected".into());
        }
        let mut port = self.writer.lock().unwrap();
        if let Some(b) = parsed.baudrate {
            port.set_baud_rate(b).map_err(|e| e.to_string())?;
            self.config.lock().unwrap().baudrate = b;
        }
        if let Some((num, db)) = parsed.data_bits {
            port.set_data_bits(db).map_err(|e| e.to_string())?;
            self.config.lock().unwrap().data_bits = num;
        }
        if let Some((sym, par)) = parsed.parity {
            port.set_parity(par).map_err(|e| e.to_string())?;
            self.config.lock().unwrap().parity = sym;
        }
        if let Some((num, sb)) = parsed.stop_bits {
            port.set_stop_bits(sb).map_err(|e| e.to_string())?;
            self.config.lock().unwrap().stop_bits = num;
        }
        Ok(self.config.lock().unwrap().clone())
    }
    pub fn set_dtr(&self, level: bool) -> Result<(), String> {
        let mut port = self.writer.lock().unwrap();
        port.write_data_terminal_ready(level)
            .map_err(|e| e.to_string())?;
        self.config.lock().unwrap().dtr = level;
        Ok(())
    }
    pub fn set_rts(&self, level: bool) -> Result<(), String> {
        let mut port = self.writer.lock().unwrap();
        port.write_request_to_send(level)
            .map_err(|e| e.to_string())?;
        self.config.lock().unwrap().rts = level;
        Ok(())
    }
    pub fn close(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        if let Some(reader) = self.reader.lock().unwrap().take() {
            reader.join().map_err(|_| "Serial reader panicked")?;
        }
        Ok(())
    }
}
impl Drop for SerialSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
impl crate::reset::ResetLines for SerialSession {
    fn dtr(&self, level: bool) -> Result<(), String> {
        self.set_dtr(level)
    }
    fn rts(&self, level: bool) -> Result<(), String> {
        self.set_rts(level)
    }
}

fn write_all_abortable(
    writer: &mut impl Write,
    data: &[u8],
    running: &AtomicBool,
    stall_timeout: Duration,
) -> Result<usize, (usize, String)> {
    const CHUNK_SIZE: usize = 4096;
    let mut total_written = 0usize;
    for chunk in data.chunks(CHUNK_SIZE) {
        let mut offset = 0usize;
        let mut last_progress = Instant::now();
        while offset < chunk.len() {
            if !running.load(Ordering::SeqCst) {
                return Err((total_written, "Serial disconnected (write aborted)".into()));
            }
            match writer.write(&chunk[offset..]) {
                Ok(0) => {
                    return Err((total_written, "Serial write returned 0 bytes".into()));
                }
                Ok(n) => {
                    offset += n;
                    total_written += n;
                    last_progress = Instant::now();
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    if last_progress.elapsed() >= stall_timeout {
                        return Err((
                            total_written,
                            "Serial write timed out (flow control or target stalled)".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => {
                    return Err((total_written, e.to_string()));
                }
            }
        }
    }
    if !running.load(Ordering::SeqCst) {
        return Err((total_written, "Serial disconnected before flush".into()));
    }
    writer.flush().map_err(|e| (total_written, e.to_string()))?;
    Ok(total_written)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PartialSlowWriter {
        chunks: Vec<u8>,
        max_per_write: usize,
        would_block_every: usize,
        calls: usize,
    }

    impl Write for PartialSlowWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.would_block_every > 0 && self.calls % self.would_block_every == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "simulated timeout"));
            }
            let n = buf.len().min(self.max_per_write);
            self.chunks.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_all_abortable_handles_large_chunked_writes_and_cancellation() {
        let running = AtomicBool::new(true);
        let payload = vec![0xA5; 10_000];
        let mut writer = PartialSlowWriter { chunks: Vec::new(), max_per_write: 512, would_block_every: 3, calls: 0 };
        let n = write_all_abortable(&mut writer, &payload, &running, Duration::from_secs(2)).unwrap();
        assert_eq!(n, 10_000);
        assert_eq!(writer.chunks.len(), 10_000);

        running.store(false, Ordering::SeqCst);
        let err = write_all_abortable(&mut writer, &payload, &running, Duration::from_secs(2)).unwrap_err();
        assert_eq!(err.0, 0);
        assert!(err.1.contains("aborted"));
    }

    #[test]
    fn serial_reconfigure_validation_rejects_invalid_options() {
        assert!(ValidatedSerialReconfigure::parse(None, None, None, None).is_err());
        assert!(ValidatedSerialReconfigure::parse(Some(100), None, None, None).is_err());
        assert!(ValidatedSerialReconfigure::parse(Some(115200), Some(9), None, None).is_err());
        assert!(ValidatedSerialReconfigure::parse(Some(115200), None, Some(1.5), None).is_err());
        assert!(ValidatedSerialReconfigure::parse(Some(115200), None, None, Some("M")).is_err());
        let ok = ValidatedSerialReconfigure::parse(Some(921600), Some(8), Some(1.0), Some("even")).unwrap();
        assert_eq!(ok.baudrate, Some(921600));
        assert_eq!(ok.data_bits.unwrap().0, 8);
        assert_eq!(ok.stop_bits.unwrap().0, 1);
        assert_eq!(ok.parity.unwrap().0, "E");
    }
}
