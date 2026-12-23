use crate::checksum::parse_hex_bytes;
use crate::event_bus::{BackendEvent, EventBus, SerialTxEvent, ToastLevel};
use crate::probe_backend::DebugProbeManager;
use crate::serial::{
    normalize_port_key, SerialDataBits, SerialFlowControl, SerialFraming, SerialOpenOptions,
    SerialService,
};
use serde_json::{json, Value};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BRIDGE_FILE: &str = "ai-hil-serial-bridge.json";
const MAX_BRIDGE_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONCURRENT_BRIDGE_CONNECTIONS: usize = 32;
const MAX_CLIENT_CURSORS: usize = 256;
const DEFAULT_SWD_LEASE_TTL_MS: u64 = 45_000;

#[derive(Debug, Clone)]
struct BridgeSwdLease {
    #[allow(dead_code)]
    label: String,
    expires_at: Instant,
    implicit_legacy: bool,
}

/// Authenticated local loopback TCP bridge enabling external MCP agents (Claude Code / Codex /
/// Antigravity) to share active GPUI serial sessions and coordinate SWD probe ownership
/// (pausing Live Watch cleanly during external SWD flash/diagnosis) without COM/USB collisions.
pub struct DesktopBridgeServer {
    serial: Arc<SerialService>,
    debug_probe: Arc<DebugProbeManager>,
    ble_central: Option<Arc<crate::ble_central::BleCentralService>>,
    events: EventBus,
    mcp_shared: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    active_conns: Arc<AtomicUsize>,
    port: Mutex<Option<u16>>,
    token: String,
    reg_path: PathBuf,
    /// Per-client isolated serial RX cursors keyed by `(client_id, port_key)`.
    read_cursors: Arc<Mutex<HashMap<(String, String), u64>>>,
    mcp_owned_ports: Arc<Mutex<HashMap<String, u64>>>,
    /// Active external SWD exclusive leases keyed by `lease_id` with bounded TTL.
    swd_leases: Arc<Mutex<HashMap<String, BridgeSwdLease>>>,
    lease_seq: AtomicU64,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
}

struct ConnCountGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ConnCountGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

fn write_bridge_reg_atomic(path: &PathBuf, content: &str) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, content.as_bytes()).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).or_else(|_| {
        let res = std::fs::copy(&tmp, path).map(|_| ());
        let _ = std::fs::remove_file(&tmp);
        res
    }).map_err(|e| e.to_string())
}

impl DesktopBridgeServer {
    pub fn new(
        serial: Arc<SerialService>,
        debug_probe: Arc<DebugProbeManager>,
        events: EventBus,
    ) -> Arc<Self> {
        Self::new_with_ble(serial, debug_probe, None, events)
    }

    pub fn new_with_ble(
        serial: Arc<SerialService>,
        debug_probe: Arc<DebugProbeManager>,
        ble_central: Option<Arc<crate::ble_central::BleCentralService>>,
        events: EventBus,
    ) -> Arc<Self> {
        // Generate an unpredictable 128-bit per-process authentication token from OS-seeded RandomState
        let h1 = RandomState::new().build_hasher().finish();
        let h2 = RandomState::new().build_hasher().finish();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token = format!("{:016x}{:016x}", h1 ^ (std::process::id() as u64), h2 ^ (nanos as u64));
        let reg_path = std::env::temp_dir().join(BRIDGE_FILE);
        Arc::new(Self {
            serial,
            debug_probe,
            ble_central,
            events,
            mcp_shared: Arc::new(AtomicBool::new(true)),
            running: Arc::new(AtomicBool::new(false)),
            active_conns: Arc::new(AtomicUsize::new(0)),
            port: Mutex::new(None),
            token,
            reg_path,
            read_cursors: Arc::new(Mutex::new(HashMap::new())),
            mcp_owned_ports: Arc::new(Mutex::new(HashMap::new())),
            swd_leases: Arc::new(Mutex::new(HashMap::new())),
            lease_seq: AtomicU64::new(1),
            thread_handle: Mutex::new(None),
        })
    }

    fn reap_expired_swd_leases(&self) {
        let now = Instant::now();
        let expired_count = {
            let mut guard = self.swd_leases.lock().unwrap_or_else(|e| e.into_inner());
            let before = guard.len();
            guard.retain(|_, lease| lease.expires_at > now);
            before.saturating_sub(guard.len())
        };
        for _ in 0..expired_count {
            self.debug_probe.resume_live_watch();
        }
    }

    pub fn set_mcp_shared(&self, shared: bool) {
        self.mcp_shared.store(shared, Ordering::SeqCst);
    }

    pub fn is_mcp_shared(&self) -> bool {
        self.mcp_shared.load(Ordering::Acquire)
    }

    pub fn listen_port(&self) -> Option<u16> {
        *self.port.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Start loopback bridge server and register `%TEMP%/ai-hil-serial-bridge.json`.
    pub fn start(self: &Arc<Self>, register_global_file: bool) -> Result<u16, String> {
        if self.running.swap(true, Ordering::SeqCst) {
            return self
                .listen_port()
                .ok_or_else(|| "Desktop bridge already starting".into());
        }
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                return Err(format!("绑定桌面协同桥接端口失败: {}", e));
            }
        };
        let bound_port = match listener.local_addr() {
            Ok(a) => a.port(),
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                return Err(e.to_string());
            }
        };
        if let Err(e) = listener.set_nonblocking(true) {
            self.running.store(false, Ordering::SeqCst);
            return Err(format!("设置协同桥非阻塞失败: {}", e));
        }
        *self.port.lock().unwrap_or_else(|e| e.into_inner()) = Some(bound_port);

        if register_global_file {
            let reg = json!({
                "pid": std::process::id(),
                "port": bound_port,
                "token": self.token,
                "owner": "desktop-ui",
                "protocol_version": 2
            });
            let _ = write_bridge_reg_atomic(&self.reg_path, &reg.to_string());
        }

        let srv = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("ai-hil-desktop-bridge".into())
            .spawn(move || {
                let mut tick: u32 = 0;
                while srv.running.load(Ordering::Acquire) {
                    tick = tick.wrapping_add(1);
                    if tick % 20 == 0 {
                        srv.reap_expired_swd_leases();
                    }
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            if srv.active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_BRIDGE_CONNECTIONS {
                                srv.active_conns.fetch_sub(1, Ordering::AcqRel);
                                drop(stream);
                                continue;
                            }
                            let guard = ConnCountGuard {
                                counter: Arc::clone(&srv.active_conns),
                            };
                            let srv_conn = Arc::clone(&srv);
                            if thread::Builder::new()
                                .name("ai-hil-bridge-conn".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    srv_conn.handle_connection(stream);
                                })
                                .is_err()
                            {
                                // `guard` drops here and decrements `active_conns` safely.
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .ok();
        *self.thread_handle.lock().unwrap_or_else(|e| e.into_inner()) = handle;
        Ok(bound_port)
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(handle) = self
            .thread_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        // Release any active external SWD leases cleanly on bridge shutdown
        let remaining = {
            let mut guard = self.swd_leases.lock().unwrap_or_else(|e| e.into_inner());
            let n = guard.len();
            guard.clear();
            n
        };
        for _ in 0..remaining {
            self.debug_probe.resume_live_watch();
        }
        *self.port.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Only remove registration file if it still points to this exact process/token.
        if let Ok(raw) = std::fs::read_to_string(&self.reg_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if val.get("token").and_then(|v| v.as_str()) == Some(self.token.as_str()) {
                    let _ = std::fs::remove_file(&self.reg_path);
                }
            }
        }
    }

    fn handle_connection(&self, stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(stream);
        // Support both single-shot and persistent keep-alive JSONL requests over one TCP socket
        while self.running.load(Ordering::Acquire) {
            let mut raw = Vec::new();
            if (&mut reader)
                .take((MAX_BRIDGE_REQUEST_BYTES + 1) as u64)
                .read_until(b'\n', &mut raw)
                .is_err()
                || raw.is_empty()
            {
                break;
            }
            if raw.len() > MAX_BRIDGE_REQUEST_BYTES {
                let _ = writeln!(
                    writer,
                    "{}",
                    json!({ "status": "error", "message": "Bridge request exceeded 2 MiB limit" })
                );
                let _ = writer.flush();
                break;
            }
            let line = String::from_utf8_lossy(&raw);
            if line.trim().is_empty() {
                continue;
            }
            let response = match serde_json::from_str::<Value>(line.trim()) {
                Ok(req) => self.handle_request(&req),
                Err(e) => json!({ "status": "error", "message": format!("Invalid JSON: {}", e) }),
            };
            if writeln!(writer, "{}", response).is_err() || writer.flush().is_err() {
                break;
            }
        }
    }

    fn require_shared_control(&self, resource: &str) -> Result<(), Value> {
        if self.is_mcp_shared() {
            Ok(())
        } else {
            Err(json!({
                "status": "resource_busy",
                "resource": resource,
                "owner": "desktop-ui",
                "retryable": false,
                "message": "桌面端已开启 MCP 只读保护 (独占锁定)，拒绝外部写入或控制操作；请在桌面串口栏切换回「MCP 共享」模式。"
            }))
        }
    }

    fn resolve_active_port(&self, requested: Option<&str>) -> Result<String, String> {
        if let Some(p) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(normalize_port_key(p));
        }
        let active = self.serial.active_sessions_info();
        if active.len() == 1 {
            return Ok(active[0].port.clone());
        }
        if active.is_empty() {
            Err("桌面端当前没有已打开的串口".into())
        } else {
            Err("桌面端打开了多个串口，请显式指定 port_name".into())
        }
    }

    fn handle_request(&self, req: &Value) -> Value {
        // Authenticate token when provided or enforced (token is written into bridge registration file)
        if let Some(tok) = req.get("token").and_then(|v| v.as_str()) {
            if tok != self.token {
                return json!({
                    "status": "error",
                    "message": "Desktop bridge authentication token mismatch"
                });
            }
        } else {
            return json!({
                "status": "error",
                "message": "Desktop bridge requires authentication token from ai-hil-serial-bridge.json"
            });
        }

        let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
        self.dispatch_action(action, req)
    }

    /// Trusted in-process entrypoint for GPUI built-in AI Copilot / MCP Console.
    /// Executes directly against live `SerialService` without spawning a daemon or touching SWD locks.
    pub fn handle_in_process_action(&self, action: &str, params: &Value) -> Value {
        self.dispatch_action(action, params)
    }

    /// Trusted in-process `hil_serial` compact dispatcher supporting all 11 actions including `send_and_expect`.
    pub fn dispatch_compact_serial_local(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut norm = args.as_object().cloned().unwrap_or_default();
        norm.remove("action");
        if !norm.contains_key("port_name") {
            if let Some(p) = norm.get("port").cloned() {
                norm.insert("port_name".into(), p);
            }
        }
        if action == "open" && !norm.contains_key("access_mode") {
            if let Some(m) = norm.get("mode").cloned() {
                norm.insert("access_mode".into(), m);
            }
        }
        if action == "reset" && !norm.contains_key("sequence") {
            if let Some(m) = norm.get("mode").cloned() {
                norm.insert("sequence".into(), m);
            }
        }
        let norm_val = Value::Object(norm);

        if action == "send_and_expect" {
            let port_name = norm_val
                .get("port_name")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let payload = norm_val
                .get("data")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let expect_pat = norm_val
                .get("expect")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_regex = norm_val
                .get("is_regex")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let timeout_ms = norm_val
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(2000)
                .clamp(100, 30_000);
            let rx_regex = if !expect_pat.is_empty() && is_regex {
                Some(
                    regex::Regex::new(&expect_pat)
                        .map_err(|e| format!("Invalid regex in `expect`: {e}"))?,
                )
            } else {
                None
            };
            let client_id = norm_val
                .get("client_id")
                .and_then(|v| v.as_str())
                .unwrap_or("copilot-local")
                .to_string();
            let _ = self.dispatch_action(
                "read_serial_data",
                &json!({
                    "port_name": port_name,
                    "client_id": client_id,
                    "clear_buffer": true,
                    "tail": true,
                    "timeout": 0.01
                }),
            );
            let send_resp = self.dispatch_action(
                "send_serial_data",
                &json!({
                    "port_name": port_name,
                    "data": payload,
                    "is_hex": norm_val.get("is_hex").and_then(|v| v.as_bool()).unwrap_or(false),
                    "append_crlf": norm_val.get("append_crlf").and_then(|v| v.as_bool()).unwrap_or(false),
                }),
            );
            let st = send_resp.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if st == "resource_busy" {
                return Ok(send_resp);
            }
            if st == "error" {
                return Err(send_resp
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Desktop bridge send_serial_data failed")
                    .to_string());
            }

            let start = Instant::now();
            let deadline = start + Duration::from_millis(timeout_ms);
            let mut collected = String::new();
            let mut matched = false;
            while Instant::now() < deadline {
                let chunk = self.dispatch_action(
                    "read_serial_data",
                    &json!({
                        "port_name": port_name,
                        "client_id": client_id,
                        "clear_buffer": true,
                        "timeout": 0.03
                    }),
                );
                let cst = chunk.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if cst == "resource_busy" {
                    return Ok(chunk);
                }
                if cst == "error" {
                    return Err(chunk
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Desktop bridge read_serial_data failed")
                        .to_string());
                }
                let text = chunk.get("data").and_then(|v| v.as_str()).unwrap_or("");
                if !text.is_empty() {
                    collected.push_str(text);
                    const MAX_COLLECTED_BYTES: usize = 256 * 1024;
                    if collected.len() > MAX_COLLECTED_BYTES {
                        let mut cut = collected.len() - MAX_COLLECTED_BYTES;
                        while cut < collected.len() && !collected.is_char_boundary(cut) {
                            cut += 1;
                        }
                        collected.drain(..cut);
                    }
                    if !expect_pat.is_empty() {
                        if let Some(re) = &rx_regex {
                            if re.is_match(&collected) {
                                matched = true;
                                break;
                            }
                        } else if collected.contains(&expect_pat) {
                            matched = true;
                            break;
                        }
                    } else {
                        matched = true;
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(15));
            }
            return Ok(json!({
                "port_name": send_resp.get("port").cloned().unwrap_or(json!(port_name)),
                "matched": matched,
                "expect": expect_pat,
                "is_regex": is_regex,
                "elapsed_ms": (start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
                "output": collected,
            }));
        }

        let mapped = match action.as_str() {
            "list" => "list_serial_ports",
            "open" => "open_serial_port",
            "close" => "close_serial_port",
            "send" => "send_serial_data",
            "read" => "read_serial_data",
            "snapshot" => "get_serial_snapshot",
            "reset" => "reset_serial",
            "lines" => "set_serial_lines",
            "reconfigure" => "reconfigure_serial",
            "ui_state" => "get_ui_state",
            _ => return Err(format!("Unknown hil_serial action: {action}")),
        };
        let resp = self.dispatch_action(mapped, &norm_val);
        if resp.get("status").and_then(|v| v.as_str()) == Some("error") {
            return Err(resp
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Serial action failed")
                .to_string());
        }
        Ok(resp)
    }

    fn dispatch_action(&self, action: &str, req: &Value) -> Value {
        let params = req.get("params").filter(|v| v.is_object()).unwrap_or(req);
        let get_str = |k: &str| -> Option<&str> {
            req.get(k)
                .or_else(|| params.get(k))
                .and_then(|v| v.as_str())
        };
        let get_port = || -> Option<&str> { get_str("port_name").or_else(|| get_str("port")) };
        let get_u64 = |k: &str| -> Option<u64> {
            req.get(k)
                .or_else(|| params.get(k))
                .and_then(|v| v.as_u64())
        };
        let get_bool = |k: &str| -> Option<bool> {
            req.get(k)
                .or_else(|| params.get(k))
                .and_then(|v| v.as_bool())
        };

        let shared = self.is_mcp_shared();
        let control_mode = if shared { "shared" } else { "ui_locked" };

        match action {
            "get_ui_state" => {
                let sessions = self.serial.active_sessions_info();
                json!({
                    "status": "ok",
                    "owner": "desktop-ui",
                    "control_mode": control_mode,
                    "serial_sessions": sessions,
                    "swd_backend": self.debug_probe.mode().short_badge(),
                    "swd_live_watch_paused": self.debug_probe.is_live_watch_paused(),
                    "capabilities": {
                        "serial_read": true,
                        "serial_read_tx": true,
                        "serial_open": shared,
                        "serial_write": shared,
                        "serial_close": shared,
                        "serial_reset": shared,
                        "serial_lines": shared,
                        "serial_reconfigure": shared,
                        "swd_arbitration": true
                    }
                })
            }
            "list_serial_ports" | "list_ports" => {
                let active: HashMap<String, u32> = self.serial.active_ports().into_iter().collect();
                let ports: Vec<Value> = self
                    .serial
                    .list_ports()
                    .into_iter()
                    .map(|p| {
                        let key = normalize_port_key(&p.port_name);
                        let open_baud = active.get(&key).copied();
                        json!({
                            "port": p.port_name,
                            "description": p.description,
                            "vid": p.vid.map(|v| format!("0x{:04X}", v)),
                            "pid": p.pid.map(|v| format!("0x{:04X}", v)),
                            "manufacturer": p.manufacturer,
                            "product": p.product,
                            "serial_number": p.serial_number,
                            "is_daplink": p.is_daplink,
                            "is_open_in_ui": open_baud.is_some(),
                            "baudrate": open_baud,
                            "control_mode": control_mode
                        })
                    })
                    .collect();
                json!({ "status": "ok", "ports": ports, "control_mode": control_mode })
            }
            "get_serial_snapshot" => {
                let port_filter = get_port();
                let after = get_u64("after").or_else(|| get_u64("after_cursor")).unwrap_or(0);
                let limit = get_u64("limit").or_else(|| get_u64("max_bytes")).unwrap_or(200) as usize;
                let want_tail = get_bool("tail").unwrap_or(false);
                let page = if after == 0 && want_tail {
                    self.serial.snapshot_tail(port_filter, limit)
                } else {
                    self.serial.snapshot(port_filter, after, limit)
                };
                json!({
                    "status": "ok",
                    "owner": "desktop-ui",
                    "control_mode": control_mode,
                    "port": port_filter,
                    "latest_seq": page.latest_seq,
                    "gap": page.gap,
                    "events": page.events
                })
            }
            "open_serial_port" | "open_port" => {
                let Some(port_raw) = get_port() else {
                    return json!({ "status": "error", "message": "port_name required" });
                };
                let port_key = normalize_port_key(port_raw);
                let baud_raw = get_u64("baudrate").unwrap_or(115200);
                let Ok(baudrate) = u32::try_from(baud_raw) else {
                    return json!({ "status": "error", "message": format!("Invalid baudrate: {}", baud_raw) });
                };
                if baudrate == 0 || baudrate > 12_000_000 {
                    return json!({ "status": "error", "message": format!("Baudrate out of range (1..=12000000): {}", baudrate) });
                }
                let access_mode = get_str("access_mode")
                    .or_else(|| get_str("mode"))
                    .unwrap_or(if shared { "shared" } else { "observe" });
                let wants_control = matches!(access_mode, "control" | "shared");
                if wants_control {
                    if let Err(busy) = self.require_shared_control(&port_key) {
                        return busy;
                    }
                }
                let active = self.serial.active_sessions_info();
                if let Some(existing) = active.into_iter().find(|s| s.port == port_key) {
                    if existing.baud_rate != baudrate && wants_control {
                        return json!({
                            "status": "error",
                            "message": format!(
                                "串口 {} 已由桌面端以 {} bps 打开（请求 {} bps）；请调用 reconfigure_serial 显式修改波特率",
                                port_key, existing.baud_rate, baudrate
                            )
                        });
                    }
                    return json!({
                        "status": if wants_control { "shared_control" } else { "attached_observe" },
                        "port": port_key,
                        "baudrate": existing.baud_rate,
                        "ui_attached": true,
                        "control_mode": control_mode
                    });
                }
                if !wants_control {
                    return json!({
                        "status": "error",
                        "message": format!("串口 {} 未在桌面端打开，observe 模式无法自动开启端口", port_key)
                    });
                }
                let db_raw = get_u64("data_bits").unwrap_or(8);
                if !(5..=8).contains(&db_raw) {
                    return json!({ "status": "error", "message": format!("Unsupported data_bits: {} (expected 5..8)", db_raw) });
                }
                let data_bits = SerialDataBits::from_u8(db_raw as u8);
                let parity = get_str("parity").unwrap_or("N").trim().to_ascii_uppercase();
                let stop_bits = req.get("stop_bits").or_else(|| params.get("stop_bits")).and_then(|v| v.as_f64()).unwrap_or(1.0);
                let framing = match (parity.as_str(), (stop_bits - 2.0).abs() < 0.05) {
                    ("N" | "NONE", false) if (stop_bits - 1.0).abs() < 0.05 => SerialFraming::N81,
                    ("N" | "NONE", true) => SerialFraming::N82,
                    ("E" | "EVEN", false) if (stop_bits - 1.0).abs() < 0.05 => SerialFraming::E81,
                    ("O" | "ODD", false) if (stop_bits - 1.0).abs() < 0.05 => SerialFraming::O81,
                    _ => {
                        return json!({
                            "status": "error",
                            "message": format!("Unsupported parity/stop_bits combination: parity={}, stop_bits={}", parity, stop_bits)
                        });
                    }
                };
                let flow_control = match get_str("flow_control").map(|f| f.trim().to_ascii_lowercase()).as_deref() {
                    None | Some("none") => SerialFlowControl::None,
                    Some("hardware" | "rtscts" | "rts_cts") => SerialFlowControl::Hardware,
                    Some("software" | "xonxoff" | "xon_xoff") => SerialFlowControl::Software,
                    Some(other) => {
                        return json!({ "status": "error", "message": format!("Unsupported flow_control: {}", other) });
                    }
                };
                let is_daplink = self
                    .serial
                    .list_ports()
                    .into_iter()
                    .find(|p| normalize_port_key(&p.port_name) == port_key)
                    .map(|p| p.is_daplink)
                    .unwrap_or(false);
                match self.serial.open_with_options(
                    &port_key,
                    SerialOpenOptions {
                        baud_rate: baudrate,
                        data_bits,
                        framing,
                        flow_control,
                        is_daplink,
                    },
                ) {
                    Ok(()) => {
                        if let Some(sess) = self.serial.active_sessions_info().into_iter().find(|s| s.port == port_key) {
                            self.mcp_owned_ports
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(port_key.clone(), sess.session_id);
                        }
                        json!({
                            "status": "opened",
                            "port": port_key,
                            "baudrate": baudrate,
                            "ui_attached": false,
                            "control_mode": control_mode
                        })
                    }
                    Err(e) => json!({ "status": "error", "message": e }),
                }
            }
            "close_serial_port" | "close_port" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                if let Err(busy) = self.require_shared_control(&port_key) {
                    return busy;
                }
                let current_sid = self
                    .serial
                    .active_sessions_info()
                    .into_iter()
                    .find(|s| s.port == port_key)
                    .map(|s| s.session_id);
                let owned_sid = self
                    .mcp_owned_ports
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&port_key);
                if owned_sid.is_some() && owned_sid == current_sid {
                    self.serial.close(&port_key);
                    json!({ "status": "closed", "port": port_key })
                } else {
                    // Non-destructive detach: preserve user's open GPUI serial terminal!
                    json!({ "status": "detached", "port": port_key, "ui_attached": true })
                }
            }
            "send_serial_data" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                if let Err(busy) = self.require_shared_control(&port_key) {
                    return busy;
                }
                let data_str = get_str("data").unwrap_or("");
                let is_hex = get_bool("is_hex").unwrap_or(false);
                let append_crlf = get_bool("append_crlf").unwrap_or(false);
                let bytes = if is_hex {
                    match parse_hex_bytes(data_str) {
                        Ok(b) => b,
                        Err(e) => return json!({ "status": "error", "message": e }),
                    }
                } else {
                    let mut b = data_str.as_bytes().to_vec();
                    if append_crlf {
                        b.extend_from_slice(b"\r\n");
                    }
                    b
                };
                match self.serial.send(&port_key, &bytes) {
                    Ok(n) => {
                        let ts_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        self.events.emit(BackendEvent::SerialTx(SerialTxEvent {
                            port: Arc::from(port_key.as_str()),
                            data: Arc::from(bytes.as_slice()),
                            timestamp_ms: ts_ms,
                            source: Arc::from("mcp"),
                        }));
                        self.events.emit(BackendEvent::Toast {
                            level: ToastLevel::Info,
                            message: format!("MCP 协同发送 {} B → {}", n, port_key),
                        });
                        json!({
                            "status": "ok",
                            "port": port_key,
                            "bytes_sent": n,
                            "shared_with_ui": true
                        })
                    }
                    Err(e) => json!({ "status": "error", "message": e }),
                }
            }
            "read_serial_data" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                let clear_buffer = get_bool("clear_buffer").unwrap_or(true);
                let include_tx = get_bool("include_tx").unwrap_or(false);
                let format_mode = get_str("format").unwrap_or("text").to_ascii_lowercase();
                let max_bytes = get_u64("max_bytes").unwrap_or(65_536).clamp(1, 512 * 1024) as usize;
                let wait_secs = req
                    .get("timeout")
                    .or_else(|| params.get("timeout"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0)
                    .clamp(0.0, 2.2);
                let client_id = get_str("client_id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_string();
                let cursor_key = (client_id.clone(), port_key.clone());
                let (after, is_first_read) = {
                    let guard = self.read_cursors.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.get(&cursor_key) {
                        Some(&seq) => (seq, false),
                        None => (0, true),
                    }
                };
                let want_tail = get_bool("tail")
                    .unwrap_or_else(|| is_first_read && !get_bool("from_start").unwrap_or(false));
                let page_limit = 256usize;
                let deadline = Instant::now() + Duration::from_secs_f64(wait_secs);
                let fetch_page = || {
                    if want_tail {
                        self.serial.snapshot_tail(Some(&port_key), page_limit)
                    } else {
                        self.serial.snapshot(Some(&port_key), after, page_limit)
                    }
                };
                let mut page = fetch_page();
                while page.events.is_empty() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(15));
                    page = fetch_page();
                }
                let mut text = String::new();
                let mut hex = String::new();
                let mut raw_bytes_read = 0usize;
                let mut hex_truncated = false;
                let mut last_consumed_seq = after;
                let mut truncated_by_max = false;
                for ev in &page.events {
                    let candidate_text = if ev.direction == "TX" {
                        if !include_tx {
                            last_consumed_seq = ev.seq;
                            continue;
                        }
                        format!("[TX] {}\n", ev.text.trim_end())
                    } else if ev.direction == "RX" {
                        ev.text.clone()
                    } else {
                        last_consumed_seq = ev.seq;
                        continue;
                    };
                    let ev_bytes = if ev.raw_len > 0 { ev.raw_len } else { candidate_text.len() };
                    let next_len = if format_mode == "hex" {
                        raw_bytes_read + ev_bytes
                    } else {
                        text.len() + candidate_text.len()
                    };
                    if next_len > max_bytes && (!text.is_empty() || !hex.is_empty()) {
                        truncated_by_max = true;
                        break;
                    }
                    text.push_str(&candidate_text);
                    raw_bytes_read += ev_bytes;
                    if ev.hex_truncated {
                        hex_truncated = true;
                    }
                    if !ev.hex.is_empty() {
                        if !hex.is_empty() {
                            hex.push(' ');
                        }
                        hex.push_str(&ev.hex);
                    }
                    last_consumed_seq = ev.seq;
                }
                let has_more = truncated_by_max || page.events.len() >= page_limit;
                let new_cursor = if has_more {
                    last_consumed_seq
                } else if !page.events.is_empty() {
                    page.events.last().map(|e| e.seq).unwrap_or(last_consumed_seq)
                } else {
                    page.latest_seq
                };
                if clear_buffer && new_cursor > after {
                    let mut guard = self.read_cursors.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.len() >= MAX_CLIENT_CURSORS && !guard.contains_key(&cursor_key) {
                        if let Some(first_k) = guard.keys().next().cloned() {
                            guard.remove(&first_k);
                        }
                    }
                    guard.insert(cursor_key, new_cursor);
                }
                let data_out = if format_mode == "hex" { hex.clone() } else { text.clone() };
                json!({
                    "status": "ok",
                    "port": port_key,
                    "format": format_mode,
                    "bytes_read": raw_bytes_read,
                    "data": data_out,
                    "text": text,
                    "hex": hex,
                    "hex_truncated": hex_truncated,
                    "cursor": new_cursor,
                    "latest_seq": page.latest_seq,
                    "has_more": has_more,
                    "gap": page.gap,
                    "shared_with_ui": true
                })
            }
            "set_serial_lines" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                if let Err(busy) = self.require_shared_control(&port_key) {
                    return busy;
                }
                if let Some(dtr) = get_bool("dtr") {
                    if let Err(e) = self.serial.set_dtr(&port_key, dtr) {
                        return json!({ "status": "error", "message": e });
                    }
                }
                if let Some(rts) = get_bool("rts") {
                    if let Err(e) = self.serial.set_rts(&port_key, rts) {
                        return json!({ "status": "error", "message": e });
                    }
                }
                json!({
                    "status": "ok",
                    "port": port_key,
                    "dtr": get_bool("dtr"),
                    "rts": get_bool("rts"),
                    "shared_with_ui": true
                })
            }
            "reconfigure_serial" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                if let Err(busy) = self.require_shared_control(&port_key) {
                    return busy;
                }
                let baud = match get_u64("baudrate") {
                    None => None,
                    Some(b) if (300..=12_000_000).contains(&b) => Some(b as u32),
                    Some(bad) => {
                        return json!({ "status": "error", "message": format!("Invalid baudrate {}: expected 300..=12000000", bad) });
                    }
                };
                let data_bits = match get_u64("data_bits") {
                    None => None,
                    Some(5) => Some(SerialDataBits::Five),
                    Some(6) => Some(SerialDataBits::Six),
                    Some(7) => Some(SerialDataBits::Seven),
                    Some(8) => Some(SerialDataBits::Eight),
                    Some(bad) => {
                        return json!({ "status": "error", "message": format!("Invalid data_bits {}: expected 5, 6, 7, or 8", bad) });
                    }
                };
                let parity_opt = match get_str("parity").map(|p| p.trim().to_ascii_uppercase()).as_deref() {
                    None => None,
                    Some("N" | "NONE") => Some("N"),
                    Some("E" | "EVEN") => Some("E"),
                    Some("O" | "ODD") => Some("O"),
                    Some(bad) => {
                        return json!({ "status": "error", "message": format!("Unsupported parity: {}", bad) });
                    }
                };
                let stop_bits_opt = match req
                    .get("stop_bits")
                    .or_else(|| params.get("stop_bits"))
                {
                    None => None,
                    Some(v) => match v.as_f64() {
                        Some(s) if (s - 1.0).abs() < 1e-6 => Some(false),
                        Some(s) if (s - 2.0).abs() < 1e-6 => Some(true),
                        _ => {
                            return json!({ "status": "error", "message": format!("Unsupported stop_bits {}: expected 1 or 2", v) });
                        }
                    },
                };
                let framing = if parity_opt.is_some() || stop_bits_opt.is_some() {
                    // Preserve the unchanged half of framing from the currently active session
                    let cur_framing = self
                        .serial
                        .active_sessions_info()
                        .into_iter()
                        .find(|s| s.port.eq_ignore_ascii_case(&port_key))
                        .map(|s| s.framing)
                        .unwrap_or_else(|| "8N1".to_string());
                    let cur_parity = if cur_framing.contains('E') {
                        "E"
                    } else if cur_framing.contains('O') {
                        "O"
                    } else {
                        "N"
                    };
                    let cur_two_stop = cur_framing.ends_with('2');
                    let p_str = parity_opt.unwrap_or(cur_parity);
                    let two_stop = stop_bits_opt.unwrap_or(cur_two_stop);
                    match (p_str, two_stop) {
                        ("N", false) => Some(SerialFraming::N81),
                        ("N", true) => Some(SerialFraming::N82),
                        ("E", false) => Some(SerialFraming::E81),
                        ("O", false) => Some(SerialFraming::O81),
                        _ => {
                            return json!({
                                "status": "error",
                                "message": format!("Unsupported framing combination: parity={}, two_stop={}", p_str, two_stop)
                            });
                        }
                    }
                } else {
                    None
                };
                let flow_control = match get_str("flow_control").map(|f| f.trim().to_ascii_lowercase()).as_deref() {
                    None => None,
                    Some("none") => Some(SerialFlowControl::None),
                    Some("hardware" | "rtscts" | "rts_cts") => Some(SerialFlowControl::Hardware),
                    Some("software" | "xonxoff" | "xon_xoff") => Some(SerialFlowControl::Software),
                    Some(other) => {
                        return json!({
                            "status": "error",
                            "message": format!("Unsupported flow_control: {}", other)
                        });
                    }
                };
                match self.serial.reconfigure(&port_key, baud, data_bits, framing, flow_control) {
                    Ok(info) => json!({ "status": "ok", "session": info }),
                    Err(e) => json!({ "status": "error", "message": e }),
                }
            }
            "reset_serial" => {
                let port_key = match self.resolve_active_port(get_port()) {
                    Ok(p) => p,
                    Err(e) => return json!({ "status": "error", "message": e }),
                };
                if let Err(busy) = self.require_shared_control(&port_key) {
                    return busy;
                }
                let seq = get_str("sequence")
                    .or_else(|| get_str("seq_type"))
                    .unwrap_or("reset");
                let is_bootloader = match seq {
                    "reset" | "normal_reset" => false,
                    "bootloader" | "bootloader_reset" => true,
                    other => {
                        return json!({
                            "status": "error",
                            "message": format!("Unsupported reset sequence: {}", other)
                        });
                    }
                };
                match self.serial.execute_reset_sequence(&port_key, is_bootloader) {
                    Ok(()) => json!({ "status": "ok", "port": port_key, "sequence": seq }),
                    Err(e) => json!({ "status": "error", "message": e }),
                }
            }
            "swd_pause_live_watch" => {
                self.reap_expired_swd_leases();
                if let Err(busy) = self.require_shared_control("swd-probe") {
                    return busy;
                }
                let label = get_str("label").unwrap_or("外部 AI MCP SWD 操作中");
                let ttl_ms = get_u64("ttl_ms")
                    .unwrap_or(DEFAULT_SWD_LEASE_TTL_MS)
                    .clamp(50, 300_000);
                let explicit_id = get_str("lease_id").map(str::trim).filter(|s| !s.is_empty());
                let (lease_id, implicit_legacy) = match explicit_id {
                    Some(id) => (id.to_string(), false),
                    None => {
                        let seq = self.lease_seq.fetch_add(1, Ordering::Relaxed);
                        (format!("swd-lease-{}-{}", std::process::id(), seq), true)
                    }
                };
                let mut guard = self.swd_leases.lock().unwrap_or_else(|e| e.into_inner());
                let is_new = !guard.contains_key(&lease_id);
                guard.insert(
                    lease_id.clone(),
                    BridgeSwdLease {
                        label: label.to_string(),
                        expires_at: Instant::now() + Duration::from_millis(ttl_ms),
                        implicit_legacy,
                    },
                );
                drop(guard);
                if is_new {
                    self.debug_probe.pause_live_watch(label);
                    self.events.emit(BackendEvent::Toast {
                        level: ToastLevel::Info,
                        message: format!("🤖 {}", label),
                    });
                }
                json!({
                    "status": "paused",
                    "label": label,
                    "lease_id": lease_id,
                    "ttl_ms": ttl_ms
                })
            }
            "swd_resume_live_watch" => {
                self.reap_expired_swd_leases();
                let explicit_id = get_str("lease_id").map(str::trim).filter(|s| !s.is_empty());
                let mut guard = self.swd_leases.lock().unwrap_or_else(|e| e.into_inner());
                let removed = if let Some(id) = explicit_id {
                    guard.remove(id).is_some()
                } else if let Some(legacy_key) = guard
                    .iter()
                    .find(|(_, v)| v.implicit_legacy)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&legacy_key).is_some()
                } else {
                    false
                };
                let active_remaining = guard.len();
                drop(guard);
                if removed {
                    self.debug_probe.resume_live_watch();
                    json!({ "status": "resumed", "active_leases": active_remaining })
                } else if explicit_id.is_some() {
                    json!({
                        "status": "error",
                        "message": "Unknown or already expired SWD lease_id",
                        "active_leases": active_remaining
                    })
                } else {
                    json!({ "status": "resumed", "active_leases": active_remaining })
                }
            }
            "ble_scan_start" => {
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                match ble.start_scan() {
                    Ok(()) => json!({"status": "ok", "scanning": true}),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }
            "ble_scan_stop" => {
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                ble.stop_scan();
                json!({"status": "ok", "scanning": false})
            }
            "ble_devices" => {
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                let snap = ble.snapshot();
                json!({
                    "status": "ok",
                    "scanning": snap.scanning,
                    "adapter": snap.adapter_info,
                    "connected_device_id": snap.connected_device_id,
                    "connected_device_name": snap.connected_device_name,
                    "devices": snap.devices,
                    "services": snap.services,
                    "subscribed_chars": snap.subscribed_chars,
                    "rx_packets_total": snap.rx_packets_total,
                    "rx_bytes_per_sec": snap.rx_bytes_per_sec,
                    "recent_logs": snap.logs.iter().rev().take(40).cloned().collect::<Vec<_>>(),
                })
            }
            "ble_connect" => {
                if !shared {
                    return json!({"status": "resource_busy", "message": "Desktop UI is locked (ui_locked)"});
                }
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                let Some(dev_id) = get_str("device_id").map(str::trim).filter(|s| !s.is_empty()) else {
                    return json!({"status": "error", "message": "`device_id` required for ble_connect"});
                };
                match ble.connect(dev_id.to_string()) {
                    Ok(()) => json!({"status": "ok", "connecting": dev_id}),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }
            "ble_disconnect" => {
                if !shared {
                    return json!({"status": "resource_busy", "message": "Desktop UI is locked (ui_locked)"});
                }
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                ble.disconnect();
                json!({"status": "ok"})
            }
            "ble_gatt_read" => {
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                let su = get_str("service_uuid").unwrap_or("");
                let cu = get_str("char_uuid").unwrap_or("");
                match ble.read_characteristic(su, cu) {
                    Ok(()) => json!({"status": "ok", "queued": true}),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }
            "ble_gatt_write" => {
                if !shared {
                    return json!({"status": "resource_busy", "message": "Desktop UI is locked (ui_locked)"});
                }
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                let su = get_str("service_uuid").unwrap_or("");
                let cu = get_str("char_uuid").unwrap_or("");
                let data_str = get_str("data").unwrap_or("");
                let is_hex = get_bool("is_hex").unwrap_or(true);
                let with_response = get_bool("with_response").unwrap_or(true);
                let bytes = if is_hex {
                    match parse_hex_bytes(data_str) {
                        Ok(b) => b,
                        Err(e) => return json!({"status": "error", "message": e}),
                    }
                } else {
                    data_str.as_bytes().to_vec()
                };
                match ble.write_characteristic(su, cu, bytes, with_response) {
                    Ok(()) => json!({"status": "ok", "queued": true}),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }
            "ble_gatt_subscribe" => {
                let Some(ref ble) = self.ble_central else {
                    return json!({"status": "error", "message": "Desktop BLE Central service unavailable"});
                };
                let su = get_str("service_uuid").unwrap_or("");
                let cu = get_str("char_uuid").unwrap_or("");
                let enable = get_bool("enable").unwrap_or(true);
                match ble.set_notify(su, cu, enable) {
                    Ok(()) => json!({"status": "ok", "enable": enable}),
                    Err(e) => json!({"status": "error", "message": e}),
                }
            }
            other => json!({ "status": "error", "message": format!("Unknown desktop bridge action: {}", other) }),
        }
    }
}

impl Drop for DesktopBridgeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::DaemonClient;

    #[test]
    fn authenticated_bridge_enforces_lock_mode_and_swd_yield() {
        let events = EventBus::new();
        let serial = Arc::new(SerialService::new(events.clone()));
        let probe = Arc::new(DebugProbeManager::new(Arc::new(DaemonClient::new())));
        let srv = DesktopBridgeServer::new(Arc::clone(&serial), Arc::clone(&probe), events);
        let port = srv.start(false).unwrap();
        let token = srv.token().to_string();

        let call_bridge = |payload: Value| -> Value {
            let mut stream = TcpStream::connect(format!("127.0.0.1:{}", port)).unwrap();
            writeln!(stream, "{}", payload).unwrap();
            let mut resp = String::new();
            BufReader::new(stream).read_line(&mut resp).unwrap();
            serde_json::from_str(resp.trim()).unwrap()
        };

        // 1. Rejects missing/wrong token
        let unauth = call_bridge(json!({"action": "get_ui_state"}));
        assert_eq!(unauth["status"], "error");

        // 2. Shared mode allows SWD yield & serial read/write on VCOM0
        serial.open("VCOM0", 115200, false).unwrap();
        let st = call_bridge(json!({"action": "get_ui_state", "token": token}));
        assert_eq!(st["control_mode"], "shared");

        let paused = call_bridge(json!({"action": "swd_pause_live_watch", "token": token, "label": "MCP Flash"}));
        assert_eq!(paused["status"], "paused");
        let lease_a = paused["lease_id"].as_str().unwrap().to_string();
        assert!(probe.is_live_watch_paused());

        // Wrong lease_id from another client must NOT release active lease_a!
        let wrong_resume = call_bridge(json!({"action": "swd_resume_live_watch", "token": token, "lease_id": "forged-other-client"}));
        assert_eq!(wrong_resume["status"], "error");
        assert!(probe.is_live_watch_paused());

        let resumed = call_bridge(json!({"action": "swd_resume_live_watch", "token": token, "lease_id": lease_a}));
        assert_eq!(resumed["status"], "resumed");
        assert!(!probe.is_live_watch_paused());

        // TTL lease auto-expiry prevents wedging Live Watch when an external MCP client crashes
        let short_lease = call_bridge(json!({"action": "swd_pause_live_watch", "token": token, "label": "Crash Test", "ttl_ms": 60}));
        assert_eq!(short_lease["status"], "paused");
        assert!(probe.is_live_watch_paused());
        thread::sleep(Duration::from_millis(90));
        srv.reap_expired_swd_leases();
        assert!(!probe.is_live_watch_paused());

        // Per-client isolated serial RX cursors (`client_id`)
        serial.open("VCOM1", 115200, false).unwrap();
        serial.send("VCOM1", b"HELLO_ISOLATED\r\n").unwrap();
        thread::sleep(Duration::from_millis(40));
        let r_c1 = call_bridge(json!({"action": "read_serial_data", "token": token, "port_name": "VCOM0", "client_id": "agent-1", "clear_buffer": true}));
        let r_c2 = call_bridge(json!({"action": "read_serial_data", "token": token, "port_name": "VCOM0", "client_id": "agent-2", "clear_buffer": true}));
        assert!(r_c1["text"].as_str().unwrap_or("").contains("HELLO_ISOLATED"));
        assert!(r_c2["text"].as_str().unwrap_or("").contains("HELLO_ISOLATED"));

        // 3. Locked mode rejects external writes with structured resource_busy
        srv.set_mcp_shared(false);
        let blocked = call_bridge(json!({"action": "send_serial_data", "token": token, "port_name": "VCOM0", "data": "AT"}));
        assert_eq!(blocked["status"], "resource_busy");

        serial.close_all();
        srv.stop();
    }

    #[test]
    fn bridge_serial_shared_open_port_alias_tail_read_and_tx_echo() {
        let events = EventBus::new();
        let tx_echoes: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let tx_echoes_cb = Arc::clone(&tx_echoes);
        let _sub = events.subscribe(move |ev| {
            if let BackendEvent::SerialTx(tx) = ev {
                tx_echoes_cb.lock().unwrap().push((
                    tx.port.to_string(),
                    tx.source.to_string(),
                    String::from_utf8_lossy(&tx.data).to_string(),
                ));
            }
        });

        let serial = Arc::new(SerialService::new(events.clone()));
        let probe = Arc::new(DebugProbeManager::new(Arc::new(DaemonClient::new())));
        let srv = DesktopBridgeServer::new(Arc::clone(&serial), Arc::clone(&probe), events.clone());

        // 1. In shared mode, `open` without explicit `access_mode` opens unopened VCOM0 using `port` alias!
        let open_res = srv
            .dispatch_compact_serial_local(&json!({
                "action": "open",
                "port": "VCOM0",
                "baudrate": 115200
            }))
            .unwrap();
        assert_eq!(open_res["status"], "opened");
        assert_eq!(open_res["port"], "VCOM0");

        // 2. Send via `hil_serial` with `port` alias emits `BackendEvent::SerialTx` with source="mcp"
        let send_res = srv
            .dispatch_compact_serial_local(&json!({
                "action": "send",
                "port": "VCOM0",
                "data": "AT+VER",
                "append_crlf": true
            }))
            .unwrap();
        assert_eq!(send_res["status"], "ok");
        events.flush();
        {
            let echoed = tx_echoes.lock().unwrap();
            assert!(
                echoed.iter().any(|(p, src, txt)| p == "VCOM0" && src == "mcp" && txt == "AT+VER\r\n"),
                "Expected SerialTx UI echo for MCP send, got {:?}",
                *echoed
            );
        }

        // 3. First-read tail behavior: flood 310 chunks (> 256 page cap) via VCOM1 -> VCOM0
        serial.open("VCOM1", 115200, false).unwrap();
        for i in 0..310u32 {
            let line = format!("CHUNK_{:03}\r\n", i);
            serial.send("VCOM1", line.as_bytes()).unwrap();
        }
        // Wait for async virtual loopback thread to flush all chunks into CaptureRing
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let snap = serial.snapshot_tail(Some("VCOM0"), 5);
            if snap.events.iter().any(|e| e.text.contains("CHUNK_309")) {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        // Brand-new client calling `read` gets latest tail (`CHUNK_309`), NOT stale `CHUNK_000`!
        let tail_read = srv
            .dispatch_compact_serial_local(&json!({
                "action": "read",
                "port": "VCOM0",
                "client_id": "fresh-agent-tail"
            }))
            .unwrap();
        let tail_txt = tail_read["text"].as_str().unwrap_or("");
        assert!(
            tail_txt.contains("CHUNK_309"),
            "Fresh client read must return latest tail CHUNK_309, got len={} tail={:?}",
            tail_txt.len(),
            &tail_txt[tail_txt.len().saturating_sub(120)..]
        );

        // Explicit `from_start: true` starts from oldest buffered entry
        let start_read = srv
            .dispatch_compact_serial_local(&json!({
                "action": "read",
                "port": "VCOM0",
                "client_id": "fresh-agent-oldest",
                "from_start": true
            }))
            .unwrap();
        assert!(
            start_read["text"].as_str().unwrap_or("").contains("CHUNK_000"),
            "from_start=true must start from CHUNK_000"
        );

        // 4. In-process `send_and_expect` with virtual MCU auto-reply (close VCOM1 so VCOM0 replies directly)
        serial.close("VCOM1");
        let expect_res = srv
            .dispatch_compact_serial_local(&json!({
                "action": "send_and_expect",
                "port": "VCOM0",
                "data": "AT+VER",
                "append_crlf": true,
                "expect": "READY",
                "timeout_ms": 1500
            }))
            .unwrap();
        assert_eq!(
            expect_res["matched"].as_bool(),
            Some(true),
            "send_and_expect failed: {:?}",
            expect_res
        );
        assert!(!probe.is_live_watch_paused(), "Serial dispatch must NEVER pause SWD LiveWatch");

        serial.close_all();
    }
}
