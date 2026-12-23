use hil_runtime::{
    bridge::IdleReapingBridge,
    config,
    runner::{remove_active_marker, report_root, Jobs, Worker},
};
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
const EMBEDDED_COMPACT_TOOLS_JSON: &str = include_str!("../../daemon/mcp-tools-compact.json");
const EMBEDDED_FULL_TOOLS_JSON: &str = include_str!("../../daemon/mcp-tools.json");
const MCP_AI_INSTRUCTIONS: &str = "AI-HIL Debugger Hardware MCP (compact mode, pure-Rust hil-native): Prefer single-turn compound actions & resources (`hil://status`, `hil://probes`, `hil://packs`, `hil://serial/ports`): (1) `hil_diagnose` for one-shot board triage (note SWD core reads briefly halt a running MCU unless `allow_halt=false`); (2) `hil_probe(action='batch_read_mem'|'read_var'|'read_vars'|'write_var'|'search_mem')`; (3) `hil_serial(action='send_and_expect'|'ble_dtm')`; (4) `hil_flash(action='list_targets'|'flash_and_verify', backend='auto'|'probe-rs'|'pyocd')`. Stop RTT/JScope via `hil_stream` before exclusive SWD operations.";

fn dispatch_compact_serial(args: &Value) -> Result<Value, String> {
    let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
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

    if action == "ble_dtm" {
        let encoded = hil_runtime::ble_dtm::encode_ble_dtm_command(&norm_val)?;
        let dry_run = norm_val["dry_run"].as_bool().unwrap_or(false);
        let port_name = norm_val["port_name"].as_str().map(str::to_string);
        if dry_run {
            return Ok(json!({
                "status": "ok",
                "dry_run": true,
                "dtm_mode": encoded.mode,
                "dtm_cmd": encoded.cmd,
                "frequency_mhz": encoded.frequency_mhz,
                "tx_hex": encoded.hex,
                "tx_bytes": encoded.bytes.len(),
                "backend": "rust-native"
            }));
        }
        let timeout_ms = norm_val["timeout_ms"].as_u64().unwrap_or(1500).clamp(100, 15_000);
        // Drain stale RX bytes before transmitting DTM/HCI command
        let clear_args = json!({"port_name": port_name, "clear_buffer": true, "format": "hex", "timeout": 0.01});
        let _ = match hil_runtime::ui_bridge::call("read_serial_data", &clear_args) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => hil_runtime::serial_api::dispatch("read_serial_data", &clear_args),
            Err(e) => Err(e),
        };
        let send_args = json!({
            "port_name": port_name,
            "data": encoded.hex,
            "is_hex": true,
            "append_crlf": false,
        });
        match hil_runtime::ui_bridge::call("send_serial_data", &send_args)? {
            Some(resp) => {
                let st = resp["status"].as_str().unwrap_or("");
                if st == "resource_busy" {
                    return Ok(resp);
                }
                if st == "error" {
                    return Err(resp["message"]
                        .as_str()
                        .unwrap_or("Desktop bridge send_serial_data failed")
                        .to_string());
                }
            }
            None => {
                hil_runtime::serial_api::dispatch("send_serial_data", &send_args)?;
            }
        }
        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);
        let mut rx_bytes: Vec<u8> = Vec::new();
        while Instant::now() < deadline {
            let poll_args = json!({"port_name": port_name, "clear_buffer": true, "format": "hex", "timeout": 0.03});
            let chunk = match hil_runtime::ui_bridge::call("read_serial_data", &poll_args)? {
                Some(v) => {
                    let st = v["status"].as_str().unwrap_or("");
                    if st == "resource_busy" {
                        return Ok(v);
                    }
                    if st == "error" {
                        return Err(v["message"]
                            .as_str()
                            .unwrap_or("Desktop bridge read_serial_data failed")
                            .to_string());
                    }
                    v
                }
                None => hil_runtime::serial_api::dispatch("read_serial_data", &poll_args)?,
            };
            if let Some(hex_s) = chunk["data"].as_str() {
                let part = hil_runtime::ble_dtm::parse_hex_string(hex_s);
                if !part.is_empty() {
                    rx_bytes.extend_from_slice(&part);
                    let decoded = hil_runtime::ble_dtm::decode_ble_dtm_response(&encoded, &rx_bytes);
                    if decoded["parsed"].as_bool().unwrap_or(false) {
                        return Ok(json!({
                            "status": if decoded["ok"].as_bool().unwrap_or(false) { "ok" } else { "error" },
                            "port_name": port_name,
                            "dtm_mode": encoded.mode,
                            "dtm_cmd": encoded.cmd,
                            "frequency_mhz": encoded.frequency_mhz,
                            "tx_hex": encoded.hex,
                            "elapsed_ms": start.elapsed().as_millis() as u64,
                            "response": decoded,
                            "backend": "rust-native"
                        }));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let decoded = hil_runtime::ble_dtm::decode_ble_dtm_response(&encoded, &rx_bytes);
        return Ok(json!({
            "status": "timeout",
            "port_name": port_name,
            "dtm_mode": encoded.mode,
            "dtm_cmd": encoded.cmd,
            "frequency_mhz": encoded.frequency_mhz,
            "tx_hex": encoded.hex,
            "elapsed_ms": start.elapsed().as_millis() as u64,
            "response": decoded,
            "backend": "rust-native"
        }));
    }

    if action == "send_and_expect" {
        let port_name = norm_val["port_name"].as_str().map(str::to_string);
        let payload = norm_val["data"].as_str().unwrap_or("").to_string();
        let expect_pat = norm_val["expect"].as_str().unwrap_or("").to_string();
        let is_regex = norm_val["is_regex"].as_bool().unwrap_or(false);
        let timeout_ms = norm_val["timeout_ms"].as_u64().unwrap_or(2000).clamp(100, 30_000);
        let rx_regex = if !expect_pat.is_empty() && is_regex {
            Some(regex::Regex::new(&expect_pat).map_err(|e| format!("Invalid regex in `expect`: {e}"))?)
        } else {
            None
        };
        // Clear stale RX buffer first
        let clear_args = json!({"port_name": port_name, "clear_buffer": true, "timeout": 0.01});
        let _ = match hil_runtime::ui_bridge::call("read_serial_data", &clear_args) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => hil_runtime::serial_api::dispatch("read_serial_data", &clear_args),
            Err(e) => Err(e),
        };
        let send_args = json!({
            "port_name": port_name,
            "data": payload,
            "is_hex": norm_val["is_hex"].as_bool().unwrap_or(false),
            "append_crlf": norm_val["append_crlf"].as_bool().unwrap_or(false),
        });
        match hil_runtime::ui_bridge::call("send_serial_data", &send_args)? {
            Some(resp) => {
                let st = resp["status"].as_str().unwrap_or("");
                if st == "resource_busy" {
                    return Ok(resp);
                }
                if st == "error" {
                    return Err(resp["message"]
                        .as_str()
                        .unwrap_or("Desktop bridge send_serial_data failed")
                        .to_string());
                }
            }
            None => {
                hil_runtime::serial_api::dispatch("send_serial_data", &send_args)?;
            }
        }
        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);
        let mut collected = String::new();
        let mut matched = false;
        while Instant::now() < deadline {
            let poll_args = json!({"port_name": port_name, "clear_buffer": true, "timeout": 0.03});
            let chunk = match hil_runtime::ui_bridge::call("read_serial_data", &poll_args)? {
                Some(v) => {
                    let st = v["status"].as_str().unwrap_or("");
                    if st == "resource_busy" {
                        return Ok(v);
                    }
                    if st == "error" {
                        return Err(v["message"]
                            .as_str()
                            .unwrap_or("Desktop bridge read_serial_data failed")
                            .to_string());
                    }
                    v
                }
                None => hil_runtime::serial_api::dispatch("read_serial_data", &poll_args)?,
            };
            let text = chunk["data"].as_str().unwrap_or("");
            if !text.is_empty() {
                collected.push_str(text);
                // Keep a bounded 256 KiB sliding tail so long noisy sessions cannot OOM or O(N^2) stall.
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
            std::thread::sleep(Duration::from_millis(15));
        }
        return Ok(json!({
            "port_name": port_name,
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
    if mapped == "get_ui_state" {
        return match hil_runtime::ui_bridge::call("get_ui_state", &norm_val)? {
            Some(v) => Ok(v),
            None => Ok(json!({
                "status": "standalone",
                "owner": "mcp-native",
                "control_mode": "shared",
                "serial_sessions": [],
                "capabilities": {
                    "serial_read": true, "serial_read_tx": true, "serial_open": true,
                    "serial_write": true, "serial_close": true, "serial_reset": true,
                    "serial_lines": true, "serial_reconfigure": true
                }
            })),
        };
    }
    if mapped == "get_serial_snapshot" {
        return hil_runtime::ui_bridge::call("get_serial_snapshot", &norm_val)?
            .ok_or_else(|| "Desktop UI bridge is not available; no shared serial snapshot exists".into());
    }
    match hil_runtime::ui_bridge::call(mapped, &norm_val)? {
        Some(v) => Ok(v),
        None => hil_runtime::serial_api::dispatch(mapped, &norm_val),
    }
}

fn call_worker_bridge(
    bridge: &IdleReapingBridge,
    method: &str,
    args: Value,
    timeout: Duration,
) -> Result<Value, String> {
    // Release any held native probe-rs USB handle before handing SWD off to Python PyOCD worker
    hil_runtime::native_stream::stop_all_streams();
    hil_runtime::native_probe::global().release();
    bridge.call(method, args, timeout)
}

fn prune_spill_dir(spill_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(spill_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        if now.duration_since(mtime).unwrap_or_default() > Duration::from_secs(24 * 3600) {
            let _ = std::fs::remove_file(&p);
        } else {
            files.push((mtime, p));
        }
    }
    if files.len() > 60 {
        files.sort_by_key(|(t, _)| *t);
        for (_, old) in files.iter().take(files.len() - 60) {
            let _ = std::fs::remove_file(old);
        }
    }
}

fn apply_native_token_budget(value: Value, max_chars: Option<usize>) -> String {
    let budget = max_chars.unwrap_or(8_000).clamp(500, 100_000);
    let raw = serde_json::to_string(&value).unwrap_or_else(|_| "{}".into());
    let total_chars = raw.chars().count();
    if total_chars <= budget {
        return raw;
    }
    let half = budget.saturating_sub(420).max(200) / 2;
    let preview_head: String = raw.chars().take(half).collect();
    let preview_tail: String = raw
        .chars()
        .skip(total_chars.saturating_sub(half))
        .collect();
    let user_scope = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".into())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect::<String>();
    let spill_dir = std::env::temp_dir().join(format!("ai-hil-mcp-spill-{}", user_scope));
    let _ = std::fs::create_dir_all(&spill_dir);
    prune_spill_dir(&spill_dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let spill_path = spill_dir.join(format!("mcp-native-{}-{}.json", std::process::id(), ts));
    let saved = std::fs::write(&spill_path, &raw)
        .ok()
        .map(|_| spill_path.display().to_string());
    serde_json::to_string(&json!({
        "truncated": true,
        "original_chars": total_chars,
        "budget_chars": budget,
        "full_output_path": saved,
        "spill_file": saved,
        "preview_head": preview_head,
        "preview_tail": preview_tail,
        "preview": preview_head,
        "hint": "Output exceeded max_chars budget; inspect full_output_path or narrow filter/max_results."
    }))
    .unwrap_or(raw)
}

struct SwdBridgeLeaseGuard {
    paused: bool,
}

impl Drop for SwdBridgeLeaseGuard {
    fn drop(&mut self) {
        if self.paused {
            let _ = hil_runtime::ui_bridge::call("swd_resume_live_watch", &json!({}));
        }
    }
}

fn needs_swd_exclusive_arbitration(method: &str, args: &Value) -> bool {
    let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    match method {
        "hil_flash" => matches!(action.as_str(), "flash" | "flash_and_verify" | "erase" | "verify"),
        "hil_probe" => matches!(
            action.as_str(),
            "write_mem"
                | "write_byte"
                | "write_var"
                | "reset"
                | "load"
                | "halt"
                | "resume"
                | "step"
                | "set_breakpoint"
                | "clear_breakpoint"
                | "backtrace"
                | "capture_lcd"
        ),
        "hil_stream" => matches!(action.as_str(), "start_rtt" | "start_jscope"),
        "hil_diagnose" => args["allow_halt"].as_bool().unwrap_or(true),
        "hil_svd" => matches!(action.as_str(), "write" | "write_field"),
        "flash_firmware"
        | "verify_flash"
        | "erase_flash"
        | "write_memory"
        | "write_memory_byte"
        | "load_file_to_memory"
        | "reset_target"
        | "halt_target"
        | "resume_target"
        | "step_target"
        | "set_breakpoint"
        | "clear_breakpoint"
        | "backtrace"
        | "capture_lcd_framebuffer"
        | "start_rtt"
        | "start_jscope_sampling"
        | "diagnose_hardfault"
        | "svd_write_register"
        | "svd_write_field" => true,
        _ => false,
    }
}

enum SwdBridgeArb {
    NotPaused,
    Paused,
    Busy(Value),
}

fn acquire_swd_bridge_arbitration(method: &str, args: &Value) -> Result<SwdBridgeArb, String> {
    if !needs_swd_exclusive_arbitration(method, args) {
        return Ok(SwdBridgeArb::NotPaused);
    }
    match hil_runtime::ui_bridge::call("swd_pause_live_watch", &json!({"method": method, "label": format!("MCP: {method}")})) {
        Ok(Some(resp)) => {
            if resp["status"].as_str() == Some("resource_busy") {
                return Ok(SwdBridgeArb::Busy(resp));
            }
            Ok(SwdBridgeArb::Paused)
        }
        Ok(None) | Err(_) => Ok(SwdBridgeArb::NotPaused),
    }
}

fn worker_timeout_for(method: &str, args: &Value) -> Duration {
    let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    if method.contains("flash")
        || method.contains("dump")
        || method.contains("load_file")
        || method == "hil_flash"
        || (method == "hil_probe" && matches!(action.as_str(), "dump" | "load" | "flash" | "erase"))
    {
        return Duration::from_secs(300);
    }
    if method == "hil_stream" && action == "rtt_send_and_expect" {
        let user_ms = args["timeout_ms"].as_u64().unwrap_or(2000).clamp(100, 60_000);
        return Duration::from_millis(user_ms + 15_000);
    }
    if method == "hil_diagnose"
        || method == "svd_read_all_registers"
        || method == "backtrace"
        || method == "sample_pc_trace"
        || (method == "hil_svd" && action == "read_all")
        || (method == "hil_analyze" && action == "pc_trace")
        || (method == "hil_probe"
            && matches!(action.as_str(), "search_mem" | "read_vars" | "backtrace" | "capture_lcd"))
    {
        return Duration::from_secs(60);
    }
    Duration::from_secs(30)
}

fn dispatch_ing_uart_flash(args: &Value) -> Result<Value, String> {
    let port_name = args["port_name"]
        .as_str()
        .ok_or("ing_uart_flash requires `port_name`")?
        .to_string();
    let mut temp_ini_path: Option<PathBuf> = None;
    let (file_path, bin_addr_override) = if let Some(fp) = args["file_path"].as_str() {
        (fp.to_string(), None)
    } else if let Some(bins) = args["bins"].as_array().filter(|a| !a.is_empty()) {
        if bins.len() == 1 {
            let b0 = &bins[0];
            let fp = b0["path"]
                .as_str()
                .or_else(|| b0["file_path"].as_str())
                .ok_or("ing_uart_flash bins[0] requires `path`")?
                .to_string();
            let addr = b0["address"]
                .as_u64()
                .map(|v| format!("0x{v:X}"))
                .or_else(|| b0["address"].as_str().map(str::to_string));
            (fp, addr)
        } else {
            // Synthesize a temporary INI manifest for multi-bin ING UART flashing
            // Matches `parse_ini_file`: [main] family, [uart] baud, [options] launch
            let mut ini = String::from("[main]\n");
            if let Some(fam) = args["chip_family"].as_str().or_else(|| args["target_override"].as_str()) {
                ini.push_str(&format!("family={fam}\n"));
            }
            ini.push_str("[uart]\n");
            ini.push_str(&format!("baud={}\n", args["baudrate"].as_u64().unwrap_or(115200)));
            ini.push_str("[options]\nlaunch=1\n");
            for (idx, item) in bins.iter().enumerate() {
                let fp = item["path"]
                    .as_str()
                    .or_else(|| item["file_path"].as_str())
                    .ok_or_else(|| format!("ing_uart_flash bins[{idx}] requires `path`"))?;
                let addr = item["address"]
                    .as_u64()
                    .map(|v| format!("0x{v:X}"))
                    .or_else(|| item["address"].as_str().map(str::to_string))
                    .ok_or_else(|| format!("ing_uart_flash bins[{idx}] requires `address`"))?;
                ini.push_str(&format!(
                    "[bin-{idx}]\nChecked=1\nName=bin_{idx}\nFileName={fp}\nAddress={addr}\n"
                ));
            }
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp = std::env::temp_dir().join(format!("ing-multi-{}-{ts}.ini", std::process::id()));
            std::fs::write(&tmp, ini).map_err(|e| format!("Failed to write temp ING INI: {e}"))?;
            let tmp_str = tmp.display().to_string();
            temp_ini_path = Some(tmp);
            (tmp_str, None)
        }
    } else {
        return Err("ing_uart_flash requires `file_path` (.ini or .bin) or `bins`".into());
    };
    let is_ini = file_path.to_ascii_lowercase().ends_with(".ini");
    let family = args["chip_family"]
        .as_str()
        .or_else(|| args["target_override"].as_str())
        .map(str::to_string);
    let target_baud = args["baudrate"].as_u64().map(|v| v as u32);
    let single_address = bin_addr_override
        .or_else(|| args["offset"].as_u64().map(|v| format!("0x{v:X}")))
        .or_else(|| args["address"].as_u64().map(|v| format!("0x{v:X}")))
        .or_else(|| args["address"].as_str().map(str::to_string));
    let manual_boot = args["manual_boot"].as_bool().unwrap_or(true);
    let timeout_sec = args["timeout_sec"].as_u64().unwrap_or(20).clamp(5, 120);
    let mut ui_reopen_baud: Option<u32> = None;
    if let Ok(Some(ui)) = hil_runtime::ui_bridge::call("get_ui_state", &json!({})) {
        let mode = ui["control_mode"].as_str().unwrap_or("shared");
        let ui_session = ui["serial_sessions"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find(|s| {
                    s["port"]
                        .as_str()
                        .map(|p| p.eq_ignore_ascii_case(&port_name))
                        .unwrap_or(false)
                })
            });
        if let Some(sess) = ui_session {
            if mode == "ui_locked" {
                if let Some(tmp) = temp_ini_path {
                    let _ = std::fs::remove_file(tmp);
                }
                return Ok(json!({
                    "status": "resource_busy",
                    "resource": port_name,
                    "owner": "desktop-ui",
                    "retryable": false,
                    "message": format!("桌面端已独占锁定串口 {}，无法执行 ING UART 烧录；请先关闭串口或切换至 MCP 共享模式。", port_name)
                }));
            }
            // Shared mode: temporarily close UI's COM handle so ING ISP can open it exclusively, then restore.
            ui_reopen_baud = Some(sess["baudrate"].as_u64().unwrap_or(115200) as u32);
            let _ = hil_runtime::ui_bridge::call("close_serial_port", &json!({"port_name": port_name}));
            std::thread::sleep(Duration::from_millis(120));
        }
    }
    let req = hil_runtime::ing::IngFlashRequest {
        job_id: format!("mcp-ing-{}", std::process::id()),
        port_name: port_name.clone(),
        mode: if is_ini { "ini".into() } else { "single".into() },
        ini_path: if is_ini { Some(file_path.clone()) } else { None },
        single_file_path: if is_ini { None } else { Some(file_path.clone()) },
        single_address,
        family,
        target_baud,
        manual_boot: Some(manual_boot),
        timeout_sec: Some(timeout_sec),
    };
    let mut last_stage = String::from("init");
    let mut last_pct: f32 = 0.0;
    let progress = std::sync::Mutex::new((String::new(), 0.0f32));
    let flash_res = hil_runtime::ing::run_flash_core(&req, &|_job, stage, _cur, _tot, pct, _kbps, msg| {
        if let Ok(mut g) = progress.lock() {
            g.0 = format!("{stage}: {msg}");
            g.1 = pct;
        }
    });
    if let Some(tmp) = temp_ini_path {
        let _ = std::fs::remove_file(tmp);
    }
    let mut ui_reopen_error: Option<String> = None;
    if let Some(baud) = ui_reopen_baud {
        if let Err(e) = hil_runtime::ui_bridge::call(
            "open_serial_port",
            &json!({"port_name": port_name, "baudrate": baud}),
        ) {
            ui_reopen_error = Some(e);
        }
    }
    flash_res?;
    if let Ok(g) = progress.lock() {
        last_stage = g.0.clone();
        last_pct = g.1;
    }
    Ok(json!({
        "status": "success",
        "port_name": port_name,
        "file_path": file_path,
        "final_stage": last_stage,
        "progress_pct": last_pct,
        "ui_reopen_error": ui_reopen_error
    }))
}

fn dispatch(
    jobs: &Jobs,
    bridge: &IdleReapingBridge,
    method: &str,
    args: &Value,
) -> Result<Value, String> {
    match method {
        "hil_serial" => dispatch_compact_serial(args),
        "hil_ble" => hil_runtime::ble_dtm::dispatch_compact_ble(args),
        "hil_probe" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            let needs_arb = !matches!(action.as_str(), "list");
            let arb = if needs_arb {
                acquire_swd_bridge_arbitration("hil_probe", args)?
            } else {
                SwdBridgeArb::NotPaused
            };
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_probe::dispatch_compact_probe(args)
        }
        "hil_svd" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            let needs_arb = matches!(action.as_str(), "read" | "read_all" | "write" | "write_field");
            let arb = if needs_arb {
                acquire_swd_bridge_arbitration("hil_svd", args)?
            } else {
                SwdBridgeArb::NotPaused
            };
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_svd::dispatch_compact_svd(args)
        }
        "hil_stream" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            let needs_arb = matches!(action.as_str(), "start_rtt" | "start_jscope");
            let arb = if needs_arb {
                acquire_swd_bridge_arbitration("hil_stream", args)?
            } else {
                SwdBridgeArb::NotPaused
            };
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_stream::dispatch_compact_stream(args)
        }
        "hil_test" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            match action.as_str() {
                "validate" => Ok(json!({"valid": true, "plan": config::load_plan(args)?})),
                "run" => jobs.start(args),
                "status" => jobs.status(args["run_id"].as_str().ok_or("run_id required")?),
                "events" => jobs.events(
                    args["run_id"].as_str().ok_or("run_id required")?,
                    args["after"].as_u64().unwrap_or(0),
                    args["limit"].as_u64().unwrap_or(200) as usize,
                ),
                "report" => jobs.report(args["run_id"].as_str().ok_or("run_id required")?),
                "stop" => jobs.stop(args["run_id"].as_str().ok_or("run_id required")?),
                _ => Err(format!("Unknown hil_test action: {action}")),
            }
        }
        "hil_flash" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            match action.as_str() {
                "list_targets" => {
                    if let Some(pp) = args["pack_path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        let _ = hil_runtime::cmsis_pack::register_pack_file(std::path::Path::new(pp));
                    }
                    Ok(hil_runtime::cmsis_pack::list_registered_targets())
                }
                "ing_uart_flash" => dispatch_ing_uart_flash(args),
                "inspect" => hil_runtime::image::dispatch("inspect_firmware_file", args),
                "merge_bin" => hil_runtime::image::dispatch("merge_bin_files", args),
                "merge_hex" => hil_runtime::image::dispatch("merge_hex_files", args),
                "flash" | "flash_and_verify" | "erase" | "verify" => {
                    let arb = acquire_swd_bridge_arbitration("hil_flash", args)?;
                    if let SwdBridgeArb::Busy(busy) = arb {
                        return Ok(busy);
                    }
                    let _guard = SwdBridgeLeaseGuard {
                        paused: matches!(arb, SwdBridgeArb::Paused),
                    };
                    let pref_backend = args["backend"]
                        .as_str()
                        .unwrap_or("auto")
                        .trim()
                        .to_ascii_lowercase();
                    let target_name = args["target_override"]
                        .as_str()
                        .or(args["target"].as_str())
                        .unwrap_or("")
                        .trim();
                    let pack_path = args["pack_path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let can_use_native = pref_backend != "pyocd"
                        && !target_name.is_empty()
                        && hil_runtime::native_flash::supports_target(target_name, pack_path)
                            .is_some();
                    if can_use_native || pref_backend == "probe-rs" || pref_backend == "native" {
                        hil_runtime::native_stream::stop_all_streams();
                        let req = hil_runtime::native_flash::NativeFlashRequest {
                            file_path: args["file_path"].as_str().map(str::to_string),
                            target_name: target_name.to_string(),
                            pack_path: pack_path.map(str::to_string),
                            probe_id: args["probe_id"].as_str().map(str::to_string),
                            swd_khz: hil_runtime::native_probe::swd_khz_from_args(args),
                            base_address: args
                                .get("base_address")
                                .or_else(|| args.get("offset"))
                                .and_then(|v| hil_runtime::native_probe::parse_u64_arg(v).ok()),
                            verify: action == "flash_and_verify"
                                || args["verify"].as_bool().unwrap_or(false),
                            after_flash: args["after_flash"]
                                .as_str()
                                .unwrap_or("reset")
                                .to_string(),
                        };
                        match action.as_str() {
                            "erase" => hil_runtime::native_flash::erase_flash_native(&req),
                            "verify" => hil_runtime::native_flash::verify_flash_native(&req),
                            _ => hil_runtime::native_flash::flash_firmware_native(&req),
                        }
                    } else {
                        call_worker_bridge(bridge, "hil_flash", args.clone(), Duration::from_secs(300))
                    }
                }
                _ => {
                    let arb = acquire_swd_bridge_arbitration("hil_flash", args)?;
                    if let SwdBridgeArb::Busy(busy) = arb {
                        return Ok(busy);
                    }
                    let _guard = SwdBridgeLeaseGuard {
                        paused: matches!(arb, SwdBridgeArb::Paused),
                    };
                    call_worker_bridge(bridge, "hil_flash", args.clone(), Duration::from_secs(300))
                }
            }
        }
        "hil_analyze" => {
            let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            if action == "pc_trace" {
                let arb = acquire_swd_bridge_arbitration("hil_analyze:pc_trace", args)?;
                if let SwdBridgeArb::Busy(busy) = arb {
                    return Ok(busy);
                }
                let _guard = SwdBridgeLeaseGuard {
                    paused: matches!(arb, SwdBridgeArb::Paused),
                };
                return hil_runtime::native_analyze::dispatch_compact_analyze(args);
            }
            hil_runtime::native_analyze::dispatch_compact_analyze(args)
        }
        "list_probes" | "read_memory" | "write_memory" | "write_memory_byte"
        | "write_memory_16" | "write_memory_64" | "read_core_registers" | "reset_target"
        | "dump_memory_to_file" | "load_file_to_memory" | "capture_lcd_framebuffer" => {
            let arb = if method != "list_probes" {
                acquire_swd_bridge_arbitration(method, args)?
            } else {
                SwdBridgeArb::NotPaused
            };
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_probe::dispatch_legacy_probe(method, args)
        }
        "svd_get_devices" | "svd_get_peripherals" | "svd_get_registers" | "svd_read_register"
        | "svd_read_all_registers" | "svd_write_register" | "svd_write_field"
        | "svd_import_pack" => {
            let needs_arb = matches!(
                method,
                "svd_read_register" | "svd_read_all_registers" | "svd_write_register" | "svd_write_field"
            );
            let arb = if needs_arb {
                acquire_swd_bridge_arbitration(method, args)?
            } else {
                SwdBridgeArb::NotPaused
            };
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_svd::dispatch_legacy_svd(method, args)
        }
        "start_rtt" | "stop_rtt" | "read_rtt" | "send_rtt" | "start_jscope_sampling"
        | "stop_jscope_sampling" => hil_runtime::native_stream::dispatch_legacy_stream(method, args),
        "analyze_firmware_resources" => hil_runtime::native_analyze::analyze_firmware_resources(args),
        "sample_pc_trace" => {
            let arb = acquire_swd_bridge_arbitration("sample_pc_trace", args)?;
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_analyze::sample_pc_trace(args)
        }
        "analyze_instrumentation" => hil_runtime::native_analyze::analyze_instrumentation(args),
        "analyze_crash_bundle" => hil_runtime::native_analyze::analyze_crash_bundle(args),
        "analyze_power_capture" => hil_runtime::native_analyze::analyze_power_capture(args),
        "ing_uart_flash" => dispatch_ing_uart_flash(args),
        "get_ui_state" => match hil_runtime::ui_bridge::call("get_ui_state", args)? {
            Some(value) => Ok(value),
            None => Ok(json!({
                "status": "standalone",
                "owner": "mcp-native",
                "control_mode": "shared",
                "serial_sessions": [],
                "capabilities": {
                    "serial_read": true,
                    "serial_read_tx": true,
                    "serial_open": true,
                    "serial_write": true,
                    "serial_close": true,
                    "serial_reset": true,
                    "serial_lines": true,
                    "serial_reconfigure": true
                }
            })),
        },
        "get_serial_snapshot" => hil_runtime::ui_bridge::call("get_serial_snapshot", args)?
            .ok_or_else(|| "Desktop UI bridge is not available; no shared serial snapshot exists".into()),
        "list_serial_ports" | "open_serial_port" | "close_serial_port" | "send_serial_data"
        | "read_serial_data" | "set_serial_lines" | "reconfigure_serial" | "reset_serial" => {
            let mut norm = args.as_object().cloned().unwrap_or_default();
            if !norm.contains_key("port_name") {
                if let Some(p) = norm.get("port").cloned() {
                    norm.insert("port_name".into(), p);
                }
            }
            let norm_val = Value::Object(norm);
            match hil_runtime::ui_bridge::call(method, &norm_val)? {
                Some(value) => Ok(value),
                None => hil_runtime::serial_api::dispatch(method, &norm_val),
            }
        }
        "read_memory_image" | "inspect_firmware_file" | "merge_hex_files" | "merge_bin_files" => {
            hil_runtime::image::dispatch(method, args)
        }
        "parse_axf_symbols"
        | "parse_firmware_functions"
        | "detect_rtos_kernel"
        | "resolve_symbol"
        | "elf_sections" => hil_runtime::symbols::dispatch(method, args),
        "render_framebuffer" => hil_runtime::pixels::render(args),
        "parse_svd_metadata" => {
            let path = PathBuf::from(
                args["custom_svd_path"]
                    .as_str()
                    .ok_or("custom_svd_path required")?,
            );
            if std::fs::metadata(&path).map_err(|e| e.to_string())?.len() > 32 * 1024 * 1024 {
                return Err("SVD exceeds 32 MiB".into());
            }
            let xml = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            hil_runtime::svd::parse(&xml, args["peripheral_name"].as_str())
        }
        "get_debug_capabilities" => Ok(
            json!({"schema_version":1,"hili":{"major":1,"max_payload":1024,"dictionary":1,"modes":["binary","text"]},"offline_analysis":["analyze_instrumentation","analyze_crash_bundle","analyze_power_capture"],"production_instruments":{"power_supply":[],"power_measurement":[]},"instrumentation_control":false,"uart_passive_observation":true,"hardware_verified":false,"limitations":["No power drivers installed","Target ports require board validation"]}),
        ),
        "validate_hiltest" => Ok(json!({"valid":true,"plan":config::load_plan(args)?})),
        "run_hiltest" => jobs.start(args),
        "get_hiltest_status" => jobs.status(args["run_id"].as_str().ok_or("run_id required")?),
        "get_hiltest_events" => jobs.events(
            args["run_id"].as_str().ok_or("run_id required")?,
            args["after"].as_u64().unwrap_or(0),
            args["limit"].as_u64().unwrap_or(200) as usize,
        ),
        "get_hiltest_report" => jobs.report(args["run_id"].as_str().ok_or("run_id required")?),
        "stop_hiltest" => jobs.stop(args["run_id"].as_str().ok_or("run_id required")?),
        "hil_diagnose" | "diagnose_hardfault" => {
            let arb = acquire_swd_bridge_arbitration("hil_diagnose", args)?;
            if let SwdBridgeArb::Busy(busy) = arb {
                return Ok(busy);
            }
            let _guard = SwdBridgeLeaseGuard {
                paused: matches!(arb, SwdBridgeArb::Paused),
            };
            hil_runtime::native_diagnose::dispatch_diagnose(args)
        }
        _ => {
            let paused = match acquire_swd_bridge_arbitration(method, args)? {
                SwdBridgeArb::Busy(busy) => return Ok(busy),
                SwdBridgeArb::Paused => true,
                SwdBridgeArb::NotPaused => false,
            };
            let _guard = SwdBridgeLeaseGuard { paused };
            call_worker_bridge(bridge, method, args.clone(), worker_timeout_for(method, args))
        }
    }
}
fn process_start_time(pid: u32) -> Option<u64> {
    let mut system = sysinfo::System::new();
    let pids = [sysinfo::Pid::from_u32(pid)];
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pids), true);
    system.process(sysinfo::Pid::from_u32(pid)).map(|p| p.start_time())
}
fn process_identity_alive(pid: u32, start: u64) -> bool { process_start_time(pid) == Some(start) }
fn terminate_owned_process(pid: u32, start: u64) {
    if !process_identity_alive(pid, start) { return; }
    #[cfg(windows)] {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/F", "/T", "/PID", &pid.to_string()]);
        hil_runtime::bridge::hide(&mut command);
        let _ = command.status();
    }
    #[cfg(not(windows))] {
        let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        let wait_until = Instant::now() + Duration::from_millis(800);
        while process_identity_alive(pid, start) && Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(50));
        }
        if process_identity_alive(pid, start) {
            let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
        }
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        println!("{}", json!({"state":"ERROR","error":error}));
        std::process::exit(2);
    }
}
fn run() -> Result<(), String> {
    let arguments: Vec<_> = std::env::args().collect();
    if let Some(at) = arguments.iter().position(|a| a == "--native-supervisor") {
        let folder = PathBuf::from(arguments.get(at + 1).ok_or("Supervisor folder required")?);
        let worker_pid = arguments.get(at + 2).ok_or("Worker PID required")?.parse::<u32>().map_err(|_| "Invalid worker PID")?;
        let parent_pid = arguments.get(at + 3).ok_or("Parent PID required")?.parse::<u32>().map_err(|_| "Invalid parent PID")?;
        let parent_start = arguments.get(at + 4).ok_or("Parent start time required")?.parse::<u64>().map_err(|_| "Invalid parent start time")?;
        let worker_start = arguments.get(at + 5).ok_or("Worker start time required")?.parse::<u64>().map_err(|_| "Invalid worker start time")?;
        let mut orphaned = false;
        let mut cancel_deadline = None;
        loop {
            if !process_identity_alive(worker_pid, worker_start) { break; }
            if !process_identity_alive(parent_pid, parent_start) {
                orphaned = true;
                cancel_deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
                // Publish the interruption reason before cancellation so the worker's
                // first final report cannot be mistaken for an ordinary user cancel.
                let _ = std::fs::write(folder.join("supervisor-lost"), b"service exited");
                let _ = std::fs::write(folder.join("cancel"), b"supervisor exited");
                if cancel_deadline.map_or(false, |deadline| Instant::now() >= deadline) { break; }
            }
            // status.done is not process reaping; keep the marker until the exact worker exits.
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut reaped = !process_identity_alive(worker_pid, worker_start);
        if orphaned && !reaped {
            terminate_owned_process(worker_pid, worker_start);
            let reap_deadline = Instant::now() + Duration::from_secs(10);
            while process_identity_alive(worker_pid, worker_start) && Instant::now() < reap_deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            reaped = !process_identity_alive(worker_pid, worker_start);
        }
        if orphaned {
            let completed_pass = std::fs::read(folder.join("status.json")).ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .map_or(false, |s| s["done"] == true && (s["state"] == "PASS" || s["state"] == "INTERRUPTED"));
            if !completed_pass {
                let _ = hil_runtime::report::interrupted(&folder, if reaped {
                    "HIL service exited; worker reaped, hardware outcome is unknown"
                } else {
                    "HIL service exited; worker did not terminate before deadline; hardware outcome is unknown"
                });
            }
        }
        if reaped {
            remove_active_marker(
                &folder.parent().unwrap_or(&folder).join("active-run.json"),
                folder.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                worker_pid,
                worker_start,
                true,
            );
        }
        return Ok(());
    }
    if let Some(at) = arguments.iter().position(|a| a == "--native-run") {
        let folder = PathBuf::from(arguments.get(at + 1).ok_or("Worker folder required")?);
        let ready = folder.join("supervisor-ready");
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !ready.is_file() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !ready.is_file() {
            let _ = hil_runtime::report::interrupted(&folder, "Lifecycle supervisor did not become ready before worker start");
            std::process::exit(2);
        }
        let plan: Value = serde_json::from_slice(
            &std::fs::read(folder.join("plan.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let result = Worker::new(plan, folder)?.run()?;
        std::process::exit(match result.as_str() {
            "PASS" => 0,
            "FAIL" => 1,
            "CANCELLED" => 3,
            _ => 2,
        });
    }
    let stdio_mcp = arguments.windows(2).any(|pair| {
        pair[0] == "--mode" && pair[1] == "stdio-mcp"
    });
    if !stdio_mcp && arguments
        .iter()
        .any(|a| ["--file", "--mode", "--validate", "--help"].contains(&a.as_str()))
    {
        if arguments.contains(&"--help".into()) {
            println!("hil-daemon --mode hiltest --file TEST --report-dir DIR [--validate] [--set NAME=VALUE]");
            return Ok(());
        }
        let mut args = json!({});
        let mut root = PathBuf::from("reports");
        let mut validate = false;
        let mut i = 1;
        let mut replay = None;
        while i < arguments.len() {
            let key = &arguments[i];
            if key == "--validate" {
                validate = true;
                i += 1;
                continue;
            }
            let value = arguments.get(i + 1).ok_or("Missing argument value")?;
            match key.as_str() {
                "--file" => args["file"] = json!(value),
                "--report-dir" => root = PathBuf::from(value),
                "--mode" if value == "hiltest" => {}
                "--set" => {
                    let (k, v) = value.split_once('=').ok_or("--set requires NAME=VALUE")?;
                    if args["parameters"].is_null() {
                        args["parameters"] = json!({});
                    }
                    args["parameters"][k] = json!(v);
                }
                "--replay-events" => replay = Some(value.clone()),
                _ => return Err(format!("Unknown CLI argument: {key}")),
            }
            i += 2;
        }
        if validate {
            println!("{}", json!({"valid":true,"plan":config::load_plan(&args)?}));
            return Ok(());
        }
        if let Some(path) = replay {
            let report =
                hil_runtime::replay::run(&config::load_plan(&args)?, &PathBuf::from(path), &root)?;
            println!("{report}");
            std::process::exit(if report["state"] == "PASS" { 0 } else { 1 });
        }
        let jobs = Jobs::new(root);
        let mut state = jobs.start(&args)?;
        println!("{state}");
        let _ = std::io::stdout().flush();
        let id = state["run_id"].as_str().unwrap().to_string();
        while state["done"] != true {
            std::thread::sleep(Duration::from_millis(100));
            state = jobs.status(&id)?;
        }
        println!("{state}");
        std::process::exit(match state["state"].as_str().unwrap_or("ERROR") {
            "PASS" => 0,
            "FAIL" => 1,
            "CANCELLED" => 3,
            _ => 2,
        });
    }
    let mut mcp_profile = std::env::var("AI_HIL_MCP_PROFILE")
        .unwrap_or_else(|_| "compact".into())
        .trim()
        .to_ascii_lowercase();
    for (idx, arg) in arguments.iter().enumerate() {
        if let Some(val) = arg.strip_prefix("--mcp-profile=") {
            mcp_profile = val.trim().to_ascii_lowercase();
        } else if arg == "--mcp-profile" {
            if let Some(val) = arguments.get(idx + 1) {
                mcp_profile = val.trim().to_ascii_lowercase();
            }
        }
    }
    let jobs = Jobs::new(report_root());
    let bridge = IdleReapingBridge::from_env();
    let stdin = std::io::stdin();
    let mut stdin_lock = stdin.lock();
    let mut stdout = std::io::stdout();
    const MAX_RPC_LINE: usize = 4 * 1024 * 1024;
    loop {
        let mut raw_line = Vec::new();
        let n = stdin_lock
            .by_ref()
            .take((MAX_RPC_LINE + 1) as u64)
            .read_until(b'\n', &mut raw_line)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if raw_line.len() > MAX_RPC_LINE {
            // Drain rest of oversized line so framing doesn't desync, then return JSON-RPC error instead of exiting.
            if !raw_line.ends_with(b"\n") {
                let mut sink = Vec::new();
                let _ = stdin_lock.read_until(b'\n', &mut sink);
            }
            writeln!(
                stdout,
                "{}",
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"RPC request exceeds 4 MiB limit"}})
            )
            .map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
            continue;
        }
        let line = String::from_utf8_lossy(&raw_line);
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                writeln!(stdout,"{}",json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}})).map_err(|e|e.to_string())?;
                stdout.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };
        if request["id"].is_null() {
            continue;
        }
        let id = request["id"].clone();
        let method = request["method"].as_str().unwrap_or("");
        let params = request.get("params").cloned().unwrap_or(json!({}));
        let result: Result<Value, String> = (|| match method {
            "initialize" => Ok(
                json!({
                    "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "resources": {"subscribe": false, "listChanged": false},
                        "prompts": {"listChanged": false}
                    },
                    "serverInfo": {"name": "embedded-hil-debugger", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": if mcp_profile == "full" {
                        "AI-HIL Debugger Hardware MCP (full legacy profile): Use `get_ui_state` before serial operations and stop RTT/JScope before exclusive SWD operations."
                    } else {
                        MCP_AI_INSTRUCTIONS
                    }
                }),
            ),
            "ping" => Ok(json!({})),
            "resources/list" => Ok(json!({
                "resources": [
                    {
                        "uri": "hil://status",
                        "name": "Live Hardware & Session Status",
                        "description": "Live Desktop UI bridge state, control_mode (shared/ui_locked), and enumerated serial ports.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "hil://capabilities",
                        "name": "HIL Debugger Capabilities",
                        "description": "Supported SWD, serial, flashing, SVD, and analysis capabilities.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "hil://ui/state",
                        "name": "Desktop UI & Hardware Bridge State",
                        "description": "Live Desktop UI serial sessions, MCP control_mode (shared/ui_locked), and SWD backend state.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "hil://serial/ports",
                        "name": "Enumerated Serial Ports",
                        "description": "Current serial ports with VID/PID/serial number and open state.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "hil://probes",
                        "name": "Connected SWD Debug Probes",
                        "description": "Live connected DAPLink/CMSIS-DAP/J-Link probes enumerated in pure Rust without halting any target.",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": "hil://packs",
                        "name": "Registered CMSIS-Pack Targets & SVD Bindings",
                        "description": "Built-in and imported CMSIS-Pack target MCUs with native Rust .FLM flashing and SVD bindings.",
                        "mimeType": "application/json"
                    }
                ]
            })),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or("");
                match uri {
                    "hil://status" => {
                        let ui = dispatch(&jobs, &bridge, "get_ui_state", &json!({})).unwrap_or_else(|_| json!({}));
                        let ports = dispatch(&jobs, &bridge, "list_serial_ports", &json!({})).unwrap_or_else(|_| json!([]));
                        let streams = dispatch(&jobs, &bridge, "hil_stream", &json!({"action": "status"})).unwrap_or_else(|_| json!({}));
                        let payload = json!({
                            "server": "embedded-hil-debugger",
                            "version": env!("CARGO_PKG_VERSION"),
                            "runtime": "hil-native",
                            "python_worker_running": bridge.is_running(),
                            "python_idle_reap_secs": bridge.idle_ttl().as_secs(),
                            "ui_state": ui,
                            "serial_ports": ports,
                            "streams": streams
                        });
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": payload.to_string()}]}))
                    }
                    "hil://capabilities" => {
                        let val = dispatch(&jobs, &bridge, "get_debug_capabilities", &json!({}))?;
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": val.to_string()}]}))
                    }
                    "hil://ui/state" => {
                        let val = dispatch(&jobs, &bridge, "get_ui_state", &json!({}))?;
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": val.to_string()}]}))
                    }
                    "hil://serial/ports" => {
                        let val = dispatch(&jobs, &bridge, "list_serial_ports", &json!({}))?;
                        let payload = if val.get("ports").map(|p| p.is_array()).unwrap_or(false) {
                            val
                        } else {
                            json!({"ports": val})
                        };
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": payload.to_string()}]}))
                    }
                    "hil://probes" => {
                        let val = hil_runtime::native_probe::dispatch_compact_probe(&json!({"action": "list"}))?;
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": val.to_string()}]}))
                    }
                    "hil://packs" => {
                        let val = hil_runtime::cmsis_pack::list_registered_targets();
                        Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": val.to_string()}]}))
                    }
                    _ => Err(format!("INVALID_PARAMS: Unknown MCP resource URI: {uri}")),
                }
            }
            "prompts/list" => Ok(json!({
                "prompts": [
                    {
                        "name": "triage_hardfault",
                        "description": "Step-by-step Cortex-M HardFault diagnosis using hil_diagnose and ELF symbolization.",
                        "arguments": [
                            {"name": "axf_path", "description": "Optional path to .axf/.elf firmware", "required": false},
                            {"name": "port_name", "description": "Optional serial port for recent log tail", "required": false}
                        ]
                    },
                    {
                        "name": "flash_and_verify",
                        "description": "Inspect firmware image, flash target, verify Flash readback, and verify serial boot banner.",
                        "arguments": [
                            {"name": "file_path", "description": "Path to .bin/.hex/.elf firmware", "required": true},
                            {"name": "port_name", "description": "Optional serial port to check boot log", "required": false}
                        ]
                    },
                    {
                        "name": "serial_command_test",
                        "description": "Send a command over serial and assert expected response with hil_serial(action='send_and_expect').",
                        "arguments": [
                            {"name": "port_name", "description": "Serial port name", "required": true},
                            {"name": "command", "description": "Command string to send", "required": true},
                            {"name": "expect", "description": "Expected response substring", "required": true}
                        ]
                    },
                    {
                        "name": "inspect_peripheral_svd",
                        "description": "Safely inspect MCU peripheral registers via CMSIS-SVD (avoiding write-only and read-to-clear side effects).",
                        "arguments": [
                            {"name": "device_name", "description": "Target device name e.g. ING91800", "required": true},
                            {"name": "peripheral_name", "description": "Peripheral name e.g. UART0 or GPIO0", "required": true}
                        ]
                    },
                    {
                        "name": "live_watch_var_debug",
                        "description": "Zero-protocol live variable inspection via ELF symbol resolution and SWD memory reads.",
                        "arguments": [
                            {"name": "elf_path", "description": "Path to .elf/.axf firmware with symbols", "required": true},
                            {"name": "symbol_filter", "description": "Optional symbol keyword filter", "required": false}
                        ]
                    }
                ]
            })),
            "prompts/get" => {
                let pname = params["name"].as_str().unwrap_or("");
                let pargs = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let prompt_text = match pname {
                    "triage_hardfault" | "hardfault-triage" => {
                        let axf = pargs["axf_path"]
                            .as_str()
                            .or_else(|| pargs["elf_path"].as_str())
                            .unwrap_or("<path/to/firmware.axf>");
                        let port = pargs["port_name"].as_str().unwrap_or("<optional COM port>");
                        format!(
                            "Diagnose the target MCU crash:\n\
                             1. Call `hil_diagnose(axf_path='{axf}', port_name='{port}', allow_halt=true)`.\n\
                             2. Inspect CFSR/HFSR/BFAR/MMFAR, stacked PC/LR, and symbolized frames.\n\
                             3. If needed, call `hil_probe(action='backtrace', axf_path='{axf}')` or `batch_read_mem` around SP/BFAR."
                        )
                    }
                    "flash_and_verify" | "flash-and-verify" => {
                        let fp = pargs["file_path"].as_str().unwrap_or("<firmware.bin>");
                        let port = pargs["port_name"].as_str().unwrap_or("<optional COM port>");
                        format!(
                            "Flash and verify `{fp}`:\n\
                             1. Call `hil_flash(action='inspect', file_path='{fp}')`.\n\
                             2. Call `hil_flash(action='flash_and_verify', file_path='{fp}', after_flash='reset')`.\n\
                             3. Verify boot log on `{port}` via `hil_serial(action='send_and_expect')`."
                        )
                    }
                    "serial_command_test" | "uart-bringup-check" => {
                        let port = pargs["port_name"].as_str().unwrap_or("COM3");
                        let cmd = pargs["command"].as_str().unwrap_or("AT+VER");
                        let exp = pargs["expect"].as_str().unwrap_or("OK");
                        format!(
                            "Run an atomic serial command check on `{port}`:\n\
                             Call `hil_serial(action='send_and_expect', port_name='{port}', data='{cmd}', append_crlf=true, expect='{exp}', timeout_ms=2000)`."
                        )
                    }
                    "inspect_peripheral_svd" => {
                        let dev = pargs["device_name"].as_str().unwrap_or("ING91800");
                        let periph = pargs["peripheral_name"].as_str().unwrap_or("UART0");
                        format!(
                            "Safely inspect `{periph}` on `{dev}`:\n\
                             1. Call `hil_svd(action='registers', device_name='{dev}', peripheral_name='{periph}')`.\n\
                             2. Skip write-only (`WO`) and read-to-clear (`readAction=clear`) registers from blind bulk reads.\n\
                             3. Read safe status/control registers via `hil_svd(action='read_all', addresses=[...])` and decode active bitfields."
                        )
                    }
                    "live_watch_var_debug" => {
                        let elf = pargs["elf_path"].as_str().unwrap_or("<firmware.elf>");
                        let kw = pargs["symbol_filter"].as_str().unwrap_or("");
                        format!(
                            "Inspect live MCU variables from `{elf}` without modifying firmware:\n\
                             1. Call `hil_analyze(action='symbols', elf_path='{elf}', filter_keyword='{kw}')` to locate SRAM addresses.\n\
                             2. Read values atomically via `hil_probe(action='read_vars', elf_path='{elf}', symbols=[...])`.\n\
                             3. For high-rate sampling, use `hil_stream(action='start_jscope', ...)` and stop before exclusive SWD operations."
                        )
                    }
                    _ => return Err(format!("INVALID_PARAMS: Unknown MCP prompt: {pname}")),
                };
                Ok(json!({
                    "description": format!("Workflow prompt for {pname}"),
                    "messages": [{"role": "user", "content": {"type": "text", "text": prompt_text}}]
                }))
            }
            "shutdown" | "exit" => Ok(json!("ok")),
            "tools/list" | "list_tools" => {
                let filename = if mcp_profile == "full" {
                    "mcp-tools.json"
                } else {
                    "mcp-tools-compact.json"
                };
                if let Ok(override_dir) = std::env::var("AI_HIL_MCP_CATALOG_DIR") {
                    let p = PathBuf::from(override_dir).join(filename);
                    if p.is_file() {
                        return serde_json::from_slice(&std::fs::read(p).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string());
                    }
                }
                if mcp_profile == "full" {
                    serde_json::from_str(EMBEDDED_FULL_TOOLS_JSON).map_err(|e| e.to_string())
                } else {
                    serde_json::from_str(EMBEDDED_COMPACT_TOOLS_JSON).map_err(|e| e.to_string())
                }
            }
            "tools/call" | "call_tool" => {
                let name = params["name"].as_str().unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let max_chars = args.get("max_chars").and_then(|v| v.as_u64()).map(|v| v as usize);
                Ok(match dispatch(&jobs, &bridge, name, &args) {
                    Ok(value) => {
                        let is_error = matches!(
                            value.get("status").and_then(|v| v.as_str()),
                            Some("error" | "resource_busy")
                        );
                        let text = apply_native_token_budget(value, max_chars);
                        json!({"content":[{"type":"text","text":text}],"isError":is_error})
                    }
                    Err(error) => {
                        let hint = if error.contains("occupied") || error.contains("busy") {
                            "Check desktop UI control mode (MCP 共享) or stop active RTT/JScope streams."
                        } else if error.contains("probe") || error.contains("No debug probe") {
                            "Run `hil_probe(action='list')` to verify connected probes and explicit `probe_id`."
                        } else if error.contains("Serial") || error.contains("port") {
                            "Run `hil_serial(action='list')` or `hil_serial(action='ui_state')` to inspect active serial ports."
                        } else {
                            "Verify parameters and hardware connection before retrying."
                        };
                        let err_payload = serde_json::to_string(&json!({
                            "status": "error",
                            "tool": name,
                            "error": error,
                            "hint": hint
                        }))
                        .unwrap_or(error);
                        json!({"content":[{"type":"text","text":err_payload}],"isError":true})
                    }
                })
            }
            _ => dispatch(&jobs, &bridge, method, &params),
        })();
        let response = match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(message) => {
                let (code, clean_msg) = if let Some(rest) = message.strip_prefix("INVALID_PARAMS: ") {
                    (-32602, rest.to_string())
                } else if message.contains("Unknown MCP tool") || message.contains("Method not found") {
                    (-32601, message)
                } else {
                    (-32603, message)
                };
                json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":clean_msg}})
            }
        };
        writeln!(stdout, "{response}").map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
        if method == "shutdown" || method == "exit" {
            break;
        }
    }
    hil_runtime::native_stream::stop_all_streams();
    hil_runtime::native_probe::global().release();
    hil_runtime::serial_api::close_all();
    Ok(())
}
