//! Pure-Rust SWD Real-Time Streams (`hil_stream`: SEGGER RTT + J-Scope sampling) with ZERO Python!

use crate::native_probe::{
    self, decode_scalar_value, parse_u32_arg, probe_id_from_args, swd_khz_from_args,
    var_type_byte_len,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RTT_MAGIC: &[u8; 16] = b"SEGGER RTT\0\0\0\0\0\0";
const MAX_RTT_BUF: usize = 256 * 1024;
const MAX_JSCOPE_SAMPLES: usize = 8192;

#[derive(Clone, Debug)]
struct RttBlock {
    cb_addr: u32,
    max_up: u32,
    max_down: u32,
    up_buf_addr: u32,
    up_buf_size: u32,
    down_buf_addr: u32,
    down_buf_size: u32,
    down_cb_offset: u32,
}

struct RttSession {
    block: RttBlock,
    swd_khz: u32,
    probe_id: Option<String>,
    stop_flag: Arc<AtomicBool>,
    rx_buf: Arc<Mutex<VecDeque<u8>>>,
}

#[derive(Clone)]
struct JScopeVar {
    name: String,
    address: u32,
    var_type: String,
}

struct JScopeSession {
    vars: Vec<JScopeVar>,
    interval_ms: u64,
    stop_flag: Arc<AtomicBool>,
    samples: Arc<Mutex<VecDeque<Value>>>,
}

struct StreamManager {
    rtt: Mutex<Option<RttSession>>,
    jscope: Mutex<Option<JScopeSession>>,
}

static STREAMS: OnceLock<StreamManager> = OnceLock::new();

fn mgr() -> &'static StreamManager {
    STREAMS.get_or_init(|| StreamManager {
        rtt: Mutex::new(None),
        jscope: Mutex::new(None),
    })
}

pub fn stop_all_streams() {
    let m = mgr();
    if let Some(rtt) = m.rtt.lock().unwrap_or_else(|e| e.into_inner()).take() {
        rtt.stop_flag.store(true, Ordering::Release);
    }
    if let Some(js) = m.jscope.lock().unwrap_or_else(|e| e.into_inner()).take() {
        js.stop_flag.store(true, Ordering::Release);
    }
}

pub fn has_active_stream() -> bool {
    let m = mgr();
    m.rtt.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || m.jscope.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn read_rtt_block_at(
    cb_addr: u32,
    swd_khz: u32,
    probe_id: Option<&str>,
) -> Result<RttBlock, String> {
    let hdr = native_probe::global().read_bytes(cb_addr, 48, swd_khz, probe_id)?;
    if &hdr[..16] != RTT_MAGIC {
        return Err(format!("No SEGGER RTT magic at 0x{cb_addr:08X}"));
    }
    let max_up = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
    let max_down = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
    if max_up == 0 || max_up > 32 || max_down > 32 {
        return Err(format!("Invalid RTT channel counts up={max_up}, down={max_down}"));
    }
    let up_buf_addr = u32::from_le_bytes(hdr[28..32].try_into().unwrap());
    let up_buf_size = u32::from_le_bytes(hdr[32..36].try_into().unwrap());
    let down_cb_offset = 24u32.saturating_add(max_up.saturating_mul(24));
    let (down_buf_addr, down_buf_size) = if max_down > 0 {
        let d = native_probe::global().read_bytes(
            cb_addr.wrapping_add(down_cb_offset),
            24,
            swd_khz,
            probe_id,
        )?;
        (
            u32::from_le_bytes(d[4..8].try_into().unwrap()),
            u32::from_le_bytes(d[8..12].try_into().unwrap()),
        )
    } else {
        (0, 0)
    };
    Ok(RttBlock {
        cb_addr,
        max_up,
        max_down,
        up_buf_addr,
        up_buf_size,
        down_buf_addr,
        down_buf_size,
        down_cb_offset,
    })
}

fn discover_rtt_block(
    explicit_addr: Option<u32>,
    ram_start: u32,
    ram_size: u32,
    swd_khz: u32,
    probe_id: Option<&str>,
) -> Result<RttBlock, String> {
    if let Some(addr) = explicit_addr {
        return read_rtt_block_at(addr, swd_khz, probe_id);
    }
    let eng = native_probe::global();
    let step = 4096usize;
    let total = (ram_size as usize).clamp(4096, 512 * 1024);
    let mut off = 0usize;
    while off < total {
        let len = (total - off).min(step + 16);
        let addr = ram_start.wrapping_add(off as u32);
        if let Ok(buf) = eng.read_bytes(addr, len, swd_khz, probe_id) {
            if let Some(pos) = buf.windows(16).position(|w| w == RTT_MAGIC) {
                let found = addr.wrapping_add(pos as u32);
                if let Ok(blk) = read_rtt_block_at(found, swd_khz, probe_id) {
                    return Ok(blk);
                }
            }
        }
        off += step;
    }
    Err(format!(
        "SEGGER RTT control block not found in 0x{ram_start:08X}..0x{:08X}",
        ram_start.wrapping_add(total as u32)
    ))
}

fn poll_rtt_once(block: &RttBlock, swd_khz: u32, probe_id: Option<&str>) -> Result<Vec<u8>, String> {
    if block.up_buf_size == 0 || block.up_buf_addr == 0 {
        return Ok(Vec::new());
    }
    let eng = native_probe::global();
    let ptrs = eng.read_bytes(block.cb_addr.wrapping_add(36), 8, swd_khz, probe_id)?;
    let wr_off = u32::from_le_bytes(ptrs[0..4].try_into().unwrap()) as usize;
    let rd_off = u32::from_le_bytes(ptrs[4..8].try_into().unwrap()) as usize;
    let sz = block.up_buf_size as usize;
    if wr_off >= sz || rd_off >= sz || wr_off == rd_off {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    if wr_off > rd_off {
        let len = (wr_off - rd_off).min(4096);
        let chunk = eng.read_bytes(block.up_buf_addr.wrapping_add(rd_off as u32), len, swd_khz, probe_id)?;
        out.extend_from_slice(&chunk);
        let next_rd = (rd_off + len) % sz;
        eng.write_u32(block.cb_addr.wrapping_add(40), next_rd as u32, swd_khz, probe_id)?;
    } else {
        let first = (sz - rd_off).min(4096);
        let chunk1 = eng.read_bytes(block.up_buf_addr.wrapping_add(rd_off as u32), first, swd_khz, probe_id)?;
        out.extend_from_slice(&chunk1);
        let mut next_rd = (rd_off + first) % sz;
        if next_rd == 0 && wr_off > 0 && out.len() < 4096 {
            let second = wr_off.min(4096 - out.len());
            let chunk2 = eng.read_bytes(block.up_buf_addr, second, swd_khz, probe_id)?;
            out.extend_from_slice(&chunk2);
            next_rd = second % sz;
        }
        eng.write_u32(block.cb_addr.wrapping_add(40), next_rd as u32, swd_khz, probe_id)?;
    }
    Ok(out)
}

fn write_rtt_down(
    block: &RttBlock,
    data: &[u8],
    swd_khz: u32,
    probe_id: Option<&str>,
) -> Result<usize, String> {
    if block.down_buf_size < 2 || block.down_buf_addr == 0 {
        return Err("RTT Down channel 0 is not configured on target".into());
    }
    let eng = native_probe::global();
    let down_wr_addr = block.cb_addr.wrapping_add(block.down_cb_offset + 12);
    let ptrs = eng.read_bytes(down_wr_addr, 8, swd_khz, probe_id)?;
    let wr_off = u32::from_le_bytes(ptrs[0..4].try_into().unwrap()) as usize;
    let rd_off = u32::from_le_bytes(ptrs[4..8].try_into().unwrap()) as usize;
    let sz = block.down_buf_size as usize;
    if wr_off >= sz || rd_off >= sz {
        return Err("Invalid RTT Down ring pointers".into());
    }
    let free = if rd_off > wr_off {
        rd_off - wr_off - 1
    } else {
        sz - wr_off + rd_off - 1
    };
    let to_write = data.len().min(free).min(512);
    if to_write == 0 {
        return Err("RTT Down buffer full".into());
    }
    let first = to_write.min(sz - wr_off);
    eng.write_bytes(
        block.down_buf_addr.wrapping_add(wr_off as u32),
        &data[..first],
        swd_khz,
        probe_id,
    )?;
    if first < to_write {
        eng.write_bytes(block.down_buf_addr, &data[first..to_write], swd_khz, probe_id)?;
    }
    let next_wr = (wr_off + to_write) % sz;
    eng.write_u32(down_wr_addr, next_wr as u32, swd_khz, probe_id)?;
    Ok(to_write)
}

pub fn dispatch_compact_stream(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let swd_khz = swd_khz_from_args(args);
    let probe_id = probe_id_from_args(args).map(str::to_string);
    let m = mgr();

    match action.as_str() {
        "status" => {
            let rtt_g = m.rtt.lock().unwrap_or_else(|e| e.into_inner());
            let js_g = m.jscope.lock().unwrap_or_else(|e| e.into_inner());
            Ok(json!({
                "rtt_active": rtt_g.is_some(),
                "rtt_cb_address": rtt_g.as_ref().map(|r| format!("0x{:08X}", r.block.cb_addr)),
                "rtt_buffered_bytes": rtt_g.as_ref().map(|r| r.rx_buf.lock().unwrap().len()).unwrap_or(0),
                "jscope_active": js_g.is_some(),
                "jscope_variables": js_g.as_ref().map(|j| j.vars.len()).unwrap_or(0),
                "jscope_buffered_samples": js_g.as_ref().map(|j| j.samples.lock().unwrap().len()).unwrap_or(0),
                "backend": "probe-rs-native"
            }))
        }
        "start_rtt" => {
            let explicit = args.get("block_address").and_then(|v| parse_u32_arg(v).ok());
            let ram_start = args
                .get("ram_start")
                .and_then(|v| parse_u32_arg(v).ok())
                .unwrap_or(0x2000_0000);
            let ram_size = args
                .get("ram_size")
                .and_then(|v| parse_u32_arg(v).ok())
                .unwrap_or(64 * 1024);
            let block = discover_rtt_block(explicit, ram_start, ram_size, swd_khz, probe_id.as_deref())?;
            let stop_flag = Arc::new(AtomicBool::new(false));
            let rx_buf = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));

            let stop_bg = Arc::clone(&stop_flag);
            let rx_bg = Arc::clone(&rx_buf);
            let blk_bg = block.clone();
            let pid_bg = probe_id.clone();
            std::thread::Builder::new()
                .name("hil-native-rtt".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Acquire) {
                        if let Ok(chunk) = poll_rtt_once(&blk_bg, swd_khz, pid_bg.as_deref()) {
                            if !chunk.is_empty() {
                                let mut q = rx_bg.lock().unwrap_or_else(|e| e.into_inner());
                                for b in chunk {
                                    if q.len() >= MAX_RTT_BUF {
                                        q.pop_front();
                                    }
                                    q.push_back(b);
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(12));
                    }
                })
                .ok();

            let mut guard = m.rtt.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.take() {
                old.stop_flag.store(true, Ordering::Release);
            }
            *guard = Some(RttSession {
                block: block.clone(),
                swd_khz,
                probe_id,
                stop_flag,
                rx_buf,
            });
            Ok(json!({
                "status": "started",
                "cb_address": format!("0x{:08X}", block.cb_addr),
                "max_up": block.max_up,
                "max_down": block.max_down,
                "up_buf_size": block.up_buf_size,
                "down_buf_size": block.down_buf_size,
                "backend": "probe-rs-native"
            }))
        }
        "read_rtt" => {
            let max_bytes = args["max_bytes"].as_u64().unwrap_or(16_384).clamp(1, 256 * 1024) as usize;
            let clear = args["clear_buffer"].as_bool().unwrap_or(true);
            let guard = m.rtt.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .as_ref()
                .ok_or("RTT session is not active; call hil_stream(action='start_rtt') first")?;
            let mut q = sess.rx_buf.lock().unwrap_or_else(|e| e.into_inner());
            let take = q.len().min(max_bytes);
            let bytes: Vec<u8> = if clear {
                q.drain(..take).collect()
            } else {
                q.iter().take(take).copied().collect()
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Ok(json!({
                "status": "ok",
                "bytes_read": bytes.len(),
                "data": text,
                "remaining_bytes": q.len(),
                "backend": "probe-rs-native"
            }))
        }
        "send_rtt" => {
            let data = args["data"].as_str().unwrap_or("");
            let guard = m.rtt.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .as_ref()
                .ok_or("RTT session is not active; call hil_stream(action='start_rtt') first")?;
            let written = write_rtt_down(&sess.block, data.as_bytes(), sess.swd_khz, sess.probe_id.as_deref())?;
            Ok(json!({
                "status": "ok",
                "bytes_written": written,
                "backend": "probe-rs-native"
            }))
        }
        "rtt_send_and_expect" => {
            let data = args["data"].as_str().unwrap_or("");
            let expect = args["expect"].as_str().unwrap_or("");
            let is_regex = args["is_regex"].as_bool().unwrap_or(false);
            let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(2000).clamp(100, 30_000);
            let re = if !expect.is_empty() && is_regex {
                Some(regex::Regex::new(expect).map_err(|e| format!("Invalid regex: {e}"))?)
            } else {
                None
            };
            let rx_buf = {
                let guard = m.rtt.lock().unwrap_or_else(|e| e.into_inner());
                let sess = guard
                    .as_ref()
                    .ok_or("RTT session is not active; call hil_stream(action='start_rtt') first")?;
                sess.rx_buf.lock().unwrap_or_else(|e| e.into_inner()).clear();
                write_rtt_down(&sess.block, data.as_bytes(), sess.swd_khz, sess.probe_id.as_deref())?;
                Arc::clone(&sess.rx_buf)
            };
            let start = Instant::now();
            let deadline = start + Duration::from_millis(timeout_ms);
            let mut collected = String::new();
            let mut matched = false;
            while Instant::now() < deadline {
                let chunk: Vec<u8> = {
                    let mut q = rx_buf.lock().unwrap_or_else(|e| e.into_inner());
                    q.drain(..).collect()
                };
                if !chunk.is_empty() {
                    collected.push_str(&String::from_utf8_lossy(&chunk));
                    if !expect.is_empty() {
                        if let Some(r) = &re {
                            if r.is_match(&collected) {
                                matched = true;
                                break;
                            }
                        } else if collected.contains(expect) {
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
            Ok(json!({
                "matched": matched,
                "expect": expect,
                "elapsed_ms": (start.elapsed().as_secs_f64() * 1000.0).round(),
                "output": collected,
                "backend": "probe-rs-native"
            }))
        }
        "stop_rtt" => {
            if let Some(sess) = m.rtt.lock().unwrap_or_else(|e| e.into_inner()).take() {
                sess.stop_flag.store(true, Ordering::Release);
            }
            Ok(json!({ "status": "stopped", "backend": "probe-rs-native" }))
        }
        "start_jscope" => {
            let vars_raw = args["variables"]
                .as_array()
                .ok_or("`variables` array required for start_jscope")?;
            let mut vars = Vec::with_capacity(vars_raw.len());
            for item in vars_raw {
                let name = item["name"].as_str().unwrap_or("var").to_string();
                let addr = parse_u32_arg(&item["address"])?;
                let vt = item["var_type"]
                    .as_str()
                    .or(item["type"].as_str())
                    .unwrap_or("u32")
                    .to_string();
                let _ = var_type_byte_len(&vt)?;
                vars.push(JScopeVar {
                    name,
                    address: addr,
                    var_type: vt,
                });
            }
            let interval_ms = args["interval_ms"]
                .as_u64()
                .or_else(|| args["interval_us"].as_u64().map(|u| (u / 1000).max(1)))
                .unwrap_or(20)
                .clamp(5, 5000);
            let stop_flag = Arc::new(AtomicBool::new(false));
            let samples = Arc::new(Mutex::new(VecDeque::with_capacity(512)));

            let stop_bg = Arc::clone(&stop_flag);
            let samp_bg = Arc::clone(&samples);
            let vars_bg = vars.clone();
            let pid_bg = probe_id.clone();
            std::thread::Builder::new()
                .name("hil-native-jscope".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Acquire) {
                        let ts_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        let mut row = serde_json::Map::new();
                        row.insert("timestamp_ms".into(), json!(ts_ms));
                        let mut ok_any = false;
                        for v in &vars_bg {
                            if let Ok(len) = var_type_byte_len(&v.var_type) {
                                if let Ok(raw) = native_probe::global().read_bytes(
                                    v.address,
                                    len,
                                    swd_khz,
                                    pid_bg.as_deref(),
                                ) {
                                    if let Ok(decoded) = decode_scalar_value(&raw, &v.var_type) {
                                        row.insert(v.name.clone(), decoded);
                                        ok_any = true;
                                    }
                                }
                            }
                        }
                        if ok_any {
                            let mut q = samp_bg.lock().unwrap_or_else(|e| e.into_inner());
                            if q.len() >= MAX_JSCOPE_SAMPLES {
                                q.pop_front();
                            }
                            q.push_back(Value::Object(row));
                        }
                        std::thread::sleep(Duration::from_millis(interval_ms));
                    }
                })
                .ok();

            let mut guard = m.jscope.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.take() {
                old.stop_flag.store(true, Ordering::Release);
            }
            *guard = Some(JScopeSession {
                vars: vars.clone(),
                interval_ms,
                stop_flag,
                samples,
            });
            Ok(json!({
                "status": "started",
                "variable_count": vars.len(),
                "interval_ms": interval_ms,
                "backend": "probe-rs-native"
            }))
        }
        "read_jscope" => {
            let max_samples = args["max_samples"].as_u64().unwrap_or(200).clamp(1, 2000) as usize;
            let clear = args["clear"].as_bool().unwrap_or(false);
            let guard = m.jscope.lock().unwrap_or_else(|e| e.into_inner());
            let sess = guard
                .as_ref()
                .ok_or("JScope sampling is not active; call hil_stream(action='start_jscope') first")?;
            let mut q = sess.samples.lock().unwrap_or_else(|e| e.into_inner());
            let items: Vec<Value> = if clear {
                let skip = q.len().saturating_sub(max_samples);
                q.drain(..skip);
                q.drain(..).collect()
            } else {
                let skip = q.len().saturating_sub(max_samples);
                q.iter().skip(skip).cloned().collect()
            };
            Ok(json!({
                "status": "ok",
                "count": items.len(),
                "interval_ms": sess.interval_ms,
                "samples": items,
                "backend": "probe-rs-native"
            }))
        }
        "stop_jscope" => {
            if let Some(sess) = m.jscope.lock().unwrap_or_else(|e| e.into_inner()).take() {
                sess.stop_flag.store(true, Ordering::Release);
            }
            Ok(json!({ "status": "stopped", "backend": "probe-rs-native" }))
        }
        other => Err(format!("Unknown hil_stream action: {other}")),
    }
}

pub fn dispatch_legacy_stream(method: &str, args: &Value) -> Result<Value, String> {
    let mut mapped = args.as_object().cloned().unwrap_or_default();
    let action = match method {
        "start_rtt" => "start_rtt",
        "stop_rtt" => "stop_rtt",
        "read_rtt" => "read_rtt",
        "send_rtt" => "send_rtt",
        "start_jscope_sampling" => "start_jscope",
        "stop_jscope_sampling" => "stop_jscope",
        _ => return Err(format!("Unsupported legacy stream method: {method}")),
    };
    mapped.insert("action".into(), json!(action));
    dispatch_compact_stream(&Value::Object(mapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_status_works_with_zero_python() {
        let st = dispatch_compact_stream(&json!({"action": "status"})).unwrap();
        assert_eq!(st["rtt_active"], false);
        assert_eq!(st["jscope_active"], false);
        assert_eq!(st["backend"], "probe-rs-native");
    }
}
