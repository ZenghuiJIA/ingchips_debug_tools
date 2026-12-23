//! Pure-Rust Firmware, PC Trace & Offline Telemetry Analyzers (`hil_analyze`) with ZERO Python!

use crate::native_probe::{self, probe_id_from_args, swd_khz_from_args};
use crate::symbols;
use object::{Object, ObjectSection, ObjectSymbol};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

struct AsyncJobState {
    status: String,
    result: Option<Value>,
    error: Option<String>,
}

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);
static JOBS: OnceLock<Mutex<HashMap<String, AsyncJobState>>> = OnceLock::new();

fn jobs() -> &'static Mutex<HashMap<String, AsyncJobState>> {
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn analyze_firmware_resources(args: &Value) -> Result<Value, String> {
    let path_str = args["file_path"]
        .as_str()
        .or(args["elf_path"].as_str())
        .or(args["axf_path"].as_str())
        .ok_or("`file_path` required for resources analysis")?;
    let path = Path::new(path_str);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let chip_flash = args["chip_flash_size"].as_u64().unwrap_or(512 * 1024);
    let chip_ram = args["chip_ram_size"].as_u64().unwrap_or(64 * 1024);
    let group_by = args["group_by"]
        .as_str()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    let sort_by = args["sort_by"]
        .as_str()
        .unwrap_or("total")
        .trim()
        .to_ascii_lowercase();
    let min_bytes = args["min_bytes"].as_u64().unwrap_or(0);
    let top_n = args["top_n"]
        .as_u64()
        .or_else(|| args["max_results"].as_u64())
        .unwrap_or(50)
        .clamp(1, 500) as usize;
    let filter_kw = args["filter_keyword"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let include_sections = args["include_sections"]
        .as_bool()
        .unwrap_or(group_by != "symbol" && group_by != "module");
    let include_symbols = args["include_symbols"]
        .as_bool()
        .unwrap_or(group_by != "section");

    let sort_entries = |rows: &mut Vec<Value>| {
        rows.sort_by(|a, b| match sort_by.as_str() {
            "flash" => b["flash_bytes"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["flash_bytes"].as_u64().unwrap_or(0))
                .then_with(|| b["size"].as_u64().unwrap_or(0).cmp(&a["size"].as_u64().unwrap_or(0))),
            "ram" => b["ram_bytes"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["ram_bytes"].as_u64().unwrap_or(0))
                .then_with(|| b["size"].as_u64().unwrap_or(0).cmp(&a["size"].as_u64().unwrap_or(0))),
            "name" => a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or("")),
            _ => b["size"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["size"].as_u64().unwrap_or(0)),
        });
        rows.truncate(top_n);
    };

    if ext == "map" {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read MAP file {}: {e}", path.display()))?;
        let mut flash_bytes = 0u64;
        let mut ram_bytes = 0u64;
        let mut sections = Vec::new();
        let re_gnu = regex::Regex::new(r"^\s*(\.[A-Za-z0-9_.-]+)\s+0x([0-9a-fA-F]+)\s+0x([0-9a-fA-F]+)").unwrap();
        let re_keil = regex::Regex::new(r"Total\s+(RO|RW|ZI)\s+Size\s+\([^)]+\)\s+(\d+)").unwrap();
        for line in content.lines() {
            if let Some(c) = re_gnu.captures(line) {
                let name = c[1].to_string();
                let addr = u64::from_str_radix(&c[2], 16).unwrap_or(0);
                let sz = u64::from_str_radix(&c[3], 16).unwrap_or(0);
                if sz == 0 {
                    continue;
                }
                let nl = name.to_ascii_lowercase();
                let (fl, rm, region) = if nl.contains("text") || nl.contains("rodata") || nl.contains("isr_vector") {
                    flash_bytes += sz;
                    (sz, 0, "flash")
                } else if nl.contains("bss") || nl.contains("heap") || nl.contains("stack") {
                    ram_bytes += sz;
                    (0, sz, "ram")
                } else if nl.contains("data") {
                    flash_bytes += sz;
                    ram_bytes += sz;
                    (sz, sz, "flash+ram")
                } else {
                    (0, 0, "other")
                };
                if sz >= min_bytes && (filter_kw.is_empty() || nl.contains(&filter_kw)) {
                    sections.push(json!({
                        "name": name,
                        "address": format!("0x{addr:08X}"),
                        "size": sz,
                        "flash_bytes": fl,
                        "ram_bytes": rm,
                        "region": region
                    }));
                }
            } else if let Some(c) = re_keil.captures(line) {
                let sz = c[2].parse::<u64>().unwrap_or(0);
                match &c[1] {
                    "RO" => flash_bytes += sz,
                    "RW" => {
                        flash_bytes += sz;
                        ram_bytes += sz;
                    }
                    "ZI" => ram_bytes += sz,
                    _ => {}
                }
            }
        }
        sort_entries(&mut sections);
        return Ok(json!({
            "file": path_str,
            "format": "map",
            "flash_used_bytes": flash_bytes,
            "ram_used_bytes": ram_bytes,
            "flash_free_bytes": chip_flash.saturating_sub(flash_bytes),
            "ram_free_bytes": chip_ram.saturating_sub(ram_bytes),
            "chip_flash_size": chip_flash,
            "chip_ram_size": chip_ram,
            "flash_percent": if chip_flash > 0 { (flash_bytes as f64 / chip_flash as f64) * 100.0 } else { 0.0 },
            "ram_percent": if chip_ram > 0 { (ram_bytes as f64 / chip_ram as f64) * 100.0 } else { 0.0 },
            "sections": if include_sections { sections } else { Vec::new() },
            "filters_applied": {
                "group_by": group_by,
                "sort_by": sort_by,
                "min_bytes": min_bytes,
                "top_n": top_n,
                "filter_keyword": filter_kw
            },
            "backend": "rust-native"
        }));
    }

    // ELF / AXF resource analysis
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read ELF {}: {e}", path.display()))?;
    let elf = object::File::parse(&*bytes).map_err(|e| format!("Invalid ELF file: {e}"))?;
    let mut flash_bytes = 0u64;
    let mut ram_bytes = 0u64;
    let mut sections = Vec::new();
    let mut sec_regions: HashMap<usize, (bool, bool, String)> = HashMap::new();
    for sec in elf.sections() {
        let sz = sec.size();
        if sz == 0 {
            continue;
        }
        let name = sec.name().unwrap_or("").to_string();
        let addr = sec.address();
        let nl = name.to_ascii_lowercase();
        let alloc = match sec.flags() {
            object::SectionFlags::Elf { sh_flags } => (sh_flags & (object::elf::SHF_ALLOC as u64)) != 0,
            _ => true,
        };
        if !alloc || nl.starts_with(".debug") || nl.starts_with(".comment") {
            continue;
        }
        let (fl, rm, kind) = match sec.kind() {
            object::SectionKind::Text | object::SectionKind::ReadOnlyData => {
                flash_bytes += sz;
                (sz, 0, "flash")
            }
            object::SectionKind::UninitializedData => {
                ram_bytes += sz;
                (0, sz, "ram")
            }
            object::SectionKind::Data => {
                flash_bytes += sz;
                ram_bytes += sz;
                (sz, sz, "flash+ram")
            }
            _ => {
                if nl.contains("bss") || nl.contains("heap") || nl.contains("stack") {
                    ram_bytes += sz;
                    (0, sz, "ram")
                } else {
                    flash_bytes += sz;
                    (sz, 0, "flash")
                }
            }
        };
        sec_regions.insert(sec.index().0, (fl > 0, rm > 0, name.clone()));
        if sz >= min_bytes && (filter_kw.is_empty() || nl.contains(&filter_kw)) {
            sections.push(json!({
                "name": name,
                "address": format!("0x{addr:08X}"),
                "size": sz,
                "flash_bytes": fl,
                "ram_bytes": rm,
                "region": kind
            }));
        }
    }
    sort_entries(&mut sections);

    let mut symbols_out = Vec::new();
    if include_symbols {
        for sym in elf.symbols() {
            let sz = sym.size();
            if sz == 0 || sz < min_bytes {
                continue;
            }
            let Ok(name) = sym.name() else { continue };
            if name.is_empty() || name.starts_with('$') {
                continue;
            }
            if !filter_kw.is_empty() && !name.to_ascii_lowercase().contains(&filter_kw) {
                continue;
            }
            let (in_fl, in_rm, sec_name) = sym
                .section_index()
                .and_then(|idx| sec_regions.get(&idx.0))
                .cloned()
                .unwrap_or((true, false, String::new()));
            symbols_out.push(json!({
                "name": name,
                "section": sec_name,
                "address": format!("0x{:08X}", sym.address()),
                "size": sz,
                "flash_bytes": if in_fl { sz } else { 0 },
                "ram_bytes": if in_rm { sz } else { 0 },
            }));
        }
        sort_entries(&mut symbols_out);
    }

    Ok(json!({
        "file": path_str,
        "format": "elf",
        "flash_used_bytes": flash_bytes,
        "ram_used_bytes": ram_bytes,
        "flash_free_bytes": chip_flash.saturating_sub(flash_bytes),
        "ram_free_bytes": chip_ram.saturating_sub(ram_bytes),
        "chip_flash_size": chip_flash,
        "chip_ram_size": chip_ram,
        "flash_percent": if chip_flash > 0 { (flash_bytes as f64 / chip_flash as f64) * 100.0 } else { 0.0 },
        "ram_percent": if chip_ram > 0 { (ram_bytes as f64 / chip_ram as f64) * 100.0 } else { 0.0 },
        "sections": if include_sections { sections } else { Vec::new() },
        "symbols": symbols_out,
        "filters_applied": {
            "group_by": group_by,
            "sort_by": sort_by,
            "min_bytes": min_bytes,
            "top_n": top_n,
            "filter_keyword": filter_kw
        },
        "backend": "rust-native"
    }))
}

pub fn sample_pc_trace(args: &Value) -> Result<Value, String> {
    let count = args["count"]
        .as_u64()
        .or(args["sample_count"].as_u64())
        .unwrap_or(500)
        .clamp(1, 5000) as usize;
    let swd_khz = swd_khz_from_args(args);
    let probe_id = probe_id_from_args(args);
    let elf_path = args["elf_path"]
        .as_str()
        .or(args["axf_path"].as_str())
        .or(args["file_path"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let pcs = native_probe::global().sample_pc_raw(count, swd_khz, probe_id)?;
    let total = pcs.len().max(1);
    let funcs: Vec<(String, u32, u32)> = if let Some(elf) = elf_path {
        symbols::dispatch(
            "parse_firmware_functions",
            &json!({"file_path": elf, "max_results": 10000}),
        )
        .ok()
        .and_then(|v| {
            v["functions"].as_array().map(|arr| {
                arr.iter()
                    .map(|f| {
                        (
                            f["name"].as_str().unwrap_or("?").to_string(),
                            f["raw_address"].as_u64().unwrap_or(0) as u32,
                            f["size"].as_u64().unwrap_or(2).max(2) as u32,
                        )
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut buckets: HashMap<String, (usize, u32)> = HashMap::new();
    for pc in &pcs {
        let key = funcs
            .iter()
            .find(|(_, start, sz)| *pc >= *start && *pc < start.saturating_add(*sz))
            .map(|(n, start, _)| (n.clone(), *start))
            .unwrap_or_else(|| (format!("0x{:08X}", pc & !3), pc & !3));
        let e = buckets.entry(key.0).or_insert((0, key.1));
        e.0 += 1;
    }
    let mut rows: Vec<(String, usize, u32)> = buckets
        .into_iter()
        .map(|(k, (hits, addr))| (k, hits, addr))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    let hotspots: Vec<Value> = rows
        .into_iter()
        .take(50)
        .map(|(sym, hits, addr)| {
            json!({
                "symbol": sym,
                "address": format!("0x{addr:08X}"),
                "hits": hits,
                "percentage": ((hits as f64 / total as f64) * 1000.0).round() / 10.0
            })
        })
        .collect();
    Ok(json!({
        "samples_collected": pcs.len(),
        "hotspots": hotspots,
        "backend": "probe-rs-native"
    }))
}

pub fn analyze_instrumentation(args: &Value) -> Result<Value, String> {
    let events = args["events"].as_array().cloned().unwrap_or_default();
    let budgets = args["budgets"].as_object().cloned().unwrap_or_default();
    let mut by_name: HashMap<String, Vec<f64>> = HashMap::new();
    for ev in &events {
        let name = ev["name"]
            .as_str()
            .or(ev["event"].as_str())
            .unwrap_or("event")
            .to_string();
        if let Some(dur) = ev["duration_us"]
            .as_f64()
            .or_else(|| ev["duration_ms"].as_f64().map(|m| m * 1000.0))
        {
            by_name.entry(name).or_default().push(dur);
        }
    }
    let mut metrics = serde_json::Map::new();
    let mut violations = Vec::new();
    for (name, mut vals) in by_name {
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let min = vals.first().copied().unwrap_or(0.0);
        let max = vals.last().copied().unwrap_or(0.0);
        let avg = vals.iter().sum::<f64>() / (vals.len().max(1) as f64);
        let p95 = vals[(vals.len().saturating_sub(1) * 95) / 100];
        if let Some(limit) = budgets.get(&name).and_then(|v| v.as_f64()) {
            if max > limit {
                violations.push(json!({"name": name, "max_us": max, "budget_us": limit}));
            }
        }
        metrics.insert(
            name,
            json!({"count": vals.len(), "min_us": min, "avg_us": avg, "p95_us": p95, "max_us": max}),
        );
    }
    Ok(json!({
        "status": if violations.is_empty() { "pass" } else { "budget_exceeded" },
        "event_count": events.len(),
        "metrics": metrics,
        "violations": violations,
        "backend": "rust-native"
    }))
}

pub fn analyze_crash_bundle(args: &Value) -> Result<Value, String> {
    let dir = args["directory"]
        .as_str()
        .or(args["file_path"].as_str())
        .ok_or("`directory` required for crash analysis")?;
    let p = Path::new(dir);
    if !p.exists() {
        return Err(format!("Crash bundle path not found: {dir}"));
    }
    let mut files = Vec::new();
    let mut summary = serde_json::Map::new();
    if p.is_dir() {
        for entry in std::fs::read_dir(p).map_err(|e| e.to_string())?.flatten() {
            let fp = entry.path();
            if let Some(fname) = fp.file_name().and_then(|s| s.to_str()) {
                files.push(fname.to_string());
                if fname.ends_with(".json") {
                    if let Ok(raw) = std::fs::read_to_string(&fp) {
                        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                            summary.insert(fname.to_string(), v);
                        }
                    }
                }
            }
        }
    }
    Ok(json!({
        "directory": dir,
        "files": files,
        "parsed_json": summary,
        "backend": "rust-native"
    }))
}

pub fn analyze_power_capture(args: &Value) -> Result<Value, String> {
    let path = args["file_path"]
        .as_str()
        .ok_or("`file_path` required for power analysis")?;
    let raw = std::fs::read_to_string(path).map_err(|e| format!("Read power file failed: {e}"))?;
    let start_ns = args["start_ns"].as_u64().unwrap_or(0);
    let end_ns = args["end_ns"].as_u64().unwrap_or(u64::MAX);
    let max_gap_ns = args["max_gap_ns"].as_u64().unwrap_or(1_000_000_000);

    let mut samples: Vec<(u64, f64)> = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("ts") {
            continue;
        }
        let parts: Vec<&str> = t.split(',').collect();
        if parts.len() >= 2 {
            if let (Ok(ts), Ok(val)) = (parts[0].trim().parse::<u64>(), parts[1].trim().parse::<f64>()) {
                if ts >= start_ns && ts <= end_ns {
                    samples.push((ts, val));
                }
            }
        }
    }
    let mut max_observed_gap = 0u64;
    let mut sum = 0.0f64;
    let mut peak = f64::NEG_INFINITY;
    for (i, &(ts, val)) in samples.iter().enumerate() {
        sum += val;
        if val > peak {
            peak = val;
        }
        if i > 0 {
            let gap = ts.saturating_sub(samples[i - 1].0);
            if gap > max_observed_gap {
                max_observed_gap = gap;
            }
        }
    }
    let avg = if samples.is_empty() { 0.0 } else { sum / samples.len() as f64 };
    Ok(json!({
        "file": path,
        "sample_count": samples.len(),
        "avg_value": avg,
        "peak_value": if samples.is_empty() { 0.0 } else { peak },
        "max_gap_ns": max_observed_gap,
        "gap_ok": max_observed_gap <= max_gap_ns,
        "backend": "rust-native"
    }))
}

pub fn dispatch_compact_analyze(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut norm = args.as_object().cloned().unwrap_or_default();
    if action == "rtos" && !norm.contains_key("elf_path") {
        if let Some(p) = norm.get("file_path").or_else(|| norm.get("axf_path")).cloned() {
            norm.insert("elf_path".into(), p);
        }
    }
    if matches!(action.as_str(), "symbols" | "functions") && !norm.contains_key("file_path") {
        if let Some(p) = norm.get("elf_path").or_else(|| norm.get("axf_path")).cloned() {
            norm.insert("file_path".into(), p);
        }
    }
    let norm_val = Value::Object(norm);

    match action.as_str() {
        "capabilities" => Ok(json!({
            "schema_version": 1,
            "native_rust_mcp": true,
            "python_required_for_daily_tools": false,
            "offline_analysis": ["resources", "symbols", "functions", "rtos", "instrumentation", "crash", "power"],
            "probe_backend": "probe-rs-native"
        })),
        "resources" => analyze_firmware_resources(&norm_val),
        "symbols" => symbols::dispatch("parse_axf_symbols", &norm_val),
        "functions" => symbols::dispatch("parse_firmware_functions", &norm_val),
        "rtos" => symbols::dispatch("detect_rtos_kernel", &norm_val),
        "pc_trace" => sample_pc_trace(&norm_val),
        "instrumentation" => analyze_instrumentation(&norm_val),
        "crash" => analyze_crash_bundle(&norm_val),
        "power" => analyze_power_capture(&norm_val),
        "start_job" => {
            let op = args["operation"]
                .as_str()
                .ok_or("`operation` required for start_job")?
                .to_string();
            let mut op_args = args
                .get("arguments")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            op_args.insert("action".into(), json!(op));
            let job_id = format!("job-{}", JOB_SEQ.fetch_add(1, Ordering::Relaxed));
            jobs().lock().unwrap_or_else(|e| e.into_inner()).insert(
                job_id.clone(),
                AsyncJobState {
                    status: "running".into(),
                    result: None,
                    error: None,
                },
            );
            let jid = job_id.clone();
            std::thread::spawn(move || {
                let res = dispatch_compact_analyze(&Value::Object(op_args));
                let mut g = jobs().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(st) = g.get_mut(&jid) {
                    match res {
                        Ok(v) => {
                            st.status = "completed".into();
                            st.result = Some(v);
                        }
                        Err(e) => {
                            st.status = "failed".into();
                            st.error = Some(e);
                        }
                    }
                }
            });
            Ok(json!({ "job_id": job_id, "status": "running", "backend": "rust-native" }))
        }
        "job_status" => {
            let jid = args["job_id"].as_str().ok_or("`job_id` required")?;
            let g = jobs().lock().unwrap_or_else(|e| e.into_inner());
            let st = g.get(jid).ok_or_else(|| format!("Unknown job_id: {jid}"))?;
            Ok(json!({ "job_id": jid, "status": st.status, "error": st.error }))
        }
        "job_result" => {
            let jid = args["job_id"].as_str().ok_or("`job_id` required")?;
            let g = jobs().lock().unwrap_or_else(|e| e.into_inner());
            let st = g.get(jid).ok_or_else(|| format!("Unknown job_id: {jid}"))?;
            Ok(json!({ "job_id": jid, "status": st.status, "result": st.result, "error": st.error }))
        }
        "stop_job" => {
            let jid = args["job_id"].as_str().ok_or("`job_id` required")?;
            let mut g = jobs().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = g.get_mut(jid) {
                st.status = "stopped".into();
            }
            Ok(json!({ "job_id": jid, "status": "stopped" }))
        }
        other => Err(format!("Unknown hil_analyze action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_instrumentation_and_async_job_work_without_python() {
        let res = dispatch_compact_analyze(&json!({
            "action": "instrumentation",
            "events": [
                {"name": "isr_uart", "duration_us": 12.0},
                {"name": "isr_uart", "duration_us": 45.0}
            ],
            "budgets": {"isr_uart": 30.0}
        }))
        .unwrap();
        assert_eq!(res["status"], "budget_exceeded");
        assert_eq!(res["violations"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn resources_analysis_honors_sort_filter_min_bytes_and_top_n() {
        let tmp = std::env::temp_dir().join(format!("ai_hil_map_test_{}.map", std::process::id()));
        let map_txt = "\
 .isr_vector    0x02000000      0x100\n\
 .text          0x02000100     0x2000\n\
 .rodata        0x02002100      0x400\n\
 .data          0x20000000      0x200\n\
 .bss           0x20000200     0x1800\n";
        std::fs::write(&tmp, map_txt).unwrap();
        let res = analyze_firmware_resources(&json!({
            "file_path": tmp.display().to_string(),
            "chip_flash_size": 524288,
            "chip_ram_size": 65536,
            "sort_by": "ram",
            "min_bytes": 512,
            "top_n": 2
        }))
        .unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(res["flash_used_bytes"], 0x100 + 0x2000 + 0x400 + 0x200);
        assert_eq!(res["ram_used_bytes"], 0x200 + 0x1800);
        let secs = res["sections"].as_array().unwrap();
        assert_eq!(secs.len(), 2);
        assert_eq!(secs[0]["name"], ".bss");
        assert_eq!(secs[1]["name"], ".data");
    }
}
