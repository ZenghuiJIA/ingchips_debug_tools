use crate::daemon::DaemonClient;
use base64::Engine as _;
use probe_rs::architecture::arm::{dp::DpAddress, ArmProbeInterface, FullyQualifiedApAddress};
use probe_rs::probe::{list::Lister, WireProtocol};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Configurable SWD Debug Probe Backend Mode (selectable in Advanced Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum DebugBackendMode {
    /// Full PyOCD backend (upgraded with Persistent Session Pool + read_memory_block32).
    PyOcd = 0,
    /// Hybrid Compatibility Mode:
    /// - High-speed SWD memory read / continuous streaming via native Rust `probe-rs` (ARM MEM-AP).
    /// - Flash programming / CMSIS-Pack operations automatically fall back to PyOCD daemon.
    ProbeRsHybrid = 1,
}

impl DebugBackendMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ProbeRsHybrid,
            _ => Self::PyOcd,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PyOcd => "PyOCD (常驻 Session)",
            Self::ProbeRsHybrid => "probe-rs 混合兼容模式",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::PyOcd => "PyOCD Fast",
            Self::ProbeRsHybrid => "probe-rs Hybrid",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::PyOcd => "全功能 PyOCD 后端，已启用常驻探针 Session 池与 32-bit 块读取，兼容全部 CMSIS-Pack / Flash 烧录算法",
            Self::ProbeRsHybrid => "原生 Rust probe-rs 直连 SWD MEM-AP 实现超低延迟连续读内存（零 Python/JSON 开销）；Flash 烧录自动回退 PyOCD",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryReadResult {
    pub address: u32,
    pub bytes: Vec<u8>,
    pub elapsed_ms: f32,
    pub backend_used: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeSummary {
    pub identifier: String,
    pub serial_number: Option<String>,
    pub vid_pid: String,
    pub backend: &'static str,
}

struct PersistentArmHandle {
    iface: Box<dyn ArmProbeInterface>,
    speed_khz: u32,
    last_used: Instant,
}

const PROBE_RS_IDLE_TTL: Duration = Duration::from_secs(15);

pub struct DebugProbeManager {
    mode: AtomicU8,
    daemon: Arc<DaemonClient>,
    probe_rs_handle: Arc<Mutex<Option<PersistentArmHandle>>>,
}

impl DebugProbeManager {
    pub fn new(daemon: Arc<DaemonClient>) -> Self {
        let probe_rs_handle: Arc<Mutex<Option<PersistentArmHandle>>> = Arc::new(Mutex::new(None));
        // Background idle-TTL reaper: releases USB probe handle after 15s inactivity
        // so external MCP agents (Claude/Cursor/Antigravity) can claim the probe without contention.
        let handle_ref = Arc::clone(&probe_rs_handle);
        std::thread::Builder::new()
            .name("probe-rs-idle-reaper".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(3));
                if let Ok(mut guard) = handle_ref.lock() {
                    if let Some(h) = guard.as_ref() {
                        if h.last_used.elapsed() >= PROBE_RS_IDLE_TTL {
                            *guard = None;
                        }
                    }
                }
            })
            .ok();

        Self {
            mode: AtomicU8::new(DebugBackendMode::PyOcd as u8),
            daemon,
            probe_rs_handle,
        }
    }

    pub fn mode(&self) -> DebugBackendMode {
        DebugBackendMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: DebugBackendMode) {
        let prev = self.mode();
        if prev != mode {
            // Release any held USB probe handle so the other backend can claim it cleanly.
            self.release_native_probe();
            self.mode.store(mode as u8, Ordering::Relaxed);
        }
    }

    pub fn release_native_probe(&self) {
        if let Ok(mut guard) = self.probe_rs_handle.lock() {
            *guard = None;
        }
    }

    pub fn list_probes(&self) -> Result<Vec<ProbeSummary>, String> {
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let lister = Lister::new();
                let probes = lister.list_all();
                Ok(probes
                    .into_iter()
                    .map(|p| ProbeSummary {
                        identifier: p.identifier,
                        serial_number: p.serial_number,
                        vid_pid: format!("{:04X}:{:04X}", p.vendor_id, p.product_id),
                        backend: "probe-rs",
                    })
                    .collect())
            }
            DebugBackendMode::PyOcd => {
                let val = self.daemon.call_tool("list_probes", json!({}))?;
                Ok(vec![ProbeSummary {
                    identifier: val.to_string(),
                    serial_number: None,
                    vid_pid: "PyOCD".into(),
                    backend: "pyocd",
                }])
            }
        }
    }

    /// High-speed SWD memory read using the configured backend.
    pub fn read_memory(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
    ) -> Result<MemoryReadResult, String> {
        if count == 0 || count > 4096 {
            return Err("单次读取字节数必须在 1..=4096 之间".into());
        }
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => self.read_memory_probe_rs(address, count, swd_khz),
            DebugBackendMode::PyOcd => self.read_memory_pyocd_fast(address, count, swd_khz),
        }
    }

    /// High-speed SWD 32-bit word write using the configured backend.
    pub fn write_memory_u32(
        &self,
        address: u32,
        value: u32,
        swd_khz: u32,
    ) -> Result<&'static str, String> {
        if address % 4 != 0 {
            return Err("32-bit 写入要求地址 4 字节对齐".into());
        }
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let mut guard = self.probe_rs_handle.lock().unwrap();
                if guard.is_none() {
                    let lister = Lister::new();
                    let probe_info = lister
                        .list_all()
                        .into_iter()
                        .next()
                        .ok_or_else(|| "probe-rs 未检测到 SWD 调试探针".to_string())?;
                    let mut probe = probe_info
                        .open()
                        .map_err(|e| format!("probe-rs 打开探针失败: {}", e))?;
                    let _ = probe.select_protocol(WireProtocol::Swd);
                    let _ = probe.set_speed(swd_khz);
                    let iface = probe
                        .try_into_arm_interface()
                        .map_err(|(_, e)| format!("探针不支持 ARM SWD 接口: {}", e))?;
                    let initialized = iface
                        .initialize_unspecified(DpAddress::Default)
                        .map_err(|(_, e)| format!("SWD 初始化失败: {}", e))?;
                    *guard = Some(PersistentArmHandle {
                        iface: initialized,
                        speed_khz: swd_khz,
                        last_used: Instant::now(),
                    });
                }
                let handle = guard.as_mut().unwrap();
                handle.last_used = Instant::now();
                let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
                let res = (|| -> Result<(), String> {
                    let mut mem = handle
                        .iface
                        .memory_interface(&ap)
                        .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;
                    mem.write_word_32(address as u64, value)
                        .map_err(|e| format!("probe-rs write_word_32 失败: {}", e))
                })();
                match res {
                    Ok(()) => Ok("probe-rs-native"),
                    Err(e) => {
                        *guard = None;
                        Err(e)
                    }
                }
            }
            DebugBackendMode::PyOcd => {
                self.daemon.call_tool(
                    "write_memory",
                    json!({
                        "address": format!("0x{:08X}", address),
                        "value": format!("0x{:08X}", value),
                        "frequency": (swd_khz as u64) * 1000
                    }),
                )?;
                Ok("pyocd")
            }
        }
    }

    /// Flash download always uses PyOCD (Compatibility Mode: probe-rs has no INGChips flash algo).
    pub fn flash_firmware(&self, path: &str) -> Result<Value, String> {
        // Release any active probe-rs USB session before handing over to PyOCD
        self.release_native_probe();
        self.daemon.call_tool("flash_firmware", json!({ "path": path }))
    }

    fn read_memory_pyocd_fast(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
    ) -> Result<MemoryReadResult, String> {
        let t0 = Instant::now();
        let resp = self.daemon.call_tool(
            "read_memory",
            json!({
                "address": format!("0x{:08X}", address),
                "count": count,
                "frequency": (swd_khz as u64) * 1000,
                "compact": true
            }),
        )?;

        let result_obj = resp.get("result").unwrap_or(&resp);
        let bytes = if let Some(b64) = result_obj.get("bytes_b64").and_then(|v| v.as_str()) {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("Base64 解码失败: {}", e))?
        } else if let Some(arr) = result_obj.get("bytes").and_then(|v| v.as_array()) {
            arr.iter()
                .filter_map(|v| v.as_u64().map(|n| n as u8))
                .collect()
        } else {
            return Err(format!("PyOCD 返回数据缺少字节载荷: {}", resp));
        };

        Ok(MemoryReadResult {
            address,
            bytes,
            elapsed_ms: t0.elapsed().as_secs_f32() * 1000.0,
            backend_used: "pyocd-persistent",
        })
    }

    fn read_memory_probe_rs(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
    ) -> Result<MemoryReadResult, String> {
        let t0 = Instant::now();
        let mut guard = self.probe_rs_handle.lock().unwrap();

        // Lazily open & attach persistent ARM SWD interface (zero chip-specific target needed!)
        let needs_open = match guard.as_ref() {
            None => true,
            Some(h) => h.speed_khz != swd_khz,
        };
        if needs_open {
            *guard = None;
            let lister = Lister::new();
            let probes = lister.list_all();
            let probe_info = probes
                .into_iter()
                .next()
                .ok_or_else(|| "probe-rs 未检测到 SWD 调试探针 (DAPLink / J-Link / ST-Link)".to_string())?;
            let mut probe = probe_info
                .open()
                .map_err(|e| format!("probe-rs 打开探针失败: {}", e))?;
            let _ = probe.select_protocol(WireProtocol::Swd);
            let _ = probe.set_speed(swd_khz);
            let iface = probe
                .try_into_arm_interface()
                .map_err(|(_, e)| format!("探针不支持 ARM SWD 接口: {}", e))?;
            let initialized = iface
                .initialize_unspecified(DpAddress::Default)
                .map_err(|(_, e)| format!("SWD 初始化失败: {}", e))?;
            // Verify default MEM-AP (AP #0)
            let _ = initialized.current_debug_port();
            *guard = Some(PersistentArmHandle {
                iface: initialized,
                speed_khz: swd_khz,
                last_used: Instant::now(),
            });
        }

        let handle = guard.as_mut().unwrap();
        handle.last_used = Instant::now();
        let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
        let read_result = (|| -> Result<Vec<u8>, String> {
            let mut mem = handle
                .iface
                .memory_interface(&ap)
                .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;

            // Fast 32-bit aligned block read (4x fewer SWD bus transactions)
            if address % 4 == 0 && count % 4 == 0 {
                let mut words = vec![0u32; count / 4];
                mem.read_32(address as u64, &mut words)
                    .map_err(|e| format!("probe-rs read_32 失败: {}", e))?;
                let mut out = Vec::with_capacity(count);
                for w in words {
                    out.extend_from_slice(&w.to_le_bytes());
                }
                Ok(out)
            } else {
                let mut out = vec![0u8; count];
                mem.read_8(address as u64, &mut out)
                    .map_err(|e| format!("probe-rs read_8 失败: {}", e))?;
                Ok(out)
            }
        })();

        match read_result {
            Ok(bytes) => Ok(MemoryReadResult {
                address,
                bytes,
                elapsed_ms: t0.elapsed().as_secs_f32() * 1000.0,
                backend_used: "probe-rs-native",
            }),
            Err(e) => {
                // Drop broken probe session so next read auto-reconnects
                *guard = None;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_mode_switches_cleanly() {
        let daemon = Arc::new(DaemonClient::new());
        let mgr = DebugProbeManager::new(daemon);
        assert_eq!(mgr.mode(), DebugBackendMode::PyOcd);
        mgr.set_mode(DebugBackendMode::ProbeRsHybrid);
        assert_eq!(mgr.mode(), DebugBackendMode::ProbeRsHybrid);
        assert_eq!(mgr.mode().short_badge(), "probe-rs Hybrid");
        mgr.set_mode(DebugBackendMode::PyOcd);
        assert_eq!(mgr.mode(), DebugBackendMode::PyOcd);
    }
}
