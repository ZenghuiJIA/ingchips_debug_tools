//! Pure-Rust SWD Flash / Erase / Verify Engine (`probe-rs::flashing` + dynamic CMSIS-Pack `.FLM`).

use crate::cmsis_pack;
use crate::native_probe;
use probe_rs::config::TargetSelector;
use probe_rs::flashing::{
    build_loader, download_file_with_options, erase_all, BinOptions, DownloadOptions,
    FlashProgress, Format,
};
use probe_rs::probe::list::Lister;
use probe_rs::probe::WireProtocol;
use probe_rs::{Permissions, Session};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct NativeFlashRequest {
    pub file_path: Option<String>,
    pub target_name: String,
    pub pack_path: Option<String>,
    pub probe_id: Option<String>,
    pub swd_khz: u32,
    pub base_address: Option<u64>,
    pub verify: bool,
    pub after_flash: String, // "reset" | "halt" | "none"
}

/// Returns `true` if `probe-rs` (built-in targets + registered `.pack` files) supports this target.
pub fn supports_target(target_name: &str, pack_path: Option<&str>) -> Option<String> {
    cmsis_pack::ensure_default_packs_registered();
    if let Some(p) = pack_path.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = cmsis_pack::register_pack_file(Path::new(p));
    }
    let resolved = cmsis_pack::resolve_target_name(target_name);
    if resolved.is_empty() {
        return None;
    }
    let target = probe_rs::config::get_target_by_name(&resolved).ok()?;
    if target.flash_algorithms.is_empty() {
        return None;
    }
    Some(resolved)
}

fn open_session(
    target_name: &str,
    pack_path: Option<&str>,
    probe_id: Option<&str>,
    swd_khz: u32,
) -> Result<(Session, String), String> {
    // Release any persistent MEM-AP probe-rs handle first so `probe.open()` succeeds cleanly
    native_probe::global().release();

    let resolved = supports_target(target_name, pack_path).ok_or_else(|| {
        format!(
            "Target '{}' has no registered probe-rs/CMSIS-Pack flash algorithm (provide a .pack file or switch to PyOCD)",
            target_name
        )
    })?;

    let probes = Lister::new().list_all();
    if probes.is_empty() {
        return Err("No SWD debug probe detected (DAPLink / J-Link / ST-Link)".into());
    }
    let info = if let Some(wanted) = probe_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(ix) = probes.iter().position(|p| {
            p.serial_number.as_deref() == Some(wanted) || p.identifier == wanted
        }) {
            probes.into_iter().nth(ix).unwrap()
        } else {
            let matches: Vec<_> = probes
                .into_iter()
                .filter(|p| {
                    p.serial_number
                        .as_deref()
                        .map(|s| s.contains(wanted))
                        .unwrap_or(false)
                })
                .collect();
            if matches.len() == 1 {
                matches.into_iter().next().unwrap()
            } else if matches.len() > 1 {
                return Err(format!(
                    "Probe ID '{wanted}' matched {} probes; specify full serial number",
                    matches.len()
                ));
            } else {
                return Err(format!("SWD probe not found: {wanted}"));
            }
        }
    } else if probes.len() > 1 {
        return Err(format!(
            "Detected {} SWD probes; specify `probe_id` explicitly before flashing",
            probes.len()
        ));
    } else {
        probes.into_iter().next().unwrap()
    };

    let mut probe = info
        .open()
        .map_err(|e| format!("probe-rs open probe failed: {e}"))?;
    let _ = probe.select_protocol(WireProtocol::Swd);
    let _ = probe.set_speed(swd_khz.clamp(100, 12_000));

    let perms = Permissions::new().allow_erase_all();
    let session = probe
        .attach(TargetSelector::from(resolved.as_str()), perms)
        .map_err(|e| format!("probe-rs attach to '{resolved}' failed: {e}"))?;
    Ok((session, resolved))
}

fn detect_format(path: &Path, base_address: Option<u64>) -> Format {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "hex" | "ihex" => Format::Hex,
        "elf" | "axf" => Format::Elf,
        _ => Format::Bin(BinOptions {
            base_address,
            skip: 0,
        }),
    }
}

pub fn flash_firmware_native(req: &NativeFlashRequest) -> Result<Value, String> {
    let t0 = Instant::now();
    let file_str = req
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("`file_path` required for flash")?;
    let path = Path::new(file_str);
    if !path.is_file() {
        return Err(format!("Firmware file not found: {}", path.display()));
    }
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    let (mut session, resolved) = open_session(
        &req.target_name,
        req.pack_path.as_deref(),
        req.probe_id.as_deref(),
        req.swd_khz,
    )?;

    let mut opts = DownloadOptions::default();
    opts.verify = req.verify;
    opts.do_chip_erase = false;
    opts.keep_unwritten_bytes = false;

    let fmt = detect_format(path, req.base_address);
    download_file_with_options(&mut session, path, fmt, opts)
        .map_err(|e| format!("probe-rs FLM flash failed for '{resolved}': {e}"))?;

    // Post-flash action
    match req.after_flash.trim().to_ascii_lowercase().as_str() {
        "halt" => {
            if let Ok(mut core) = session.core(0) {
                let _ = core.reset_and_halt(std::time::Duration::from_millis(500));
            }
        }
        "none" => {}
        _ => {
            if let Ok(mut core) = session.core(0) {
                let _ = core.reset();
            }
        }
    }

    let elapsed_ms = (t0.elapsed().as_secs_f64() * 1000.0).round();
    Ok(json!({
        "status": "success",
        "target": resolved,
        "file_path": file_str,
        "file_size": file_size,
        "verified": req.verify,
        "after_flash": req.after_flash,
        "elapsed_ms": elapsed_ms,
        "backend": "probe-rs-flm-native"
    }))
}

pub fn erase_flash_native(req: &NativeFlashRequest) -> Result<Value, String> {
    let t0 = Instant::now();
    let (mut session, resolved) = open_session(
        &req.target_name,
        req.pack_path.as_deref(),
        req.probe_id.as_deref(),
        req.swd_khz,
    )?;
    erase_all(&mut session, FlashProgress::empty())
        .map_err(|e| format!("probe-rs FLM erase failed for '{resolved}': {e}"))?;
    let elapsed_ms = (t0.elapsed().as_secs_f64() * 1000.0).round();
    Ok(json!({
        "status": "success",
        "target": resolved,
        "elapsed_ms": elapsed_ms,
        "backend": "probe-rs-flm-native"
    }))
}

pub fn verify_flash_native(req: &NativeFlashRequest) -> Result<Value, String> {
    let t0 = Instant::now();
    let file_str = req
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("`file_path` required for verify")?;
    let path = Path::new(file_str);
    if !path.is_file() {
        return Err(format!("Firmware file not found: {}", path.display()));
    }

    let (mut session, resolved) = open_session(
        &req.target_name,
        req.pack_path.as_deref(),
        req.probe_id.as_deref(),
        req.swd_khz,
    )?;

    let fmt = detect_format(path, req.base_address);
    let loader = build_loader(&mut session, path, fmt, None)
        .map_err(|e| format!("Load firmware for verify failed: {e}"))?;

    let mut total_bytes = 0usize;
    let mut mismatched = 0usize;
    let mut first_mismatch: Option<Value> = None;
    {
        let mut core = session
            .core(0)
            .map_err(|e| format!("Attach core 0 for verify failed: {e}"))?;
        let _ = core.halt(std::time::Duration::from_millis(200));
        for (addr, expected) in loader.data() {
            let mut actual = vec![0u8; expected.len()];
            use probe_rs::MemoryInterface as _;
            core.read(addr, &mut actual)
                .map_err(|e| format!("SWD readback @ 0x{addr:08X} failed: {e}"))?;
            total_bytes += expected.len();
            for (i, (&e, &a)) in expected.iter().zip(actual.iter()).enumerate() {
                if e != a {
                    mismatched += 1;
                    if first_mismatch.is_none() {
                        first_mismatch = Some(json!({
                            "address": format!("0x{:08X}", addr + i as u64),
                            "expected": format!("0x{e:02X}"),
                            "actual": format!("0x{a:02X}")
                        }));
                    }
                }
            }
        }
    }

    let elapsed_ms = (t0.elapsed().as_secs_f64() * 1000.0).round();
    Ok(json!({
        "status": if mismatched == 0 { "verified" } else { "mismatch" },
        "verified": mismatched == 0,
        "target": resolved,
        "bytes_checked": total_bytes,
        "mismatched_bytes": mismatched,
        "first_mismatch": first_mismatch,
        "elapsed_ms": elapsed_ms,
        "backend": "probe-rs-flm-native"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_target_resolves_builtin_ingchips_pack_targets() {
        assert_eq!(supports_target("ing918xx", None).as_deref(), Some("ING91800"));
        assert_eq!(supports_target("ing916xx", None).as_deref(), Some("ING91600"));
        assert_eq!(supports_target("ING92600", None).as_deref(), Some("ING92600"));
        assert!(supports_target("nonexistent_mcu_xyz_999", None).is_none());
    }
}
