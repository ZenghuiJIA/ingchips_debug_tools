//! Pure-Rust CMSIS-SVD & Pack Inspector (`hil_svd` + legacy `svd_*` tools) with ZERO Python startup!

use crate::cmsis_pack;
use crate::native_probe::{self, parse_u32_arg, probe_id_from_args, swd_khz_from_args};
use crate::svd;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone)]
struct SvdEntry {
    device_name: String,
    source_path: PathBuf,
    zip_member: Option<String>,
}

struct SvdCatalog {
    entries: HashMap<String, SvdEntry>,
    xml_cache: HashMap<String, String>,
    scanned_defaults: bool,
}

static CATALOG: OnceLock<Mutex<SvdCatalog>> = OnceLock::new();

fn catalog() -> &'static Mutex<SvdCatalog> {
    CATALOG.get_or_init(|| {
        Mutex::new(SvdCatalog {
            entries: HashMap::new(),
            xml_cache: HashMap::new(),
            scanned_defaults: false,
        })
    })
}

fn default_pack_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("packs"));
            if let Some(grand) = parent.parent() {
                dirs.push(grand.join("packs"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("packs"));
        if let Some(p) = cwd.parent() {
            dirs.push(p.join("packs"));
        }
    }
    let manifest_packs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("packs"));
    if let Some(mp) = manifest_packs {
        dirs.push(mp);
    }
    dirs
}

fn index_pack_or_svd(cat: &mut SvdCatalog, path: &Path) -> Result<Vec<String>, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut added = Vec::new();
    if ext == "svd" || ext == "xml" {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("device")
            .to_string();
        let key = stem.to_ascii_lowercase();
        cat.entries.insert(
            key,
            SvdEntry {
                device_name: stem.clone(),
                source_path: path.to_path_buf(),
                zip_member: None,
            },
        );
        added.push(stem);
    } else if ext == "pack" || ext == "zip" {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("Failed to open pack {}: {e}", path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| format!("Invalid CMSIS-Pack zip {}: {e}", path.display()))?;
        for i in 0..archive.len() {
            let entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let member = entry.name().to_string();
            if member.to_ascii_lowercase().ends_with(".svd") {
                let stem = Path::new(&member)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("device")
                    .to_string();
                let key = stem.to_ascii_lowercase();
                cat.entries.insert(
                    key,
                    SvdEntry {
                        device_name: stem.clone(),
                        source_path: path.to_path_buf(),
                        zip_member: Some(member),
                    },
                );
                added.push(stem);
            }
        }
    } else {
        return Err(format!("Unsupported SVD/Pack file extension: {}", path.display()));
    }
    Ok(added)
}

fn ensure_default_packs_scanned(cat: &mut SvdCatalog) {
    if cat.scanned_defaults {
        return;
    }
    cat.scanned_defaults = true;
    for dir in default_pack_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let p = item.path();
            if p.is_file() {
                let _ = index_pack_or_svd(cat, &p);
            }
        }
    }
}

fn load_svd_xml(args: &Value) -> Result<(String, String), String> {
    if let Some(custom) = args["custom_svd_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = Path::new(custom);
        let xml = std::fs::read_to_string(p)
            .map_err(|e| format!("Failed to read SVD {}: {e}", p.display()))?;
        let name = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom")
            .to_string();
        return Ok((name, xml));
    }

    let wanted = args["device_name"]
        .as_str()
        .or(args["target_device"].as_str())
        .or(args["target_override"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // First consult exact PDSC `<debug svd=.../>` bindings from registered CMSIS-Packs!
    if let Some(w) = wanted {
        if let Some((pack_path, member)) = cmsis_pack::lookup_svd_binding(w) {
            let cache_key = format!("{}::{}", pack_path.display(), member);
            let mut cat = catalog().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cat.xml_cache.get(&cache_key) {
                return Ok((w.to_string(), cached.clone()));
            }
            if let Ok(file) = std::fs::File::open(&pack_path) {
                if let Ok(mut archive) = zip::ZipArchive::new(file) {
                    if let Ok(mut zf) = archive.by_name(&member) {
                        let mut buf = String::new();
                        if zf.read_to_string(&mut buf).is_ok() {
                            cat.xml_cache.insert(cache_key, buf.clone());
                            return Ok((w.to_string(), buf));
                        }
                    }
                }
            }
        }
    }

    let mut cat = catalog().lock().unwrap_or_else(|e| e.into_inner());
    ensure_default_packs_scanned(&mut cat);

    let entry = if let Some(w) = wanted {
        let wl = w.to_ascii_lowercase();
        cat.entries
            .get(&wl)
            .or_else(|| {
                cat.entries
                    .iter()
                    .find(|(k, _)| k.contains(&wl) || wl.contains(k.as_str()))
                    .map(|(_, v)| v)
            })
            .cloned()
            .ok_or_else(|| {
                let avail: Vec<_> = cat.entries.values().map(|e| e.device_name.as_str()).collect();
                format!("SVD device '{w}' not found. Available: {avail:?}")
            })?
    } else {
        cat.entries
            .values()
            .next()
            .cloned()
            .ok_or("No SVD/Pack loaded; pass `custom_svd_path` or call `import_pack`")?
    };

    let cache_key = format!(
        "{}::{}",
        entry.source_path.display(),
        entry.zip_member.as_deref().unwrap_or("")
    );
    if let Some(cached) = cat.xml_cache.get(&cache_key) {
        return Ok((entry.device_name.clone(), cached.clone()));
    }

    let xml = match &entry.zip_member {
        None => std::fs::read_to_string(&entry.source_path)
            .map_err(|e| format!("Failed to read SVD: {e}"))?,
        Some(member) => {
            let file = std::fs::File::open(&entry.source_path)
                .map_err(|e| format!("Failed to open pack: {e}"))?;
            let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
            let mut zf = archive.by_name(member).map_err(|e| e.to_string())?;
            let mut buf = String::new();
            zf.read_to_string(&mut buf).map_err(|e| e.to_string())?;
            buf
        }
    };
    cat.xml_cache.insert(cache_key, xml.clone());
    Ok((entry.device_name, xml))
}

pub fn dispatch_compact_svd(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let swd_khz = swd_khz_from_args(args);
    let probe_id = probe_id_from_args(args);

    match action.as_str() {
        "devices" => {
            let mut cat = catalog().lock().unwrap_or_else(|e| e.into_inner());
            ensure_default_packs_scanned(&mut cat);
            let mut devs: Vec<Value> = cat
                .entries
                .values()
                .map(|e| {
                    json!({
                        "name": e.device_name,
                        "source": e.source_path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                        "member": e.zip_member
                    })
                })
                .collect();
            devs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            Ok(json!({ "devices": devs, "count": devs.len(), "backend": "rust-native" }))
        }
        "import_pack" => {
            let path = args["pack_path"]
                .as_str()
                .or(args["custom_svd_path"].as_str())
                .or(args["file_path"].as_str())
                .ok_or("`pack_path` required for import_pack")?;
            let p = Path::new(path);
            let flm_chips = if p
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| e.eq_ignore_ascii_case("pack"))
                .unwrap_or(false)
            {
                cmsis_pack::register_pack_file(p).unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut cat = catalog().lock().unwrap_or_else(|e| e.into_inner());
            ensure_default_packs_scanned(&mut cat);
            let added = index_pack_or_svd(&mut cat, p)?;
            Ok(json!({
                "status": "imported",
                "devices": added,
                "probe_rs_targets_registered": flm_chips,
                "count": added.len(),
                "backend": "rust-native"
            }))
        }
        "peripherals" => {
            let (dev, xml) = load_svd_xml(args)?;
            let periphs = svd::parse(&xml, None)?;
            Ok(json!({
                "device": dev,
                "peripherals": periphs,
                "backend": "rust-native"
            }))
        }
        "registers" => {
            let periph = args["peripheral_name"]
                .as_str()
                .or(args["peripheral"].as_str())
                .ok_or("`peripheral_name` required for registers")?;
            let (dev, xml) = load_svd_xml(args)?;
            let regs = svd::parse(&xml, Some(periph))?;
            Ok(json!({
                "device": dev,
                "peripheral": periph,
                "registers": regs,
                "backend": "rust-native"
            }))
        }
        "read" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = native_probe::global().read_u32(addr, swd_khz, probe_id)?;
            Ok(json!({
                "address": format!("0x{addr:08X}"),
                "value": format!("0x{val:08X}"),
                "raw_value": val,
                "binary": format!("{val:032b}"),
                "backend": "probe-rs-native"
            }))
        }
        "read_all" => {
            let addrs = args["addresses"]
                .as_array()
                .ok_or("`addresses` array required for read_all")?;
            let mut values = serde_json::Map::new();
            for item in addrs {
                let addr = parse_u32_arg(item)?;
                let val = native_probe::global().read_u32(addr, swd_khz, probe_id)?;
                values.insert(format!("0x{addr:08X}"), json!(format!("0x{val:08X}")));
            }
            Ok(json!({
                "registers": values,
                "count": values.len(),
                "backend": "probe-rs-native"
            }))
        }
        "write" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = parse_u32_arg(&args["value"])?;
            native_probe::global().write_u32(addr, val, swd_khz, probe_id)?;
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "value": format!("0x{val:08X}"),
                "backend": "probe-rs-native"
            }))
        }
        "write_field" => {
            let addr = parse_u32_arg(&args["address"])?;
            let bit_offset = args["bit_offset"]
                .as_u64()
                .ok_or("`bit_offset` required for write_field")? as u32;
            let bit_width = args["bit_width"]
                .as_u64()
                .ok_or("`bit_width` required for write_field")? as u32;
            if bit_width == 0 || bit_offset + bit_width > 32 {
                return Err(format!(
                    "Invalid bitfield offset={bit_offset}, width={bit_width}"
                ));
            }
            let fval = parse_u32_arg(args.get("field_value").unwrap_or(&args["value"]))?;
            let mask: u32 = if bit_width == 32 {
                u32::MAX
            } else {
                ((1u32 << bit_width) - 1) << bit_offset
            };
            let before = native_probe::global().read_u32(addr, swd_khz, probe_id)?;
            let after = (before & !mask) | ((fval << bit_offset) & mask);
            native_probe::global().write_u32(addr, after, swd_khz, probe_id)?;
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "before": format!("0x{before:08X}"),
                "after": format!("0x{after:08X}"),
                "bit_offset": bit_offset,
                "bit_width": bit_width,
                "backend": "probe-rs-native"
            }))
        }
        other => Err(format!("Unknown hil_svd action: {other}")),
    }
}

pub fn load_device_svd_xml(device_name: &str) -> Result<(String, String), String> {
    load_svd_xml(&json!({ "device_name": device_name }))
}

pub fn dispatch_legacy_svd(method: &str, args: &Value) -> Result<Value, String> {
    let mut mapped = args.as_object().cloned().unwrap_or_default();
    let action = match method {
        "svd_get_devices" => "devices",
        "svd_get_peripherals" => "peripherals",
        "svd_get_registers" => "registers",
        "svd_read_register" => "read",
        "svd_read_all_registers" => "read_all",
        "svd_write_register" => "write",
        "svd_write_field" => "write_field",
        "svd_import_pack" => "import_pack",
        _ => return Err(format!("Unsupported legacy SVD method: {method}")),
    };
    mapped.insert("action".into(), json!(action));
    dispatch_compact_svd(&Value::Object(mapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svd_discovers_builtin_ingchips_pack_without_python() {
        let devs = dispatch_compact_svd(&json!({"action": "devices"})).unwrap();
        let arr = devs["devices"].as_array().unwrap();
        assert!(
            arr.iter().any(|d| d["name"].as_str().unwrap_or("").to_ascii_lowercase().contains("ing918")),
            "Expected built-in ING918 SVD from packs/, got {:?}",
            devs
        );
        let periphs = dispatch_compact_svd(&json!({
            "action": "peripherals",
            "device_name": "ing918"
        }))
        .unwrap();
        assert!(!periphs["peripherals"].as_array().unwrap().is_empty());
    }
}
