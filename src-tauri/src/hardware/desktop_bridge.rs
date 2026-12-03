use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::AppHandle;

use super::serial_manager::{normalize_port_key, SerialManager};

static BRIDGE_RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize)]
struct BridgeRequest {
    action: String,
    #[serde(default)]
    access_mode: Option<String>,
    #[serde(default)]
    seq_type: Option<String>,
    #[serde(default)]
    sequence: Option<String>,
    port_name: Option<String>,
    baudrate: Option<u32>,
    #[serde(default)]
    data_bits: Option<u64>,
    #[serde(default)]
    stop_bits: Option<f64>,
    #[serde(default)]
    parity: Option<String>,
    #[serde(default)]
    dtr: Option<bool>,
    #[serde(default)]
    rts: Option<bool>,
    data: Option<String>,
    is_hex: Option<bool>,
    append_crlf: Option<bool>,
    format: Option<String>,
    max_bytes: Option<usize>,
    clear_buffer: Option<bool>,
    after_cursor: Option<u64>,
    #[serde(default)]
    include_tx: Option<bool>,
}

fn decode_hex_str(s: &str) -> Vec<u8> {
    let clean: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let mut b = Vec::new();
    for i in (0..clean.len()).step_by(2) {
        if i + 2 <= clean.len() {
            if let Ok(val) = u8::from_str_radix(&clean[i..i+2], 16) {
                b.push(val);
            }
        }
    }
    b
}

fn parse_hex_strict(s: &str) -> Result<Vec<u8>, String> {
    let mut clean = String::new();
    for token in s.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ':' || c == '-') {
        let token = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if token.is_empty() {
            continue;
        }
        for ch in token.chars() {
            if !ch.is_ascii_hexdigit() {
                return Err(format!("Invalid hex character: '{}'", ch));
            }
            clean.push(ch);
        }
    }
    if clean.len() % 2 != 0 {
        return Err("HEX payload must have an even number of nibbles".into());
    }
    let mut bytes = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let val = u8::from_str_radix(&clean[i..i + 2], 16).map_err(|e| e.to_string())?;
        bytes.push(val);
    }
    Ok(bytes)
}

fn busy_response(port: &str, message: &str) -> Value {
    json!({
        "status": "resource_busy",
        "resource": format!("serial:{}", port),
        "owner": "desktop-ui",
        "retryable": true,
        "message": message
    })
}

fn map_serial_error(port: &str, err: String) -> Value {
    let lower = err.to_lowercase();
    if lower.contains("transaction") || lower.contains("reset") || lower.contains("烧录") {
        busy_response(port, &err)
    } else {
        json!({"status": "error", "message": err})
    }
}

fn resolve_target_port(req_port: Option<&str>, serial: &SerialManager) -> Result<String, Value> {
    if let Some(p) = req_port {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return Ok(normalize_port_key(trimmed));
        }
    }
    serial
        .list_active_sessions()
        .into_iter()
        .next()
        .ok_or_else(|| json!({"status": "error", "message": "No port specified and no active desktop session"}))
}

pub struct DesktopBridgeServer;

impl DesktopBridgeServer {
    pub fn get_bridge_file_path() -> PathBuf {
        std::env::temp_dir().join("ai-hil-serial-bridge.json")
    }

    pub fn start(app: AppHandle, serial_mgr: Arc<SerialManager>) -> Result<u16, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to bind local loopback bridge: {}", e))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to get local port: {}", e))?
            .port();

        let bridge_info = json!({
            "pid": std::process::id(),
            "port": port,
            "version": env!("CARGO_PKG_VERSION")
        });

        serial_mgr.set_app_handle(app.clone());
        let bridge_file = Self::get_bridge_file_path();
        let _ = std::fs::write(&bridge_file, bridge_info.to_string());
        println!("[DesktopBridge] Serial IPC Bridge listening on 127.0.0.1:{}, registered to {:?}", port, bridge_file);

        BRIDGE_RUNNING.store(true, Ordering::SeqCst);

        let app_clone = app.clone();
        let serial_clone = Arc::clone(&serial_mgr);
        let cursors: Arc<Mutex<HashMap<String, u64>>> = Arc::new(Mutex::new(HashMap::new()));

        thread::spawn(move || {
            for stream in listener.incoming() {
                if !BRIDGE_RUNNING.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(s) => {
                        let app_h = app_clone.clone();
                        let sm = Arc::clone(&serial_clone);
                        let cur_map = Arc::clone(&cursors);
                        thread::spawn(move || {
                            Self::handle_client(s, app_h, sm, cur_map);
                        });
                    }
                    Err(e) => {
                        eprintln!("[DesktopBridge] accept error: {}", e);
                    }
                }
            }
            let _ = std::fs::remove_file(Self::get_bridge_file_path());
        });

        Ok(port)
    }

    pub fn stop() {
        BRIDGE_RUNNING.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_file(Self::get_bridge_file_path());
    }

    fn handle_client(
        mut stream: TcpStream,
        app: AppHandle,
        serial: Arc<SerialManager>,
        cursors: Arc<Mutex<HashMap<String, u64>>>,
    ) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let reader = match stream.try_clone() {
            Ok(s) => BufReader::new(s),
            Err(_) => return,
        };

        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if line.trim().is_empty() {
                continue;
            }

            let req: BridgeRequest = match serde_json::from_str(&line) {
                Ok(r) => r,
                Err(e) => {
                    let err_resp = json!({"status": "error", "message": format!("Invalid JSON: {}", e)});
                    let _ = writeln!(stream, "{}", err_resp);
                    let _ = stream.flush();
                    continue;
                }
            };

            let resp = Self::dispatch_action(&req, &app, &serial, &cursors);
            let _ = writeln!(stream, "{}", resp);
            let _ = stream.flush();
        }
    }

    fn dispatch_action(
        req: &BridgeRequest,
        _app: &AppHandle,
        serial: &Arc<SerialManager>,
        cursors: &Arc<Mutex<HashMap<String, u64>>>,
    ) -> Value {
        Self::dispatch_action_core(req, serial, cursors)
    }

    fn dispatch_action_core(
        req: &BridgeRequest,
        serial: &Arc<SerialManager>,
        cursors: &Arc<Mutex<HashMap<String, u64>>>,
    ) -> Value {
        let shared_control = serial.is_mcp_control_enabled();
        match req.action.as_str() {
            "ping" => json!({
                "status": "ok",
                "app": "ai-hil-debugger",
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
                "control_mode": if shared_control { "shared" } else { "ui_locked" },
            }),

            "list_ports" | "list_serial_ports" => {
                let physical_ports = SerialManager::list_ports();
                let active_sessions = serial.list_active_sessions();
                let mut ports_out = Vec::new();

                for p in physical_ports {
                    let is_active = active_sessions.iter().any(|s| s.eq_ignore_ascii_case(&p.port_name));
                    ports_out.push(json!({
                        "port": p.port_name,
                        "description": p.description,
                        "is_open": is_active,
                        "shared_with_vue": is_active,
                        "is_default": active_sessions.first().map_or(false, |first| first.eq_ignore_ascii_case(&p.port_name))
                    }));
                }
                json!({
                    "status": "ok",
                    "ports": ports_out,
                    "active_sessions": active_sessions,
                    "owner": "desktop-ui",
                    "access": if shared_control { "shared" } else { "read_only" },
                    "mcp_control_enabled": shared_control
                })
            }

            "get_ui_state" => json!({
                "status": "ok",
                "owner": "desktop-ui",
                "pid": std::process::id(),
                "control_mode": if shared_control { "shared" } else { "ui_locked" },
                "mcp_control_enabled": shared_control,
                "serial_sessions": serial.session_snapshots(),
                "capabilities": {
                    "serial_read": true,
                    "serial_read_tx": true,
                    "serial_open": shared_control,
                    "serial_write": shared_control,
                    "serial_close": shared_control,
                    "serial_reset": shared_control,
                    "serial_lines": shared_control,
                    "serial_reconfigure": shared_control
                }
            }),

            "get_serial_snapshot" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                let after = req.after_cursor.unwrap_or(0);
                let limit = req.max_bytes.unwrap_or(200).clamp(1, 1000);
                match serial.capture_page(&port, after, limit) {
                    Ok(page) => json!({
                        "status": "ok",
                        "owner": "desktop-ui",
                        "port": port,
                        "read_only": !shared_control,
                        "control_mode": if shared_control { "shared" } else { "ui_locked" },
                        "page": page
                    }),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }

            "open_port" | "open_serial_port" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                let baud = req.baudrate.unwrap_or(115200);
                let access_mode = req.access_mode.as_deref().unwrap_or("observe");
                if !matches!(access_mode, "observe" | "control" | "shared") {
                    return json!({"status": "error", "message": "access_mode must be observe, control, or shared"});
                }

                let active_match = serial.list_active_sessions().iter().any(|s| s.eq_ignore_ascii_case(&port));
                if access_mode == "observe" {
                    if active_match {
                        return json!({
                            "status": "shared_read_only",
                            "port": port,
                            "baudrate": baud,
                            "message": "Port is shared with Vue desktop in read-only mode",
                            "shared": true,
                            "owner": "desktop-ui",
                            "read_only": true
                        });
                    }
                    return busy_response(&port, "端口未在桌面 UI 打开；请先在 UI 打开或以 control/shared 模式请求协同打开");
                }

                if !shared_control {
                    return busy_response(&port, "串口已锁定为 UI 只读保护；请在串口终端开启协同控制后再操作");
                }

                match serial.open_for_mcp(&port, baud, req.data_bits, req.stop_bits, req.parity.as_deref()) {
                    Ok((already_open, mut snapshot)) => {
                        if let Some(obj) = snapshot.as_object_mut() {
                            obj.insert("status".into(), json!(if already_open { "shared_control" } else { "opened" }));
                            obj.insert("already_open".into(), json!(already_open));
                            obj.insert("shared".into(), json!(true));
                            obj.insert("read_only".into(), json!(false));
                            obj.insert("control_mode".into(), json!("shared"));
                            obj.insert("message".into(), json!(if already_open {
                                "Attached to active desktop UI serial session in shared read/write mode"
                            } else {
                                "Opened serial session via desktop bridge in shared mode"
                            }));
                        }
                        snapshot
                    }
                    Err(e) => map_serial_error(&port, e),
                }
            }

            "close_port" | "close_serial_port" => {
                let port_hint = req.port_name.as_deref().map(normalize_port_key)
                    .or_else(|| serial.list_active_sessions().into_iter().next())
                    .unwrap_or_else(|| "unknown".into());
                if !shared_control {
                    return busy_response(&port_hint, "串口已锁定为 UI 只读保护；MCP 不能关闭或分离会话");
                }
                match serial.close_for_mcp(req.port_name.as_deref()) {
                    Ok((closed_physical, resolved)) => json!({
                        "status": if closed_physical { "closed" } else { "detached" },
                        "closed_physical": closed_physical,
                        "port": resolved.unwrap_or(port_hint),
                        "owner": "desktop-ui",
                        "message": if closed_physical {
                            "Closed MCP-opened serial session"
                        } else {
                            "Detached MCP bridge from UI-owned serial session without closing desktop port"
                        }
                    }),
                    Err(e) => map_serial_error(&port_hint, e),
                }
            }

            "send_serial_data" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                if !shared_control {
                    return busy_response(&port, "串口已锁定为 UI 只读保护；MCP 无法写入，请在串口终端切换为协同控制模式");
                }
                let raw_data = req.data.as_deref().unwrap_or("");
                let is_hex = req.is_hex.unwrap_or(false);
                let bytes = if is_hex {
                    match parse_hex_strict(raw_data) {
                        Ok(b) => b,
                        Err(e) => return json!({"status": "error", "message": e}),
                    }
                } else {
                    let mut b = raw_data.as_bytes().to_vec();
                    if req.append_crlf.unwrap_or(false) && !b.ends_with(b"\r\n") {
                        b.extend_from_slice(b"\r\n");
                    }
                    b
                };
                if bytes.is_empty() {
                    return json!({"status": "error", "message": "Serial payload cannot be empty"});
                }
                match serial.write_from_mcp(&bytes, Some(&port)) {
                    Ok((written, resolved_port, session_id)) => json!({
                        "status": "ok",
                        "port": resolved_port,
                        "session_id": session_id,
                        "bytes_sent": written,
                        "owner": "desktop-ui",
                        "shared": true,
                        "control_mode": "shared"
                    }),
                    Err(e) => map_serial_error(&port, e),
                }
            }

            "set_serial_lines" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                if !shared_control {
                    return busy_response(&port, "串口已锁定为 UI 只读保护；MCP 无法控制 DTR/RTS 引脚");
                }
                match serial.set_lines_with_source(Some(&port), req.dtr, req.rts, "mcp") {
                    Ok(mut payload) => {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("status".into(), json!("ok"));
                            obj.insert("owner".into(), json!("desktop-ui"));
                            obj.insert("shared".into(), json!(true));
                        }
                        payload
                    }
                    Err(e) => map_serial_error(&port, e),
                }
            }

            "reconfigure_serial" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                if !shared_control {
                    return busy_response(&port, "串口已锁定为 UI 只读保护；MCP 无法修改串口参数");
                }
                match serial.reconfigure_with_source(
                    Some(&port),
                    req.baudrate,
                    req.data_bits,
                    req.stop_bits,
                    req.parity.as_deref(),
                    "mcp",
                ) {
                    Ok(mut payload) => {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("status".into(), json!("ok"));
                            obj.insert("owner".into(), json!("desktop-ui"));
                            obj.insert("shared".into(), json!(true));
                        }
                        payload
                    }
                    Err(e) => map_serial_error(&port, e),
                }
            }

            "reset_serial" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };
                if !shared_control {
                    return busy_response(&port, "串口已锁定为 UI 只读保护；MCP 无法执行 RTS/DTR 复位");
                }
                let seq = req.sequence.as_deref().or(req.seq_type.as_deref()).unwrap_or("reset");
                let is_bootloader = match seq {
                    "reset" | "normal_reset" => false,
                    "bootloader" | "bootloader_reset" => true,
                    other => return json!({"status": "error", "message": format!("Unsupported reset sequence: {}", other)}),
                };
                match serial.execute_reset_from(is_bootloader, Some(&port), "mcp") {
                    Ok(()) => json!({
                        "status": "ok",
                        "port": port,
                        "sequence": seq,
                        "owner": "desktop-ui",
                        "shared": true
                    }),
                    Err(e) => map_serial_error(&port, e),
                }
            }

            "read_serial_data" => {
                let port = match resolve_target_port(req.port_name.as_deref(), serial) {
                    Ok(p) => p,
                    Err(err_val) => return err_val,
                };

                let format_type = req.format.as_deref().unwrap_or("text");
                let max_bytes = req.max_bytes.unwrap_or(4096);
                let clear_buf = req.clear_buffer.unwrap_or(true);
                let include_tx = req.include_tx.unwrap_or(false);

                let mut cur_guard = cursors.lock().unwrap();
                let last_cursor = if let Some(c) = req.after_cursor {
                    c
                } else {
                    *cur_guard.get(&port).unwrap_or(&0)
                };

                match serial.capture_page(&port, last_cursor, 500) {
                    Ok(page) => {
                        let mut gathered_bytes = Vec::new();
                        let mut structured_events = Vec::new();
                        let mut formatted_lines = Vec::new();
                        let mut latest_seq = last_cursor;

                        for ev in &page.events {
                            if ev.seq > latest_seq {
                                latest_seq = ev.seq;
                            }
                            if ev.direction == "RX" {
                                let mut b = decode_hex_str(&ev.data);
                                if include_tx {
                                    let text = if format_type == "hex" {
                                        b.iter().map(|byte| format!("{:02X}", byte)).collect::<Vec<_>>().join(" ")
                                    } else {
                                        String::from_utf8_lossy(&b).to_string()
                                    };
                                    formatted_lines.push(format!("[RX] {}", text));
                                    structured_events.push(json!({
                                        "seq": ev.seq,
                                        "direction": "RX",
                                        "elapsed_ms": ev.elapsed_ms,
                                        "timestamp_ms": ev.wall_time_ms,
                                        "data_hex": ev.data,
                                        "text": String::from_utf8_lossy(&b),
                                    }));
                                }
                                gathered_bytes.append(&mut b);
                            } else if include_tx && ev.direction == "TX" {
                                let b = decode_hex_str(&ev.data);
                                let text = if format_type == "hex" {
                                    b.iter().map(|byte| format!("{:02X}", byte)).collect::<Vec<_>>().join(" ")
                                } else {
                                    String::from_utf8_lossy(&b).to_string()
                                };
                                formatted_lines.push(format!("[TX] {}", text));
                                structured_events.push(json!({
                                    "seq": ev.seq,
                                    "direction": "TX",
                                    "elapsed_ms": ev.elapsed_ms,
                                    "timestamp_ms": ev.wall_time_ms,
                                    "data_hex": ev.data,
                                    "text": String::from_utf8_lossy(&b),
                                }));
                            }
                        }

                        if clear_buf || req.after_cursor.is_none() {
                            cur_guard.insert(port.clone(), latest_seq);
                        }

                        if gathered_bytes.len() > max_bytes {
                            gathered_bytes = gathered_bytes[gathered_bytes.len() - max_bytes..].to_vec();
                        }

                        let data_str = if include_tx {
                            let combined = formatted_lines.join("\n");
                            if combined.len() > max_bytes {
                                let start = combined.char_indices().rev().take(max_bytes).last().map(|(i, _)| i).unwrap_or(0);
                                combined[start..].to_string()
                            } else {
                                combined
                            }
                        } else if format_type == "hex" {
                            gathered_bytes.iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(" ")
                        } else {
                            String::from_utf8_lossy(&gathered_bytes).to_string()
                        };

                        let mut out = json!({
                            "status": "ok",
                            "port": port,
                            "data": data_str,
                            "bytes_len": gathered_bytes.len(),
                            "cursor": latest_seq,
                            "gap": page.gap,
                            "include_tx": include_tx,
                            "control_mode": if shared_control { "shared" } else { "ui_locked" }
                        });
                        if include_tx {
                            if let Some(obj) = out.as_object_mut() {
                                obj.insert("events".into(), json!(structured_events));
                            }
                        }
                        out
                    }
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }

            other => json!({"status": "error", "message": format!("Unknown action: {}", other)}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(action: &str) -> BridgeRequest {
        BridgeRequest {
            action: action.into(),
            access_mode: None,
            seq_type: None,
            sequence: None,
            port_name: None,
            baudrate: None,
            data_bits: None,
            stop_bits: None,
            parity: None,
            dtr: None,
            rts: None,
            data: None,
            is_hex: None,
            append_crlf: None,
            format: None,
            max_bytes: None,
            clear_buffer: None,
            after_cursor: None,
            include_tx: None,
        }
    }

    #[test]
    fn shared_bridge_allows_tx_lines_reconfigure_and_detach_and_obeys_ui_lock() {
        let (mgr, _tx_rx, _lines, _listener) = SerialManager::bridge_test_fixture();
        let cursors = Arc::new(Mutex::new(HashMap::new()));

        // 1. UI state shows shared mode and initial serial configuration
        let state = DesktopBridgeServer::dispatch_action_core(&req("get_ui_state"), &mgr, &cursors);
        assert_eq!(state["control_mode"], "shared");
        assert_eq!(state["capabilities"]["serial_write"], true);
        assert_eq!(state["capabilities"]["serial_lines"], true);
        assert_eq!(state["capabilities"]["serial_reconfigure"], true);

        // 2. Attach in shared/control mode on an existing UI session succeeds without disruption
        let mut attach = req("open_serial_port");
        attach.port_name = Some("TEST".into());
        attach.baudrate = Some(115200);
        attach.access_mode = Some("control".into());
        let attach_resp = DesktopBridgeServer::dispatch_action_core(&attach, &mgr, &cursors);
        assert_eq!(attach_resp["status"], "shared_control");
        assert_eq!(attach_resp["already_open"], true);

        // 3. Collaborative send_serial_data records TX cleanly
        let mut send = req("send_serial_data");
        send.port_name = Some("TEST".into());
        send.data = Some("AT".into());
        send.append_crlf = Some(true);
        let send_resp = DesktopBridgeServer::dispatch_action_core(&send, &mgr, &cursors);
        assert_eq!(send_resp["status"], "ok");
        assert_eq!(send_resp["bytes_sent"], 4);

        // 4. read_serial_data with include_tx=true surfaces TX events alongside RX
        let mut read = req("read_serial_data");
        read.port_name = Some("TEST".into());
        read.include_tx = Some(true);
        let read_resp = DesktopBridgeServer::dispatch_action_core(&read, &mgr, &cursors);
        assert_eq!(read_resp["status"], "ok");
        assert!(read_resp["data"].as_str().unwrap().contains("[TX] AT\r\n"));

        // 5. DTR/RTS pin control & live reconfigure work and update snapshots
        let mut lines_req = req("set_serial_lines");
        lines_req.port_name = Some("TEST".into());
        lines_req.dtr = Some(true);
        lines_req.rts = Some(false);
        let lines_resp = DesktopBridgeServer::dispatch_action_core(&lines_req, &mgr, &cursors);
        assert_eq!(lines_resp["status"], "ok");
        assert_eq!(lines_resp["dtr"], true);
        assert_eq!(lines_resp["rts"], false);

        let mut reconf = req("reconfigure_serial");
        reconf.port_name = Some("TEST".into());
        reconf.baudrate = Some(921600);
        reconf.data_bits = Some(8);
        reconf.stop_bits = Some(1.0);
        reconf.parity = Some("E".into());
        let reconf_resp = DesktopBridgeServer::dispatch_action_core(&reconf, &mgr, &cursors);
        assert_eq!(reconf_resp["status"], "ok");
        assert_eq!(reconf_resp["baudrate"], 921600);
        assert_eq!(reconf_resp["parity"], "E");

        // 6. close_serial_port from MCP only detaches and preserves UI-owned session
        let mut close_req = req("close_serial_port");
        close_req.port_name = Some("TEST".into());
        let close_resp = DesktopBridgeServer::dispatch_action_core(&close_req, &mgr, &cursors);
        assert_eq!(close_resp["status"], "detached");
        assert_eq!(close_resp["closed_physical"], false);
        assert!(mgr.list_active_sessions().contains(&"TEST".to_string()));

        // 7. Switching to UI lock causes writes/lines/reconfigure/reset to return resource_busy while reads stay live
        mgr.set_mcp_control_enabled(false);
        let locked_send = DesktopBridgeServer::dispatch_action_core(&send, &mgr, &cursors);
        assert_eq!(locked_send["status"], "resource_busy");
        let locked_lines = DesktopBridgeServer::dispatch_action_core(&lines_req, &mgr, &cursors);
        assert_eq!(locked_lines["status"], "resource_busy");
        let locked_reconf = DesktopBridgeServer::dispatch_action_core(&reconf, &mgr, &cursors);
        assert_eq!(locked_reconf["status"], "resource_busy");
        let snap = DesktopBridgeServer::dispatch_action_core(&req("get_serial_snapshot"), &mgr, &cursors);
        assert_eq!(snap["status"], "ok");

        assert_eq!(parse_hex_strict("0xAA 0X55,01:02-03").unwrap(), vec![0xAA, 0x55, 0x01, 0x02, 0x03]);
        assert!(parse_hex_strict("0xZZ").is_err());
        assert!(parse_hex_strict("AAA").is_err());
    }
}
