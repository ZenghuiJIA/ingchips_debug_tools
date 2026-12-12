use crate::serial::SerialSession;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
static PORTS: OnceLock<Mutex<BTreeMap<String, (Arc<SerialSession>, u64)>>> = OnceLock::new();
fn registry() -> &'static Mutex<BTreeMap<String, (Arc<SerialSession>, u64)>> {
    PORTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}
fn normalize_port_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .unwrap_or(trimmed);
    if stripped.to_ascii_uppercase().starts_with("COM") {
        stripped.to_ascii_uppercase()
    } else {
        trimmed.to_string()
    }
}
fn resolve(args: &Value) -> Result<(String, Arc<SerialSession>, u64), String> {
    let ports = registry().lock().unwrap();
    if let Some(raw_port) = args["port_name"].as_str() {
        let port = normalize_port_name(raw_port);
        if let Some((session, cursor)) = ports.get(&port) {
            return Ok((port, session.clone(), *cursor));
        }
        return Err("Requested serial port is not open".into());
    }
    if ports.len() != 1 {
        return Err("Select an explicit port when zero/multiple sessions exist".into());
    }
    let (port, (session, cursor)) = ports.iter().next().unwrap();
    Ok((port.clone(), session.clone(), *cursor))
}
pub fn dispatch(method: &str, args: &Value) -> Result<Value, String> {
    match method {
        "list_serial_ports" => {
            let ports = registry().lock().unwrap();
            let list = serialport::available_ports().map_err(|e| e.to_string())?;
            Ok(json!(list.into_iter().map(|p|{let(description,hwid)=match p.port_type{serialport::SerialPortType::UsbPort(info)=>(info.product.unwrap_or_default(),format!("USB VID:PID={:04X}:{:04X} SER={}",info.vid,info.pid,info.serial_number.unwrap_or_default())),_=> (String::new(),String::new())};json!({"port":p.port_name,"description":description,"hwid":hwid,"is_open":ports.contains_key(&p.port_name),"is_default":ports.len()==1&&ports.contains_key(&p.port_name)})}).collect::<Vec<_>>()))
        }
        "open_serial_port" => {
            let raw = args["port_name"].as_str().ok_or("port_name required")?;
            let port = normalize_port_name(raw);
            let baud = crate::config::integer(
                args.get("baudrate").unwrap_or(&json!(115200)),
                "baudrate",
                300,
                4000000,
            )? as u32;
            let mut ports = registry().lock().unwrap();
            if let Some((s, _)) = ports.get(&port) {
                if s.baudrate() != baud {
                    return Err("Port already open at another baud rate".into());
                }
                return Ok(json!({"status":"already_open","port":port,"baudrate":baud}));
            }
            let session = SerialSession::open_options(&port, baud, None, args)?;
            ports.insert(port.clone(), (session, 0));
            Ok(
                json!({"status":"opened","port":port,"baudrate":baud,"open_ports":ports.keys().collect::<Vec<_>>(),"total_open_ports":ports.len()}),
            )
        }
        "close_serial_port" => {
            let (port, _, _) = resolve(args)?;
            let (s, _) = registry()
                .lock()
                .unwrap()
                .remove(&port)
                .ok_or("Session ended")?;
            s.close()?;
            Ok(
                json!({"status":"closed","port":port,"remaining_open_ports":registry().lock().unwrap().keys().collect::<Vec<_>>()}),
            )
        }
        "send_serial_data" => {
            let (port, s, _) = resolve(args)?;
            let data = args["data"].as_str().ok_or("data must be text/HEX")?;
            let mut bytes = if args["is_hex"] == true {
                hil_debug_core::capture::unhex(data)?
            } else {
                data.as_bytes().into()
            };
            if args["append_crlf"] == true {
                bytes.extend(b"\r\n");
            }
            let n = s.write(&bytes)?;
            Ok(json!({"status":"sent","port":port,"bytes_sent":n}))
        }
        "set_serial_lines" => {
            let (port, s, _) = resolve(args)?;
            let dtr = args.get("dtr").and_then(|v| v.as_bool());
            let rts = args.get("rts").and_then(|v| v.as_bool());
            if dtr.is_none() && rts.is_none() {
                return Err("At least one of dtr or rts must be specified".into());
            }
            if let Some(level) = dtr {
                s.set_dtr(level)?;
            }
            if let Some(level) = rts {
                s.set_rts(level)?;
            }
            let snap = s.config_snapshot();
            Ok(json!({"status":"ok","port":port,"dtr":snap.dtr,"rts":snap.rts}))
        }
        "reconfigure_serial" => {
            let (port, s, _) = resolve(args)?;
            let baudrate = match args.get("baudrate") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    crate::config::integer(v, "baudrate", 300, 4_000_000)? as u32,
                ),
            };
            let data_bits = match args.get("data_bits") {
                None | Some(Value::Null) => None,
                Some(v) => Some(crate::config::integer(v, "data_bits", 5, 8)? as u64),
            };
            let stop_bits = match args.get("stop_bits") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_f64().ok_or("stop_bits must be numeric (1 or 2)")?),
            };
            let parity = match args.get("parity") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_str().ok_or("parity must be a string (N/E/O)")?),
            };
            let snap = s.reconfigure(baudrate, data_bits, stop_bits, parity)?;
            Ok(json!({
                "status":"ok",
                "port":port,
                "baudrate":snap.baudrate,
                "data_bits":snap.data_bits,
                "stop_bits":snap.stop_bits,
                "parity":snap.parity,
                "dtr":snap.dtr,
                "rts":snap.rts
            }))
        }
        "reset_serial" => {
            let (port, s, _) = resolve(args)?;
            let seq = args.get("sequence").and_then(|v| v.as_str()).unwrap_or("reset");
            let is_bootloader = match seq {
                "reset" | "normal_reset" => false,
                "bootloader" | "bootloader_reset" => true,
                other => return Err(format!("Unsupported reset sequence: {other}")),
            };
            let is_daplink = serialport::available_ports()
                .unwrap_or_default()
                .into_iter()
                .find(|p| normalize_port_name(&p.port_name).eq_ignore_ascii_case(&port))
                .map_or(false, |p| match p.port_type {
                    serialport::SerialPortType::UsbPort(u) => {
                        let pr = u.product.unwrap_or_default().to_lowercase();
                        let mfg = u.manufacturer.unwrap_or_default().to_lowercase();
                        u.vid == 0x0D28 || pr.contains("dap") || pr.contains("cmsis") || mfg.contains("dap") || mfg.contains("cmsis")
                    }
                    _ => false,
                });
            if !is_daplink {
                return Err("Standalone serial reset requires verified DAPLink adapter wiring; use set_serial_lines with explicit polarity for other adapters".into());
            }
            s.set_rts(is_bootloader)?;
            std::thread::sleep(Duration::from_millis(if is_bootloader { 500 } else { 50 }));
            s.set_dtr(true)?;
            std::thread::sleep(Duration::from_millis(100));
            let dtr_res = s.set_dtr(false);
            if is_bootloader {
                std::thread::sleep(Duration::from_millis(80));
                let _ = s.set_rts(false);
            }
            dtr_res?;
            Ok(json!({"status":"ok","port":port,"sequence":seq}))
        }
        "read_serial_data" => {
            let (port, s, mut cursor) = resolve(args)?;
            let count = crate::config::integer(
                args.get("max_bytes").unwrap_or(&json!(4096)),
                "max_bytes",
                1,
                1024 * 1024,
            )? as usize;
            let seconds = match args.get("timeout") {
                None | Some(Value::Null) => 0.5,
                Some(v) => v.as_f64().ok_or("timeout must be a number in 0..30 seconds")?,
            };
            if !seconds.is_finite() || seconds < 0. || seconds > 30. {
                return Err("timeout must be 0..30 seconds".into());
            }
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            let mut bytes = vec![];
            let mut gap = false;
            let total = loop {
                let read_res = s.journal.lock().unwrap().read(cursor);
                match read_res {
                    Ok((chunks, end)) => {
                        for c in chunks {
                            bytes.extend(c.data);
                        }
                        if !bytes.is_empty() || Instant::now() >= until {
                            break end;
                        }
                    }
                    Err(err) if err.contains("overrun") => {
                        // Recover from ring-buffer overrun by advancing cursor to oldest retained
                        // byte so still-buffered data is not discarded, while surfacing `gap: true`.
                        gap = true;
                        let oldest = s.journal.lock().unwrap().oldest_offset();
                        cursor = oldest;
                        if let Some((_, c)) = registry().lock().unwrap().get_mut(&port) {
                            *c = oldest;
                        }
                        continue;
                    }
                    Err(err) => return Err(err),
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            bytes.truncate(count);
            if args["clear_buffer"] != false {
                if let Some((_, c)) = registry().lock().unwrap().get_mut(&port) {
                    *c = cursor + bytes.len() as u64;
                }
            }
            let format = args["format"].as_str().unwrap_or("text");
            if !["text", "hex"].contains(&format) {
                return Err("format must be text/hex".into());
            }
            Ok(
                json!({"port":port,"bytes_read":bytes.len(),"format":format,"data":if format=="hex"{hil_debug_core::capture::hex(&bytes).to_uppercase()}else{String::from_utf8_lossy(&bytes).into_owned()},"has_more":total>cursor+bytes.len()as u64,"gap":gap}),
            )
        }
        _ => Err("Unknown serial operation".into()),
    }
}
pub fn close_all() {
    let sessions = std::mem::take(&mut *registry().lock().unwrap());
    for (_, (s, _)) in sessions {
        let _ = s.close();
    }
}
