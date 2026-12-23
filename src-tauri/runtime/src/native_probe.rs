//! Pure-Rust SWD Debug Probe Engine (`probe-rs` ARM MEM-AP + Cortex-M Debug Core).
//! Serves `hil_probe` and legacy probe/memory/register/breakpoint/reset/LCD tools with ZERO Python startup!

use crate::{pixels, symbols};
use base64::Engine as _;
use fs2::FileExt as _;
use probe_rs::architecture::arm::{dp::DpAddress, ArmProbeInterface, FullyQualifiedApAddress};
use probe_rs::probe::list::Lister;
use probe_rs::probe::WireProtocol;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const PROBE_IDLE_TTL: Duration = Duration::from_secs(15);

// Cortex-M Core Debug & SCB / FPB / DWT registers
pub const DHCSR: u32 = 0xE000_EDF0;
pub const DCRSR: u32 = 0xE000_EDF4;
pub const DCRDR: u32 = 0xE000_EDF8;
pub const DEMCR: u32 = 0xE000_EDFC;
pub const AIRCR: u32 = 0xE000_ED0C;
pub const CFSR: u32 = 0xE000_ED28;
pub const HFSR: u32 = 0xE000_ED2C;
pub const DFSR: u32 = 0xE000_ED30;
pub const MMFAR: u32 = 0xE000_ED34;
pub const BFAR: u32 = 0xE000_ED38;
pub const AFSR: u32 = 0xE000_ED3C;
pub const DWT_CTRL: u32 = 0xE000_1000;
pub const DWT_PCSR: u32 = 0xE000_101C;
pub const FP_CTRL: u32 = 0xE000_2000;
pub const FP_COMP0: u32 = 0xE000_2008;

const DBGKEY: u32 = 0xA05F_0000;
const DHCSR_C_DEBUGEN: u32 = 1 << 0;
const DHCSR_C_HALT: u32 = 1 << 1;
const DHCSR_C_STEP: u32 = 1 << 2;
const DHCSR_S_REGRDY: u32 = 1 << 16;
const DHCSR_S_HALT: u32 = 1 << 17;

struct CrossProcessLease {
    _file: File,
}

impl CrossProcessLease {
    fn try_acquire(unique_key: &str) -> Result<Self, String> {
        let dir = std::env::temp_dir().join("ai-hil-probe-leases");
        let _ = std::fs::create_dir_all(&dir);
        let digest = Sha256::digest(unique_key.as_bytes());
        let name: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("Failed to open probe lock {}: {e}", path.display()))?;
        file.try_lock_exclusive().map_err(|_| {
            format!(
                "SWD probe '{}' is currently locked by another process (close competing debugger or wait for exclusive op)",
                unique_key
            )
        })?;
        Ok(Self { _file: file })
    }
}

struct CachedArmHandle {
    iface: Box<dyn ArmProbeInterface>,
    speed_khz: u32,
    probe_key: Option<String>,
    last_used: Instant,
    _lease: CrossProcessLease,
}

pub struct NativeProbeEngine {
    handle: Mutex<Option<CachedArmHandle>>,
}

static ENGINE: OnceLock<NativeProbeEngine> = OnceLock::new();

pub fn global() -> &'static NativeProbeEngine {
    ENGINE.get_or_init(|| NativeProbeEngine {
        handle: Mutex::new(None),
    })
}

pub fn parse_u64_arg(v: &Value) -> Result<u64, String> {
    if let Some(n) = v.as_u64() {
        return Ok(n);
    }
    if let Some(n) = v.as_i64() {
        return u64::try_from(n).map_err(|_| format!("Negative address/value not allowed: {n}"));
    }
    let s = v.as_str().ok_or("Expected integer or hex string")?.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).map_err(|e| format!("Invalid hex '{s}': {e}"))
    } else {
        s.parse::<u64>().map_err(|e| format!("Invalid integer '{s}': {e}"))
    }
}

pub fn parse_u32_arg(v: &Value) -> Result<u32, String> {
    let n = parse_u64_arg(v)?;
    u32::try_from(n).map_err(|_| format!("Value 0x{n:X} exceeds 32-bit range"))
}

pub fn parse_hex_bytes(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input
        .replace("0x", " ")
        .replace("0X", " ")
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != ':' && *c != '-')
        .collect();
    if cleaned.is_empty() {
        return Err("Empty hex pattern".into());
    }
    if cleaned.len() % 2 != 0 {
        return Err(format!("Odd hex length ({} chars)", cleaned.len()));
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for i in (0..cleaned.len()).step_by(2) {
        let byte = u8::from_str_radix(&cleaned[i..i + 2], 16)
            .map_err(|e| format!("Invalid hex byte '{}': {e}", &cleaned[i..i + 2]))?;
        out.push(byte);
    }
    Ok(out)
}

pub fn format_hexdump(base_addr: u32, data: &[u8]) -> String {
    let mut out = String::new();
    for (idx, chunk) in data.chunks(16).enumerate() {
        let addr = base_addr.wrapping_add((idx * 16) as u32);
        out.push_str(&format!("{addr:08X}: "));
        for (j, b) in chunk.iter().enumerate() {
            out.push_str(&format!("{b:02X} "));
            if j == 7 {
                out.push(' ');
            }
        }
        if chunk.len() < 16 {
            let missing = 16 - chunk.len();
            for _ in 0..missing {
                out.push_str("   ");
            }
            if chunk.len() <= 8 {
                out.push(' ');
            }
        }
        out.push('|');
        for &b in chunk {
            let ch = if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
        out.push_str("|\n");
    }
    out
}

pub fn format_memory_payload(address: u32, data: &[u8], fmt: &str) -> Value {
    match fmt.to_ascii_lowercase().as_str() {
        "u32" => {
            let words: Vec<String> = data
                .chunks_exact(4)
                .map(|c| format!("0x{:08X}", u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                .collect();
            json!({
                "address": format!("0x{address:08X}"),
                "count": data.len(),
                "format": "u32",
                "words": words,
                "backend": "probe-rs-native"
            })
        }
        "b64" => json!({
            "address": format!("0x{address:08X}"),
            "count": data.len(),
            "format": "b64",
            "data_b64": base64::engine::general_purpose::STANDARD.encode(data),
            "backend": "probe-rs-native"
        }),
        "raw" => json!({
            "address": format!("0x{address:08X}"),
            "count": data.len(),
            "format": "raw",
            "bytes": data,
            "hex": data.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "),
            "backend": "probe-rs-native"
        }),
        _ => json!({
            "address": format!("0x{address:08X}"),
            "count": data.len(),
            "format": "hexdump",
            "hexdump": format_hexdump(address, data),
            "backend": "probe-rs-native"
        }),
    }
}

pub fn var_type_byte_len(vt: &str) -> Result<usize, String> {
    match vt.trim().to_ascii_lowercase().as_str() {
        "u8" | "i8" | "bool" => Ok(1),
        "u16" | "i16" => Ok(2),
        "u32" | "i32" | "f32" | "" => Ok(4),
        "u64" | "i64" | "f64" => Ok(8),
        other => Err(format!("Unsupported var_type: {other}")),
    }
}

pub fn decode_scalar_value(bytes: &[u8], vt: &str) -> Result<Value, String> {
    match vt.trim().to_ascii_lowercase().as_str() {
        "u8" | "bool" if !bytes.is_empty() => Ok(json!(bytes[0])),
        "i8" if !bytes.is_empty() => Ok(json!(bytes[0] as i8)),
        "u16" if bytes.len() >= 2 => Ok(json!(u16::from_le_bytes([bytes[0], bytes[1]]))),
        "i16" if bytes.len() >= 2 => Ok(json!(i16::from_le_bytes([bytes[0], bytes[1]]))),
        "u32" | "" if bytes.len() >= 4 => {
            Ok(json!(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])))
        }
        "i32" if bytes.len() >= 4 => {
            Ok(json!(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])))
        }
        "f32" if bytes.len() >= 4 => {
            Ok(json!(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])))
        }
        "u64" if bytes.len() >= 8 => Ok(json!(u64::from_le_bytes(bytes[..8].try_into().unwrap()))),
        "i64" if bytes.len() >= 8 => Ok(json!(i64::from_le_bytes(bytes[..8].try_into().unwrap()))),
        "f64" if bytes.len() >= 8 => Ok(json!(f64::from_le_bytes(bytes[..8].try_into().unwrap()))),
        _ => Err(format!(
            "Cannot decode {} bytes as var_type '{}'",
            bytes.len(),
            vt
        )),
    }
}

pub fn encode_scalar_value(val: &Value, vt: &str) -> Result<Vec<u8>, String> {
    let as_f64 = |v: &Value| -> Result<f64, String> {
        if let Some(f) = v.as_f64() {
            Ok(f)
        } else if let Some(s) = v.as_str() {
            let t = s.trim();
            if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(h, 16)
                    .map(|n| n as f64)
                    .map_err(|e| e.to_string())
            } else {
                t.parse::<f64>().map_err(|e| e.to_string())
            }
        } else {
            Err("Expected numeric or hex string value".into())
        }
    };
    let as_i64 = |v: &Value| -> Result<i64, String> {
        if let Some(n) = v.as_i64() {
            Ok(n)
        } else if let Some(n) = v.as_u64() {
            Ok(n as i64)
        } else if let Some(s) = v.as_str() {
            let t = s.trim();
            if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(h, 16)
                    .map(|n| n as i64)
                    .map_err(|e| e.to_string())
            } else {
                t.parse::<i64>().map_err(|e| e.to_string())
            }
        } else {
            Err("Expected integer or hex string value".into())
        }
    };
    match vt.trim().to_ascii_lowercase().as_str() {
        "u8" | "bool" => Ok(vec![(parse_u64_arg(val)? & 0xFF) as u8]),
        "i8" => Ok(vec![(as_i64(val)? as i8) as u8]),
        "u16" => Ok((parse_u64_arg(val)? as u16).to_le_bytes().to_vec()),
        "i16" => Ok((as_i64(val)? as i16).to_le_bytes().to_vec()),
        "u32" | "" => Ok((parse_u64_arg(val)? as u32).to_le_bytes().to_vec()),
        "i32" => Ok((as_i64(val)? as i32).to_le_bytes().to_vec()),
        "f32" => Ok((as_f64(val)? as f32).to_le_bytes().to_vec()),
        "u64" => Ok(parse_u64_arg(val)?.to_le_bytes().to_vec()),
        "i64" => Ok(as_i64(val)?.to_le_bytes().to_vec()),
        "f64" => Ok(as_f64(val)?.to_le_bytes().to_vec()),
        other => Err(format!("Unsupported var_type: {other}")),
    }
}

pub fn swd_khz_from_args(args: &Value) -> u32 {
    let hz = args
        .get("frequency")
        .or_else(|| args.get("swd_frequency_hz"))
        .and_then(|v| v.as_u64())
        .unwrap_or(4_000_000);
    ((hz / 1000).clamp(100, 12_000)) as u32
}

pub fn probe_id_from_args(args: &Value) -> Option<&str> {
    args.get("probe_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl NativeProbeEngine {
    /// Explicitly release any cached USB probe handle (required before PyOCD flash handoff).
    pub fn release(&self) {
        if let Ok(mut g) = self.handle.lock() {
            *g = None;
        }
    }

    pub fn reap_if_idle(&self) {
        if let Ok(mut g) = self.handle.lock() {
            if let Some(h) = g.as_ref() {
                if h.last_used.elapsed() >= PROBE_IDLE_TTL {
                    *g = None;
                }
            }
        }
    }

    pub fn list_probes(&self) -> Value {
        let probes: Vec<Value> = Lister::new()
            .list_all()
            .into_iter()
            .map(|p| {
                let uid = p
                    .serial_number
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| p.identifier.clone());
                json!({
                    "unique_id": uid,
                    "serial_number": p.serial_number,
                    "description": p.identifier,
                    "vid_pid": format!("{:04X}:{:04X}", p.vendor_id, p.product_id),
                    "type_label": format!("{:?}", p.probe_type()),
                    "backend": "probe-rs-native"
                })
            })
            .collect();
        json!({
            "probes": probes,
            "count": probes.len(),
            "backend": "probe-rs-native"
        })
    }

    fn with_mem<T, F>(
        &self,
        swd_khz: u32,
        probe_id: Option<&str>,
        f: F,
    ) -> Result<T, String>
    where
        F: FnOnce(&mut dyn probe_rs::architecture::arm::memory::ArmMemoryInterface) -> Result<T, String>,
    {
        let mut guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let needs_open = match guard.as_ref() {
            None => true,
            Some(h) => {
                h.speed_khz != swd_khz
                    || h.probe_key.as_deref() != probe_id
                    || h.last_used.elapsed() >= PROBE_IDLE_TTL
            }
        };
        if needs_open {
            *guard = None;
            let probes = Lister::new().list_all();
            if probes.is_empty() {
                return Err("No SWD debug probe detected (DAPLink / J-Link / ST-Link)".into());
            }
            let info = if let Some(wanted) = probe_id {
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
                            "Probe ID '{wanted}' matched {} probes; pass full serial number",
                            matches.len()
                        ));
                    } else {
                        return Err(format!("SWD probe not found: {wanted}"));
                    }
                }
            } else if probes.len() > 1 {
                return Err(format!(
                    "Detected {} SWD probes; specify `probe_id` explicitly",
                    probes.len()
                ));
            } else {
                probes.into_iter().next().unwrap()
            };

            let lease_key = info
                .serial_number
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&info.identifier);
            let lease = CrossProcessLease::try_acquire(lease_key)?;

            let mut probe = info.open().map_err(|e| format!("Open SWD probe failed: {e}"))?;
            let _ = probe.select_protocol(WireProtocol::Swd);
            let _ = probe.set_speed(swd_khz.clamp(100, 12_000));
            let iface = probe
                .try_into_arm_interface()
                .map_err(|(_, e)| format!("Probe does not support ARM SWD: {e}"))?;
            let initialized = iface
                .initialize_unspecified(DpAddress::Default)
                .map_err(|(_, e)| format!("SWD DP initialize failed: {e}"))?;
            *guard = Some(CachedArmHandle {
                iface: initialized,
                speed_khz: swd_khz,
                probe_key: probe_id.map(str::to_string),
                last_used: Instant::now(),
                _lease: lease,
            });
        }

        let handle = guard.as_mut().unwrap();
        handle.last_used = Instant::now();
        let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
        let res = (|| -> Result<T, String> {
            let mut mem = handle
                .iface
                .memory_interface(&ap)
                .map_err(|e| format!("Acquire ARM MEM-AP failed: {e}"))?;
            f(&mut *mem)
        })();
        if res.is_err() {
            *guard = None;
        }
        res
    }

    pub fn read_bytes(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        if count == 0 || count > 65_536 {
            return Err("count must be in 1..=65536".into());
        }
        if (address as u64).checked_add(count as u64).map_or(true, |e| e > 0x1_0000_0000) {
            return Err(format!("Address range 0x{address:08X}+{count} overflows 32-bit space"));
        }
        self.with_mem(swd_khz, probe_id, |mem| {
            let mut buf = vec![0u8; count];
            if address % 4 == 0 && count % 4 == 0 {
                let mut words = vec![0u32; count / 4];
                mem.read_32(address as u64, &mut words)
                    .map_err(|e| format!("SWD read_32 @ 0x{address:08X} failed: {e}"))?;
                for (i, w) in words.into_iter().enumerate() {
                    buf[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
            } else {
                mem.read_8(address as u64, &mut buf)
                    .map_err(|e| format!("SWD read_8 @ 0x{address:08X} failed: {e}"))?;
            }
            Ok(buf)
        })
    }

    pub fn write_bytes(
        &self,
        address: u32,
        data: &[u8],
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<(), String> {
        if data.is_empty() || data.len() > 65_536 {
            return Err("write data length must be 1..=65536".into());
        }
        self.with_mem(swd_khz, probe_id, |mem| {
            if address % 4 == 0 && data.len() % 4 == 0 {
                let words: Vec<u32> = data
                    .chunks_exact(4)
                    .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                mem.write_32(address as u64, &words)
                    .map_err(|e| format!("SWD write_32 @ 0x{address:08X} failed: {e}"))
            } else {
                mem.write_8(address as u64, data)
                    .map_err(|e| format!("SWD write_8 @ 0x{address:08X} failed: {e}"))
            }
        })
    }

    pub fn read_u32(&self, address: u32, swd_khz: u32, probe_id: Option<&str>) -> Result<u32, String> {
        let bytes = self.read_bytes(address, 4, swd_khz, probe_id)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn write_u32(
        &self,
        address: u32,
        value: u32,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<(), String> {
        self.write_bytes(address, &value.to_le_bytes(), swd_khz, probe_id)
    }

    pub fn halt(&self, swd_khz: u32, probe_id: Option<&str>) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN | DHCSR_C_HALT)
                .map_err(|e| format!("DHCSR halt failed: {e}"))?;
            let mut halted = false;
            for _ in 0..40 {
                let v = mem
                    .read_word_32(DHCSR as u64)
                    .map_err(|e| format!("DHCSR poll failed: {e}"))?;
                if (v & DHCSR_S_HALT) != 0 {
                    halted = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let pc = read_core_reg_raw(mem, 15).unwrap_or(0);
            Ok(json!({
                "status": "halted",
                "halted": halted,
                "pc": format!("0x{pc:08X}"),
                "backend": "probe-rs-native"
            }))
        })
    }

    pub fn resume(&self, swd_khz: u32, probe_id: Option<&str>) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN)
                .map_err(|e| format!("DHCSR resume failed: {e}"))?;
            Ok(json!({ "status": "running", "backend": "probe-rs-native" }))
        })
    }

    pub fn step(&self, count: u32, swd_khz: u32, probe_id: Option<&str>) -> Result<Value, String> {
        let steps = count.clamp(1, 64);
        self.with_mem(swd_khz, probe_id, |mem| {
            mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN | DHCSR_C_HALT)
                .map_err(|e| format!("Halt before step failed: {e}"))?;
            for _ in 0..steps {
                mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN | DHCSR_C_STEP)
                    .map_err(|e| format!("DHCSR step failed: {e}"))?;
                for _ in 0..40 {
                    let v = mem
                        .read_word_32(DHCSR as u64)
                        .map_err(|e| format!("DHCSR step poll failed: {e}"))?;
                    if (v & DHCSR_S_HALT) != 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let pc = read_core_reg_raw(mem, 15)?;
            let lr = read_core_reg_raw(mem, 14)?;
            let sp = read_core_reg_raw(mem, 13)?;
            Ok(json!({
                "status": "halted",
                "steps": steps,
                "pc": format!("0x{pc:08X}"),
                "lr": format!("0x{lr:08X}"),
                "sp": format!("0x{sp:08X}"),
                "backend": "probe-rs-native"
            }))
        })
    }

    pub fn reset(
        &self,
        halt: bool,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            if halt {
                let demcr = mem.read_word_32(DEMCR as u64).unwrap_or(0);
                let _ = mem.write_word_32(DEMCR as u64, demcr | 0x0100_0001); // TRCENA | VC_CORERESET
                let _ = mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN | DHCSR_C_HALT);
            } else {
                let demcr = mem.read_word_32(DEMCR as u64).unwrap_or(0);
                let _ = mem.write_word_32(DEMCR as u64, demcr & !0x1);
                let _ = mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN);
            }
            // AIRCR: VECTKEY (0x05FA << 16) | SYSRESETREQ (1 << 2)
            let _ = mem.write_word_32(AIRCR as u64, 0x05FA_0004);
            std::thread::sleep(Duration::from_millis(35));
            Ok(json!({
                "status": "reset",
                "halted": halt,
                "backend": "probe-rs-native"
            }))
        })
    }

    pub fn read_core_registers(
        &self,
        preserve_run_state: bool,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            let dhcsr_before = mem
                .read_word_32(DHCSR as u64)
                .map_err(|e| format!("Read DHCSR failed: {e}"))?;
            let was_halted = (dhcsr_before & DHCSR_S_HALT) != 0;
            if !was_halted {
                mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN | DHCSR_C_HALT)
                    .map_err(|e| format!("Halt for core_regs failed: {e}"))?;
                for _ in 0..40 {
                    let v = mem
                        .read_word_32(DHCSR as u64)
                        .map_err(|e| format!("Poll DHCSR failed: {e}"))?;
                    if (v & DHCSR_S_HALT) != 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            let reg_defs: &[(&str, u32)] = &[
                ("R0", 0), ("R1", 1), ("R2", 2), ("R3", 3), ("R4", 4), ("R5", 5), ("R6", 6),
                ("R7", 7), ("R8", 8), ("R9", 9), ("R10", 10), ("R11", 11), ("R12", 12),
                ("SP", 13), ("LR", 14), ("PC", 15), ("xPSR", 16), ("MSP", 17), ("PSP", 18),
                ("CONTROL_PRIMASK", 20),
            ];
            let mut regs_hex = serde_json::Map::new();
            let mut regs_raw = serde_json::Map::new();
            for &(name, sel) in reg_defs {
                let val = read_core_reg_raw(mem, sel)?;
                regs_hex.insert(name.into(), json!(format!("0x{val:08X}")));
                regs_raw.insert(name.into(), json!(val));
            }
            if preserve_run_state && !was_halted {
                let _ = mem.write_word_32(DHCSR as u64, DBGKEY | DHCSR_C_DEBUGEN);
            }
            Ok(json!({
                "registers": regs_hex,
                "raw": regs_raw,
                "was_halted": was_halted,
                "backend": "probe-rs-native"
            }))
        })
    }

    pub fn set_breakpoint(
        &self,
        address: u32,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            let fp_ctrl = mem
                .read_word_32(FP_CTRL as u64)
                .map_err(|e| format!("Read FP_CTRL failed: {e}"))?;
            let rev = (fp_ctrl >> 28) & 0xF;
            let num_code = (((fp_ctrl >> 12) & 0x7) << 4) | ((fp_ctrl >> 4) & 0xF);
            if num_code == 0 {
                return Err("Target Cortex-M FPB reports 0 code comparators".into());
            }
            // Enable FPB (KEY=1 | ENABLE=1)
            mem.write_word_32(FP_CTRL as u64, 0x3)
                .map_err(|e| format!("Enable FP_CTRL failed: {e}"))?;
            let comp_val = if rev >= 1 {
                // FPBv2: full 31-bit address match + ENABLE bit 0
                (address & !1) | 1
            } else {
                // FPBv1: REPLACE [31:30] = 01 (lower halfword) or 10 (upper halfword), COMP [28:2]
                let replace = if (address & 2) != 0 { 2u32 << 30 } else { 1u32 << 30 };
                replace | (address & 0x1FFF_FFFC) | 1
            };
            for idx in 0..num_code {
                let comp_addr = FP_COMP0 + idx * 4;
                let cur = mem.read_word_32(comp_addr as u64).unwrap_or(0);
                if (cur & 1) == 0 || (cur & !1) == (comp_val & !1) {
                    mem.write_word_32(comp_addr as u64, comp_val)
                        .map_err(|e| format!("Write FP_COMP[{idx}] failed: {e}"))?;
                    return Ok(json!({
                        "status": "set",
                        "address": format!("0x{address:08X}"),
                        "comparator": idx,
                        "fpb_rev": rev,
                        "backend": "probe-rs-native"
                    }));
                }
            }
            Err(format!(
                "All {num_code} Cortex-M hardware breakpoints are occupied; clear one first"
            ))
        })
    }

    pub fn clear_breakpoint(
        &self,
        address: Option<u32>,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Value, String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            let fp_ctrl = mem
                .read_word_32(FP_CTRL as u64)
                .map_err(|e| format!("Read FP_CTRL failed: {e}"))?;
            let num_code = (((fp_ctrl >> 12) & 0x7) << 4) | ((fp_ctrl >> 4) & 0xF);
            let mut cleared = 0u32;
            for idx in 0..num_code {
                let comp_addr = FP_COMP0 + idx * 4;
                let cur = mem.read_word_32(comp_addr as u64).unwrap_or(0);
                if (cur & 1) == 0 {
                    continue;
                }
                let matches = match address {
                    None => true,
                    Some(a) => (cur & 0x1FFF_FFFC) == (a & 0x1FFF_FFFC),
                };
                if matches {
                    let _ = mem.write_word_32(comp_addr as u64, 0);
                    cleared += 1;
                }
            }
            Ok(json!({
                "status": "cleared",
                "cleared_count": cleared,
                "backend": "probe-rs-native"
            }))
        })
    }

    pub fn read_scb_fault_regs(
        &self,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<[u32; 6], String> {
        self.with_mem(swd_khz, probe_id, |mem| {
            let mut words = [0u32; 6];
            mem.read_32(CFSR as u64, &mut words)
                .map_err(|e| format!("Read SCB fault registers failed: {e}"))?;
            Ok(words)
        })
    }

    pub fn sample_pc_raw(
        &self,
        count: usize,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Vec<u32>, String> {
        let n = count.clamp(1, 5000);
        self.with_mem(swd_khz, probe_id, |mem| {
            // Enable TRCENA in DEMCR so DWT_PCSR provides non-intrusive live PC samples
            let demcr = mem.read_word_32(DEMCR as u64).unwrap_or(0);
            let _ = mem.write_word_32(DEMCR as u64, demcr | (1 << 24));
            let dwt_ctrl = mem.read_word_32(DWT_CTRL as u64).unwrap_or(0);
            let _ = mem.write_word_32(DWT_CTRL as u64, dwt_ctrl | (1 << 12)); // PCSAMPLENA
            let mut pcs = Vec::with_capacity(n);
            for _ in 0..n {
                if let Ok(pc) = mem.read_word_32(DWT_PCSR as u64) {
                    if pc != 0 && pc != 0xFFFF_FFFF {
                        pcs.push(pc);
                    }
                }
            }
            Ok(pcs)
        })
    }
}

fn read_core_reg_raw(
    mem: &mut dyn probe_rs::architecture::arm::memory::ArmMemoryInterface,
    reg_sel: u32,
) -> Result<u32, String> {
    mem.write_word_32(DCRSR as u64, reg_sel & 0x7F)
        .map_err(|e| format!("Write DCRSR({reg_sel}) failed: {e}"))?;
    for _ in 0..40 {
        let dhcsr = mem
            .read_word_32(DHCSR as u64)
            .map_err(|e| format!("Read DHCSR S_REGRDY failed: {e}"))?;
        if (dhcsr & DHCSR_S_REGRDY) != 0 {
            return mem
                .read_word_32(DCRDR as u64)
                .map_err(|e| format!("Read DCRDR({reg_sel}) failed: {e}"));
        }
    }
    Err(format!("Timeout waiting for DCRSR S_REGRDY on reg {reg_sel}"))
}

pub fn decode_scb_fault_bits(cfsr: u32, hfsr: u32) -> Vec<&'static str> {
    let mut flags = Vec::new();
    const CFSR_BITS: &[(u32, &str)] = &[
        (0, "IACCVIOL"), (1, "DACCVIOL"), (3, "MUNSTKERR"), (4, "MSTKERR"),
        (5, "MLSPERR"), (7, "MMARVALID"), (8, "IBUSERR"), (9, "PRECISERR"),
        (10, "IMPRECISERR"), (11, "UNSTKERR"), (12, "STKERR"), (13, "LSPERR"),
        (15, "BFARVALID"), (16, "UNDEFINSTR"), (17, "INVSTATE"), (18, "INVPC"),
        (19, "NOCP"), (20, "STKOF"), (24, "UNALIGNED"), (25, "DIVBYZERO"),
    ];
    for &(bit, name) in CFSR_BITS {
        if (cfsr & (1 << bit)) != 0 {
            flags.push(name);
        }
    }
    if (hfsr & (1 << 1)) != 0 {
        flags.push("VECTTBL");
    }
    if (hfsr & (1 << 30)) != 0 {
        flags.push("FORCED");
    }
    if (hfsr & (1 << 31)) != 0 {
        flags.push("DEBUGEVT");
    }
    flags
}

pub fn is_cortex_m_exc_return(lr: u32) -> bool {
    (lr & 0xFF00_0000) == 0xFF00_0000 || (lr & 0xFFFF_FFE0) == 0xFFFF_FFE0
}

pub fn dispatch_compact_probe(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let swd_khz = swd_khz_from_args(args);
    let probe_id = probe_id_from_args(args);
    let eng = global();

    match action.as_str() {
        "list" => Ok(eng.list_probes()),
        "read_mem" => {
            let addr = parse_u32_arg(&args["address"])?;
            let count = args["count"].as_u64().unwrap_or(64).clamp(1, 65_536) as usize;
            let fmt = args["format"].as_str().unwrap_or("hexdump");
            let data = eng.read_bytes(addr, count, swd_khz, probe_id)?;
            Ok(format_memory_payload(addr, &data, fmt))
        }
        "batch_read_mem" => {
            let reads = args["reads"]
                .as_array()
                .ok_or("`reads` array required for batch_read_mem")?;
            let fmt = args["format"].as_str().unwrap_or("hexdump");
            let mut results = Vec::with_capacity(reads.len());
            for item in reads {
                let addr = parse_u32_arg(&item["address"])?;
                let count = item["count"].as_u64().unwrap_or(32).clamp(1, 4096) as usize;
                let data = eng.read_bytes(addr, count, swd_khz, probe_id)?;
                let mut entry = format_memory_payload(addr, &data, fmt);
                if let Some(lbl) = item.get("label").and_then(|v| v.as_str()) {
                    entry["label"] = json!(lbl);
                }
                results.push(entry);
            }
            Ok(json!({ "results": results, "count": results.len(), "backend": "probe-rs-native" }))
        }
        "write_mem" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = parse_u32_arg(&args["value"])?;
            eng.write_u32(addr, val, swd_khz, probe_id)?;
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "value": format!("0x{val:08X}"),
                "backend": "probe-rs-native"
            }))
        }
        "write_byte" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = (parse_u64_arg(&args["value"])? & 0xFF) as u8;
            eng.write_bytes(addr, &[val], swd_khz, probe_id)?;
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "value": format!("0x{val:02X}"),
                "backend": "probe-rs-native"
            }))
        }
        "search_mem" => {
            let addr = parse_u32_arg(&args["address"])?;
            let count = args["count"].as_u64().unwrap_or(1024).clamp(1, 65_536) as usize;
            let pat = parse_hex_bytes(
                args["pattern_hex"]
                    .as_str()
                    .ok_or("`pattern_hex` required for search_mem")?,
            )?;
            let data = eng.read_bytes(addr, count, swd_khz, probe_id)?;
            let mut hits = Vec::new();
            if pat.len() <= data.len() {
                for off in 0..=(data.len() - pat.len()) {
                    if &data[off..off + pat.len()] == pat.as_slice() {
                        hits.push(format!("0x{:08X}", addr.wrapping_add(off as u32)));
                        if hits.len() >= 128 {
                            break;
                        }
                    }
                }
            }
            Ok(json!({
                "base_address": format!("0x{addr:08X}"),
                "scanned_bytes": data.len(),
                "matches": hits,
                "count": hits.len(),
                "backend": "probe-rs-native"
            }))
        }
        "read_var" => {
            let elf = args["elf_path"]
                .as_str()
                .or(args["axf_path"].as_str())
                .or(args["file_path"].as_str())
                .ok_or("`elf_path` required for read_var")?;
            let sym = args["symbol_name"]
                .as_str()
                .or(args["symbol"].as_str())
                .ok_or("`symbol_name` required for read_var")?;
            let resolved = symbols::dispatch(
                "resolve_symbol",
                &json!({"file_path": elf, "symbol": sym}),
            )?;
            let addr = resolved["address"].as_u64().ok_or("Missing symbol address")? as u32;
            let sym_size = resolved["size"].as_u64().unwrap_or(4) as usize;
            let vt = args["var_type"].as_str().unwrap_or(match sym_size {
                1 => "u8",
                2 => "u16",
                8 => "u64",
                _ => "u32",
            });
            let len = var_type_byte_len(vt)?;
            let raw = eng.read_bytes(addr, len, swd_khz, probe_id)?;
            let decoded = decode_scalar_value(&raw, vt)?;
            Ok(json!({
                "symbol": sym,
                "address": format!("0x{addr:08X}"),
                "var_type": vt,
                "value": decoded,
                "hex": raw.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "),
                "backend": "probe-rs-native"
            }))
        }
        "read_vars" => {
            let elf = args["elf_path"]
                .as_str()
                .or(args["axf_path"].as_str())
                .or(args["file_path"].as_str())
                .ok_or("`elf_path` required for read_vars")?;
            let syms = args["symbols"]
                .as_array()
                .ok_or("`symbols` array required for read_vars")?;
            let mut results = Vec::with_capacity(syms.len());
            for item in syms {
                let (sym, vt_opt) = if let Some(s) = item.as_str() {
                    (s, None)
                } else {
                    (
                        item["symbol_name"]
                            .as_str()
                            .or(item["symbol"].as_str())
                            .ok_or("Each symbol entry requires symbol_name")?,
                        item["var_type"].as_str(),
                    )
                };
                let mut req = json!({
                    "action": "read_var",
                    "elf_path": elf,
                    "symbol_name": sym,
                    "frequency": args.get("frequency").cloned().unwrap_or(json!(4_000_000)),
                    "probe_id": probe_id,
                });
                if let Some(vt) = vt_opt {
                    req["var_type"] = json!(vt);
                }
                results.push(dispatch_compact_probe(&req)?);
            }
            Ok(json!({ "variables": results, "count": results.len(), "backend": "probe-rs-native" }))
        }
        "write_var" => {
            let elf = args["elf_path"]
                .as_str()
                .or(args["axf_path"].as_str())
                .or(args["file_path"].as_str())
                .ok_or("`elf_path` required for write_var")?;
            let sym = args["symbol_name"]
                .as_str()
                .or(args["symbol"].as_str())
                .ok_or("`symbol_name` required for write_var")?;
            let resolved = symbols::dispatch(
                "resolve_symbol",
                &json!({"file_path": elf, "symbol": sym}),
            )?;
            let addr = resolved["address"].as_u64().ok_or("Missing symbol address")? as u32;
            let sym_size = resolved["size"].as_u64().unwrap_or(4) as usize;
            let vt = args["var_type"].as_str().unwrap_or(match sym_size {
                1 => "u8",
                2 => "u16",
                8 => "u64",
                _ => "u32",
            });
            let bytes = encode_scalar_value(&args["value"], vt)?;
            eng.write_bytes(addr, &bytes, swd_khz, probe_id)?;
            Ok(json!({
                "status": "ok",
                "symbol": sym,
                "address": format!("0x{addr:08X}"),
                "var_type": vt,
                "bytes_written": bytes.len(),
                "backend": "probe-rs-native"
            }))
        }
        "core_regs" => eng.read_core_registers(true, swd_khz, probe_id),
        "halt" => eng.halt(swd_khz, probe_id),
        "resume" => eng.resume(swd_khz, probe_id),
        "step" => {
            let count = args["count"].as_u64().unwrap_or(1) as u32;
            eng.step(count, swd_khz, probe_id)
        }
        "set_breakpoint" => {
            let addr = parse_u32_arg(&args["address"])?;
            eng.set_breakpoint(addr, swd_khz, probe_id)
        }
        "clear_breakpoint" => {
            let addr = args.get("address").and_then(|v| parse_u32_arg(v).ok());
            eng.clear_breakpoint(addr, swd_khz, probe_id)
        }
        "reset" => {
            let halt = args["halt"].as_bool().unwrap_or(false);
            eng.reset(halt, swd_khz, probe_id)
        }
        "backtrace" => {
            let max_depth = args["max_depth"].as_u64().unwrap_or(16).clamp(1, 64) as usize;
            let regs = eng.read_core_registers(true, swd_khz, probe_id)?;
            let pc = regs["raw"]["PC"].as_u64().unwrap_or(0) as u32;
            let lr = regs["raw"]["LR"].as_u64().unwrap_or(0) as u32;
            let sp = regs["raw"]["SP"].as_u64().unwrap_or(0) as u32;
            let elf_path = args["elf_path"]
                .as_str()
                .or(args["axf_path"].as_str())
                .or(args["file_path"].as_str());
            let mut frames = vec![json!({"depth": 0, "pc": format!("0x{pc:08X}"), "role": "current_pc"})];
            if is_cortex_m_exc_return(lr) {
                let frame_sp = if (lr & 0x4) != 0 {
                    regs["raw"]["PSP"].as_u64().unwrap_or(sp as u64) as u32
                } else {
                    regs["raw"]["MSP"].as_u64().unwrap_or(sp as u64) as u32
                };
                if let Ok(stk) = eng.read_bytes(frame_sp, 32, swd_khz, probe_id) {
                    let exc_lr = u32::from_le_bytes(stk[20..24].try_into().unwrap());
                    let exc_pc = u32::from_le_bytes(stk[24..28].try_into().unwrap());
                    frames.push(json!({"depth": 1, "pc": format!("0x{exc_pc:08X}"), "role": "exception_pc"}));
                    frames.push(json!({"depth": 2, "pc": format!("0x{:08X}", exc_lr & !1), "role": "exception_lr"}));
                }
            } else if lr != 0 && lr != 0xFFFF_FFFF {
                frames.push(json!({"depth": 1, "pc": format!("0x{:08X}", lr & !1), "role": "lr"}));
            }
            // Scan stack for likely Thumb return addresses (odd addresses in Flash/RAM code space)
            if sp >= 0x2000_0000 && frames.len() < max_depth {
                if let Ok(stk) = eng.read_bytes(sp, 256, swd_khz, probe_id) {
                    for chunk in stk.chunks_exact(4) {
                        if frames.len() >= max_depth {
                            break;
                        }
                        let w = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        if (w & 1) == 1 && (w < 0x2000_0000 || (0x0800_0000..0x1000_0000).contains(&w)) && w > 0x100 {
                            let addr = w & !1;
                            let hex = format!("0x{addr:08X}");
                            if !frames.iter().any(|f| f["pc"] == hex) {
                                frames.push(json!({"depth": frames.len(), "pc": hex, "role": "stack_scan"}));
                            }
                        }
                    }
                }
            }
            if let Some(elf) = elf_path {
                if let Ok(funcs) = symbols::dispatch(
                    "parse_firmware_functions",
                    &json!({"file_path": elf, "max_results": 10000}),
                ) {
                    if let Some(arr) = funcs["functions"].as_array() {
                        for frame in &mut frames {
                            if let Ok(addr) = parse_u32_arg(&frame["pc"]) {
                                if let Some(hit) = arr.iter().find(|f| {
                                    let start = f["raw_address"].as_u64().unwrap_or(0) as u32;
                                    let sz = f["size"].as_u64().unwrap_or(0).max(2) as u32;
                                    addr >= start && addr < start.saturating_add(sz)
                                }) {
                                    frame["function"] = hit["name"].clone();
                                }
                            }
                        }
                    }
                }
            }
            Ok(json!({
                "frames": frames,
                "registers": regs["registers"],
                "backend": "probe-rs-native"
            }))
        }
        "capture_lcd" => {
            let addr = parse_u32_arg(&args["address"])?;
            let width = args["width"].as_u64().unwrap_or(128) as usize;
            let height = args["height"].as_u64().unwrap_or(64) as usize;
            let pfmt = args["pixel_format"].as_str().unwrap_or("rgb565");
            let byte_len = match pfmt.to_ascii_lowercase().as_str() {
                "mono" | "mono1bit" => (width * height).div_ceil(8),
                "rgb888" => width * height * 3,
                _ => width * height * 2,
            };
            let mut raw = Vec::with_capacity(byte_len);
            let mut off = 0usize;
            while off < byte_len {
                let chunk_len = (byte_len - off).min(4096);
                let chunk = eng.read_bytes(addr.wrapping_add(off as u32), chunk_len, swd_khz, probe_id)?;
                raw.extend_from_slice(&chunk);
                off += chunk_len;
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
            pixels::render(&json!({
                "width": width,
                "height": height,
                "pixel_format": pfmt,
                "data_b64": b64
            }))
        }
        "dump" => {
            let addr = parse_u32_arg(&args["address"])?;
            let count = args["count"].as_u64().ok_or("`count` required for dump")? as usize;
            let path = PathBuf::from(
                args["file_path"]
                    .as_str()
                    .ok_or("`file_path` required for dump")?,
            );
            let mut out = Vec::with_capacity(count);
            let mut off = 0usize;
            while off < count {
                let chunk_len = (count - off).min(4096);
                let chunk = eng.read_bytes(addr.wrapping_add(off as u32), chunk_len, swd_khz, probe_id)?;
                out.extend_from_slice(&chunk);
                off += chunk_len;
            }
            std::fs::write(&path, &out).map_err(|e| format!("Write dump file failed: {e}"))?;
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "bytes_dumped": out.len(),
                "file_path": path.to_string_lossy(),
                "backend": "probe-rs-native"
            }))
        }
        "load" => {
            let addr = parse_u32_arg(&args["address"])?;
            let path = PathBuf::from(
                args["file_path"]
                    .as_str()
                    .ok_or("`file_path` required for load")?,
            );
            let data = std::fs::read(&path).map_err(|e| format!("Read load file failed: {e}"))?;
            let mut off = 0usize;
            while off < data.len() {
                let end = (off + 4096).min(data.len());
                eng.write_bytes(addr.wrapping_add(off as u32), &data[off..end], swd_khz, probe_id)?;
                off = end;
            }
            Ok(json!({
                "status": "ok",
                "address": format!("0x{addr:08X}"),
                "bytes_loaded": data.len(),
                "file_path": path.to_string_lossy(),
                "backend": "probe-rs-native"
            }))
        }
        other => Err(format!("Unknown hil_probe action: {other}")),
    }
}

pub fn dispatch_legacy_probe(method: &str, args: &Value) -> Result<Value, String> {
    let mut mapped = args.as_object().cloned().unwrap_or_default();
    let action = match method {
        "list_probes" => "list",
        "read_memory" => "read_mem",
        "write_memory" => "write_mem",
        "write_memory_byte" => "write_byte",
        "read_core_registers" => "core_regs",
        "reset_target" => "reset",
        "dump_memory_to_file" => "dump",
        "load_file_to_memory" => "load",
        "capture_lcd_framebuffer" => "capture_lcd",
        "write_memory_16" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = (parse_u64_arg(&args["value"])? & 0xFFFF) as u16;
            global().write_bytes(addr, &val.to_le_bytes(), swd_khz_from_args(args), probe_id_from_args(args))?;
            return Ok(json!({"status": "ok", "address": format!("0x{addr:08X}"), "value": format!("0x{val:04X}"), "backend": "probe-rs-native"}));
        }
        "write_memory_64" => {
            let addr = parse_u32_arg(&args["address"])?;
            let val = parse_u64_arg(&args["value"])?;
            global().write_bytes(addr, &val.to_le_bytes(), swd_khz_from_args(args), probe_id_from_args(args))?;
            return Ok(json!({"status": "ok", "address": format!("0x{addr:08X}"), "value": format!("0x{val:016X}"), "backend": "probe-rs-native"}));
        }
        _ => return Err(format!("Unsupported legacy probe method: {method}")),
    };
    mapped.insert("action".into(), json!(action));
    dispatch_compact_probe(&Value::Object(mapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hexdump_scalar_codec_and_scb_fault_decoder_work_pure_rust() {
        let dump = format_hexdump(0x2000_0000, b"HELLO_HIL\x00\x01\x02");
        assert!(dump.contains("20000000: 48 45 4C 4C 4F 5F 48 49  4C 00 01 02"));
        assert!(dump.contains("|HELLO_HIL...|"));

        let f_bytes = encode_scalar_value(&json!(3.25), "f32").unwrap();
        assert_eq!(decode_scalar_value(&f_bytes, "f32").unwrap().as_f64().unwrap(), 3.25);

        let i_bytes = encode_scalar_value(&json!(-420), "i16").unwrap();
        assert_eq!(decode_scalar_value(&i_bytes, "i16").unwrap().as_i64().unwrap(), -420);

        let flags = decode_scb_fault_bits((1 << 16) | (1 << 9) | (1 << 15), 1 << 30);
        assert!(flags.contains(&"UNDEFINSTR"));
        assert!(flags.contains(&"PRECISERR"));
        assert!(flags.contains(&"BFARVALID"));
        assert!(flags.contains(&"FORCED"));
        assert!(is_cortex_m_exc_return(0xFFFF_FFFD));
        assert!(!is_cortex_m_exc_return(0x0800_1234));
    }
}
