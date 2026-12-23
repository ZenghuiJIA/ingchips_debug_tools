//! Pure-Rust One-Shot Hardware Triage & Cortex-M HardFault Diagnostics (`hil_diagnose` / `diagnose_hardfault`).

use crate::native_probe::{
    self, decode_scb_fault_bits, is_cortex_m_exc_return, probe_id_from_args, swd_khz_from_args,
};
use crate::{serial_api, symbols, ui_bridge};
use serde_json::{json, Value};

pub fn dispatch_diagnose(args: &Value) -> Result<Value, String> {
    let allow_halt = args["allow_halt"].as_bool().unwrap_or(true);
    let swd_khz = swd_khz_from_args(args);
    let probe_id = probe_id_from_args(args);
    let elf_path = args["axf_path"]
        .as_str()
        .or(args["elf_path"].as_str())
        .or(args["file_path"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 1. Enumerate probes via pure-Rust probe-rs
    let probes = native_probe::global().list_probes();
    let probe_count = probes["count"].as_u64().unwrap_or(0);

    // 2. Enumerate serial ports (prefer Desktop UI shared bridge, fallback to native serial_api)
    let serial_ports = match ui_bridge::call("list_serial_ports", &json!({})) {
        Ok(Some(v)) => v,
        _ => serial_api::dispatch("list_serial_ports", &json!({})).unwrap_or_else(|_| json!([])),
    };

    // 3. Optional serial log tail
    let port_opt = args["port_name"]
        .as_str()
        .or(args["port"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let serial_tail = if let Some(port) = port_opt {
        let req = json!({"port_name": port, "clear_buffer": false, "tail": true, "timeout": 0.05});
        match ui_bridge::call("read_serial_data", &req) {
            Ok(Some(v)) => Some(v),
            _ => serial_api::dispatch("read_serial_data", &req).ok(),
        }
    } else {
        None
    };

    // 4. SWD Cortex-M fault & core diagnostics (when a probe is attached)
    let mut cortex_diag = Value::Null;
    let mut swd_error: Option<String> = None;

    if probe_count > 0 {
        let eng = native_probe::global();
        match eng.read_scb_fault_regs(swd_khz, probe_id) {
            Ok([cfsr, hfsr, dfsr, mmfar, bfar, afsr]) => {
                let flags = decode_scb_fault_bits(cfsr, hfsr);
                let mut diag = json!({
                    "scb": {
                        "CFSR": format!("0x{cfsr:08X}"),
                        "HFSR": format!("0x{hfsr:08X}"),
                        "DFSR": format!("0x{dfsr:08X}"),
                        "MMFAR": format!("0x{mmfar:08X}"),
                        "BFAR": format!("0x{bfar:08X}"),
                        "AFSR": format!("0x{afsr:08X}"),
                    },
                    "fault_flags": flags,
                    "has_fault": !flags.is_empty(),
                    "allow_halt": allow_halt,
                });

                if allow_halt {
                    if let Ok(regs) = eng.read_core_registers(true, swd_khz, probe_id) {
                        let lr = regs["raw"]["LR"].as_u64().unwrap_or(0) as u32;
                        let sp = regs["raw"]["SP"].as_u64().unwrap_or(0) as u32;
                        diag["registers"] = regs["registers"].clone();

                        // Unwind stacked exception frame if currently in handler mode (EXC_RETURN in LR)
                        if is_cortex_m_exc_return(lr) {
                            let exc_sp = if (lr & 0x4) != 0 {
                                regs["raw"]["PSP"].as_u64().unwrap_or(sp as u64) as u32
                            } else {
                                regs["raw"]["MSP"].as_u64().unwrap_or(sp as u64) as u32
                            };
                            if let Ok(raw) = eng.read_bytes(exc_sp, 32, swd_khz, probe_id) {
                                let w = |ix: usize| {
                                    u32::from_le_bytes(raw[ix * 4..ix * 4 + 4].try_into().unwrap())
                                };
                                let exc_pc = w(6);
                                let exc_lr = w(5);
                                let mut frame = json!({
                                    "stack_ptr": format!("0x{exc_sp:08X}"),
                                    "R0": format!("0x{:08X}", w(0)),
                                    "R1": format!("0x{:08X}", w(1)),
                                    "R2": format!("0x{:08X}", w(2)),
                                    "R3": format!("0x{:08X}", w(3)),
                                    "R12": format!("0x{:08X}", w(4)),
                                    "LR": format!("0x{exc_lr:08X}"),
                                    "PC": format!("0x{exc_pc:08X}"),
                                    "xPSR": format!("0x{:08X}", w(7)),
                                });
                                if let Some(elf) = elf_path {
                                    if let Some(sym) = resolve_func_name(elf, exc_pc) {
                                        frame["pc_symbol"] = json!(sym);
                                    }
                                    if let Some(sym) = resolve_func_name(elf, exc_lr & !1) {
                                        frame["lr_symbol"] = json!(sym);
                                    }
                                }
                                diag["exception_frame"] = frame;
                            }
                        }
                    }
                }
                cortex_diag = diag;
            }
            Err(e) => {
                swd_error = Some(e);
            }
        }
    }

    Ok(json!({
        "status": "ok",
        "probes": probes,
        "serial_ports": serial_ports,
        "serial_tail": serial_tail,
        "cortex_m": cortex_diag,
        "swd_error": swd_error,
        "backend": "probe-rs-native"
    }))
}

fn resolve_func_name(elf_path: &str, addr: u32) -> Option<String> {
    let funcs = symbols::dispatch(
        "parse_firmware_functions",
        &json!({"file_path": elf_path, "max_results": 10000}),
    )
    .ok()?;
    let arr = funcs["functions"].as_array()?;
    let hit = arr.iter().find(|f| {
        let start = f["raw_address"].as_u64().unwrap_or(0) as u32;
        let sz = f["size"].as_u64().unwrap_or(0).max(2) as u32;
        addr >= start && addr < start.saturating_add(sz)
    })?;
    hit["name"].as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnose_non_intrusive_runs_with_zero_python() {
        let res = dispatch_diagnose(&json!({"allow_halt": false})).unwrap();
        assert_eq!(res["status"], "ok");
        assert_eq!(res["backend"], "probe-rs-native");
        assert!(res.get("probes").is_some());
        assert!(res.get("serial_ports").is_some());
    }
}
