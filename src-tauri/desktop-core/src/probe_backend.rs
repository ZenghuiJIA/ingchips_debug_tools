use crate::daemon::DaemonClient;
use base64::Engine as _;
use probe_rs::architecture::arm::{dp::DpAddress, ArmProbeInterface, FullyQualifiedApAddress};
use probe_rs::probe::{list::Lister, WireProtocol};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Standardized transient prefix returned when Live Watch / background polling yields to an
/// exclusive SWD operation (flash, erase, HardFault, or MCP lease). Views should keep streaming
/// active and retry automatically once `is_live_watch_paused()` clears instead of aborting.
pub const SWD_PAUSED_PREFIX: &str = "SWD_PAUSED_TRANSIENT:";

pub fn is_swd_paused_error(err: &str) -> bool {
    err.starts_with(SWD_PAUSED_PREFIX)
}

/// Pure-Rust SHA-256 hex digest matching Python `hashlib.sha256(str(unique_id).encode()).hexdigest()`
/// in `src-tauri/daemon/probe_lease.py` for cross-process `%TEMP%/ai-hil-probe-leases/<sha256>.lock`.
pub(crate) fn sha256_hex(input: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bytes = input.as_bytes();
    let bit_len = (bytes.len() as u64) * 8;
    let mut msg = bytes.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let o = i * 4;
            w[i] = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{:08x}", word));
    }
    out
}

/// Cross-process OS byte-range / flock lease compatible with `daemon/probe_lease.py` (`%TEMP%/ai-hil-probe-leases`).
pub struct CrossProcessProbeLease {
    file: File,
}

impl CrossProcessProbeLease {
    pub fn try_acquire(unique_id: &str) -> Result<Self, String> {
        let folder = std::env::temp_dir().join("ai-hil-probe-leases");
        let _ = fs::create_dir_all(&folder);
        let lock_path = folder.join(format!("{}.lock", sha256_hex(unique_id)));
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("无法打开探针跨进程锁文件 {}: {}", lock_path.display(), e))?;
        if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
            let _ = file.write_all(b"0");
            let _ = file.flush();
        }
        #[cfg(windows)]
        {
            use std::mem::zeroed;
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };
            use windows_sys::Win32::System::IO::OVERLAPPED;

            unsafe {
                let mut overlapped: OVERLAPPED = zeroed();
                let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
                let ok = LockFileEx(
                    handle,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped,
                );
                if ok == 0 {
                    return Err(format!(
                        "SWD 探针 `{}` 正被另一进程 (PyOCD / 外部 MCP) 占用，请稍后重试",
                        unique_id
                    ));
                }
            }
        }
        Ok(Self { file })
    }
}

impl Drop for CrossProcessProbeLease {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use std::mem::zeroed;
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
            use windows_sys::Win32::System::IO::OVERLAPPED;

            unsafe {
                let mut overlapped: OVERLAPPED = zeroed();
                let handle = self.file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
                let _ = UnlockFileEx(handle, 0, 1, 0, &mut overlapped);
            }
        }
    }
}

/// Configurable SWD Debug Probe Backend Mode (selectable in Advanced Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum DebugBackendMode {
    /// Full PyOCD backend (upgraded with Persistent Session Pool + read_memory_block32).
    PyOcd = 0,
    /// Hybrid Compatibility Mode:
    /// - High-speed SWD memory read / continuous streaming / native RTT via Rust `probe-rs` (ARM MEM-AP).
    /// - Flash programming / CMSIS-Pack operations automatically release native probe and hand off to PyOCD daemon.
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
            Self::ProbeRsHybrid => "双轨并行：原生 Rust probe-rs 直连 SWD MEM-AP、免驱动 RTT 与 CMSIS-Pack .FLM 原生烧录；未匹配芯片自动回退 PyOCD",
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

impl ProbeSummary {
    /// Stable ID string suitable for passing as `probe_id` to both PyOCD and probe-rs.
    pub fn probe_id(&self) -> String {
        self.serial_number
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.identifier.clone())
    }
}

#[derive(Debug, Clone, Default)]
pub struct SwdFlashOptions {
    pub probe_id: Option<String>,
    pub target_override: Option<String>,
    pub swd_khz: Option<u32>,
    pub pack_path: Option<String>,
    pub after_flash: Option<String>,
    pub base_address: Option<u32>,
}

struct ExclusiveSwdGuard<'a> {
    mgr: &'a DebugProbeManager,
}

impl<'a> ExclusiveSwdGuard<'a> {
    fn acquire(mgr: &'a DebugProbeManager, reason: &str) -> Self {
        mgr.pause_live_watch(reason);
        Self { mgr }
    }
}

impl Drop for ExclusiveSwdGuard<'_> {
    fn drop(&mut self) {
        if self.mgr.mode() == DebugBackendMode::ProbeRsHybrid {
            self.mgr.release_daemon_probe_pool();
        }
        self.mgr.resume_live_watch();
    }
}

struct PersistentArmHandle {
    iface: Box<dyn ArmProbeInterface>,
    speed_khz: u32,
    probe_key: Option<String>,
    last_used: Instant,
    _lease: CrossProcessProbeLease,
}

/// Native SEGGER RTT Control Block state discovered via ARM MEM-AP.
#[derive(Debug, Clone)]
pub struct NativeRttBlock {
    pub cb_address: u32,
    pub max_up: u32,
    pub max_down: u32,
    pub up_buf_addr: u32,
    pub up_buf_size: u32,
    pub down_cb_offset: u32,
    pub down_buf_addr: u32,
    pub down_buf_size: u32,
}

impl NativeRttBlock {
    /// Byte offset of `aDown[0]` inside `SEGGER_RTT_CB`:
    /// 16B `acID` + 4B `MaxNumUpBuffers` + 4B `MaxNumDownBuffers` + `MaxNumUpBuffers * 24B`.
    pub fn calc_down_cb_offset(max_up: u32) -> u32 {
        24u32.saturating_add(max_up.saturating_mul(24))
    }
}

const PROBE_RS_IDLE_TTL: Duration = Duration::from_secs(15);

/// RAII guard that pauses GPUI Live Watch / polling loops while an exclusive SWD operation
/// (flash, erase, HardFault, or external MCP call) owns the USB probe.
pub struct SwdExclusiveGuard {
    manager: Arc<DebugProbeManager>,
}

impl Drop for SwdExclusiveGuard {
    fn drop(&mut self) {
        if self.manager.mode() == DebugBackendMode::ProbeRsHybrid {
            self.manager.release_daemon_probe_pool();
        }
        self.manager.release_exclusive_slot();
    }
}

pub struct DebugProbeManager {
    mode: AtomicU8,
    daemon: Arc<DaemonClient>,
    probe_rs_handle: Arc<Mutex<Option<PersistentArmHandle>>>,
    exclusive_depth: AtomicUsize,
    exclusive_label: Mutex<Option<String>>,
    exclusive_since: Mutex<Option<Instant>>,
    selected_probe_id: Mutex<Option<String>>,
    rtt_block: Mutex<Option<NativeRttBlock>>,
    rtt_active: AtomicBool,
}

impl DebugProbeManager {
    pub fn new(daemon: Arc<DaemonClient>) -> Self {
        let probe_rs_handle: Arc<Mutex<Option<PersistentArmHandle>>> = Arc::new(Mutex::new(None));
        // Background idle-TTL reaper holding only a Weak reference so it exits cleanly on Drop.
        let handle_weak = Arc::downgrade(&probe_rs_handle);
        std::thread::Builder::new()
            .name("probe-rs-idle-reaper".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(3));
                let Some(handle_ref) = handle_weak.upgrade() else {
                    break;
                };
                if let Ok(mut guard) = handle_ref.lock() {
                    if let Some(h) = guard.as_ref() {
                        if h.last_used.elapsed() >= PROBE_RS_IDLE_TTL {
                            *guard = None;
                        }
                    }
                };
            })
            .ok();

        Self {
            mode: AtomicU8::new(DebugBackendMode::PyOcd as u8),
            daemon,
            probe_rs_handle,
            exclusive_depth: AtomicUsize::new(0),
            exclusive_label: Mutex::new(None),
            exclusive_since: Mutex::new(None),
            selected_probe_id: Mutex::new(None),
            rtt_block: Mutex::new(None),
            rtt_active: AtomicBool::new(false),
        }
    }

    pub fn mode(&self) -> DebugBackendMode {
        DebugBackendMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: DebugBackendMode) {
        let prev = self.mode();
        if prev != mode {
            self.drop_native_handle_only();
            if mode == DebugBackendMode::ProbeRsHybrid {
                // Ensure Python daemon releases any warm `_PersistentProbePool` WinUSB session first!
                self.release_daemon_probe_pool();
            }
            self.mode.store(mode as u8, Ordering::SeqCst);
        }
    }

    /// Ask running Python `hil-daemon` to release `_PersistentProbePool` so `probe-rs` never collides on WinUSB.
    /// Does not spawn `hil-daemon` if it is not currently running.
    pub fn release_daemon_probe_pool(&self) {
        if self.daemon.is_running() {
            let _ = self.daemon.call_tool_with_timeout(
                "release_probe_pool",
                json!({}),
                Duration::from_secs(2),
            );
        }
    }

    /// Execute a Python daemon SWD tool under RAII exclusive ownership and release Python probe pool
    /// afterwards when `ProbeRsHybrid` is active.
    pub fn call_daemon_swd_tool(
        self: &Arc<Self>,
        label: impl Into<String>,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let _guard = self.enter_exclusive_operation(label);
        self.daemon.call_tool(tool_name, args)
    }

    pub fn set_selected_probe_id(&self, probe_id: Option<String>) {
        let normalized = probe_id.and_then(|s| {
            let t = s.trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        let mut guard = self
            .selected_probe_id
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *guard != normalized {
            *guard = normalized;
            drop(guard);
            self.drop_native_handle_only();
            if self.mode() == DebugBackendMode::ProbeRsHybrid {
                self.release_daemon_probe_pool();
            }
        }
    }

    pub fn selected_probe_id(&self) -> Option<String> {
        self.selected_probe_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_native_rtt_active(&self) -> bool {
        self.rtt_active.load(Ordering::Acquire)
    }

    pub fn is_live_watch_paused(&self) -> bool {
        if self.exclusive_depth.load(Ordering::SeqCst) == 0 {
            return false;
        }
        // Auto-expire stale external MCP leases (>300s) so a crashed client cannot wedge Live Watch forever
        let expired = {
            let since = self
                .exclusive_since
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            since
                .map(|t| t.elapsed() > Duration::from_secs(300))
                .unwrap_or(false)
        };
        if expired {
            self.exclusive_depth.store(0, Ordering::SeqCst);
            *self.exclusive_label.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.exclusive_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return false;
        }
        true
    }

    fn paused_err(&self) -> String {
        let reason = self
            .active_exclusive_operation()
            .unwrap_or_else(|| "SWD 独占任务".into());
        format!("{} SWD 探针正处于独占操作状态 ({})，暂缓读写", SWD_PAUSED_PREFIX, reason)
    }

    pub fn active_exclusive_operation(&self) -> Option<String> {
        if !self.is_live_watch_paused() {
            return None;
        }
        self.exclusive_label
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Acquire exclusive SWD ownership (pauses Live Watch loops and drops any open probe-rs handle
    /// without destroying active Native RTT metadata).
    pub fn enter_exclusive_operation(
        self: &Arc<Self>,
        label: impl Into<String>,
    ) -> SwdExclusiveGuard {
        self.pause_live_watch(label);
        SwdExclusiveGuard {
            manager: Arc::clone(self),
        }
    }

    pub fn pause_live_watch(&self, label: impl Into<String>) {
        // Increment exclusive_depth FIRST (SeqCst), THEN lock probe_rs_handle and drop it so no
        // concurrent reader can pass the locked `is_live_watch_paused()` check (zero TOCTOU!).
        self.exclusive_depth.fetch_add(1, Ordering::SeqCst);
        *self.exclusive_label.lock().unwrap_or_else(|e| e.into_inner()) = Some(label.into());
        *self.exclusive_since.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.drop_native_handle_only();
    }

    pub fn resume_live_watch(&self) {
        if self.mode() == DebugBackendMode::ProbeRsHybrid {
            self.release_daemon_probe_pool();
        }
        self.release_exclusive_slot();
    }

    fn release_exclusive_slot(&self) {
        let mut cur = self.exclusive_depth.load(Ordering::SeqCst);
        let prev = loop {
            let next = cur.saturating_sub(1);
            match self.exclusive_depth.compare_exchange_weak(
                cur,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(p) => break p,
                Err(actual) => cur = actual,
            }
        };
        if prev <= 1 {
            *self.exclusive_label.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.exclusive_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    fn drop_native_handle_only(&self) {
        if let Ok(mut guard) = self.probe_rs_handle.lock() {
            *guard = None;
        }
    }

    /// Release cached `probe-rs` handle when idle, NEVER killing an active Native SEGGER RTT session!
    /// (Call `stop_native_rtt()` explicitly to terminate RTT.)
    pub fn release_native_probe(&self) {
        if self.is_native_rtt_active() && !self.is_live_watch_paused() {
            return;
        }
        self.drop_native_handle_only();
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
                Self::parse_pyocd_probe_list(&val)
            }
        }
    }

    fn parse_pyocd_probe_list(val: &Value) -> Result<Vec<ProbeSummary>, String> {
        let arr = if let Some(a) = val.as_array() {
            a
        } else if let Some(a) = val.get("probes").and_then(|v| v.as_array()) {
            a
        } else if let Some(s) = val.as_str() {
            if let Ok(Value::Array(parsed)) = serde_json::from_str::<Value>(s) {
                return Self::parse_pyocd_probe_list(&Value::Array(parsed));
            }
            return Ok(Vec::new());
        } else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let unique_id = item
                .get("unique_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let desc = item
                .get("description")
                .or_else(|| item.get("product_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("SWD Probe")
                .to_string();
            let label = item
                .get("type_label")
                .and_then(|v| v.as_str())
                .unwrap_or("PyOCD")
                .to_string();
            if !unique_id.is_empty() || !desc.is_empty() {
                out.push(ProbeSummary {
                    identifier: desc,
                    serial_number: if unique_id.is_empty() {
                        None
                    } else {
                        Some(unique_id)
                    },
                    vid_pid: label,
                    backend: "pyocd",
                });
            }
        }
        Ok(out)
    }

    fn effective_probe_id(&self, explicit: Option<&str>) -> Option<String> {
        explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.selected_probe_id())
    }

    /// High-speed SWD memory read using the configured backend.
    pub fn read_memory(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
    ) -> Result<MemoryReadResult, String> {
        self.read_memory_for_probe(address, count, swd_khz, None)
    }

    pub fn read_memory_for_probe(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<MemoryReadResult, String> {
        if count == 0 || count > 4096 {
            return Err("单次读取字节数必须在 1..=4096 之间".into());
        }
        if (address as u64)
            .checked_add(count as u64)
            .map_or(true, |end| end > 0x1_0000_0000)
        {
            return Err(format!(
                "内存读取区间 0x{:08X} + {} 超出 32 位地址空间",
                address, count
            ));
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                self.read_memory_probe_rs(address, count, swd_khz, eff_probe.as_deref())
            }
            DebugBackendMode::PyOcd => {
                self.read_memory_pyocd_fast(address, count, swd_khz, eff_probe.as_deref())
            }
        }
    }

    /// Coalesced batch memory read for high-speed ELF Live Watch:
    /// merges nearby addresses (gap <= 256 bytes, merged block <= 1024 bytes) into a single
    /// SWD MEM-AP block read to maximize sampling rate (1 kHz+).
    pub fn read_memory_batch(
        &self,
        regions: &[(u32, usize)],
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, String> {
        if regions.is_empty() {
            return Ok(Vec::new());
        }
        let mut indexed: Vec<(usize, u32, usize)> = regions
            .iter()
            .enumerate()
            .map(|(idx, &(addr, len))| (idx, addr, len))
            .collect();
        indexed.sort_by_key(|&(_, addr, _)| addr);

        // Coalesce sorted regions into contiguous reads
        let mut groups: Vec<(u32, usize, Vec<(usize, u32, usize)>)> = Vec::new();
        for (idx, addr, len) in indexed {
            if len == 0 || len > 4096 {
                return Err(format!("非法批量读取长度 {} (0x{:08X})", len, addr));
            }
            let end_u64 = (addr as u64) + (len as u64);
            if end_u64 > 0x1_0000_0000 {
                return Err(format!("地址越界溢出: 0x{:08X} + {}", addr, len));
            }
            let is_ram_addr = (0x1000_0000..0x4000_0000).contains(&addr);
            if let Some(last) = groups.last_mut() {
                let last_is_ram = (0x1000_0000..0x4000_0000).contains(&last.0);
                let last_end = (last.0 as u64) + (last.1 as u64);
                let gap = (addr as u64).saturating_sub(last_end);
                let new_end = last_end.max(end_u64);
                let new_len = (new_end - last.0 as u64) as usize;
                // Only coalesce across RAM gaps; never bridge MMIO/peripheral space (>= 0x4000_0000)
                if is_ram_addr && last_is_ram && gap <= 256 && new_len <= 1024 {
                    last.1 = new_len;
                    last.2.push((idx, addr, len));
                    continue;
                }
            }
            groups.push((addr, len, vec![(idx, addr, len)]));
        }

        let mut results = vec![Vec::new(); regions.len()];
        for (base, total_len, members) in groups {
            let aligned_base = base & !3;
            let aligned_end = ((base as u64 + total_len as u64 + 3) & !3).min(0x1_0000_0000);
            let aligned_len = (aligned_end - aligned_base as u64) as usize;
            let (read_base, read_len) = if aligned_len <= 4096 {
                (aligned_base, aligned_len)
            } else {
                (base, total_len)
            };
            let res = self.read_memory_for_probe(read_base, read_len, swd_khz, probe_id)?;
            for (orig_idx, addr, len) in members {
                let off = (addr - read_base) as usize;
                if off + len <= res.bytes.len() {
                    results[orig_idx] = res.bytes[off..off + len].to_vec();
                } else {
                    return Err(format!("批量读取长度不足: 0x{:08X}", addr));
                }
            }
        }
        Ok(results)
    }

    /// Atomic aligned 16-bit halfword write (`CSW.SIZE = Halfword` / `target.write16`) preventing torn writes.
    pub fn write_memory_u16(
        &self,
        address: u32,
        value: u16,
        swd_khz: u32,
    ) -> Result<&'static str, String> {
        self.write_memory_u16_for_probe(address, value, swd_khz, None)
    }

    pub fn write_memory_u16_for_probe(
        &self,
        address: u32,
        value: u16,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<&'static str, String> {
        if address % 2 != 0 {
            return Err("16-bit 写入要求地址 2 字节对齐".into());
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let mut guard = self
                    .probe_rs_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.is_live_watch_paused() {
                    *guard = None;
                    return Err(self.paused_err());
                }
                Self::ensure_probe_rs_handle(&mut guard, swd_khz, eff_probe.as_deref(), true)?;
                let handle = guard.as_mut().unwrap();
                handle.last_used = Instant::now();
                let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
                let res = (|| -> Result<(), String> {
                    let mut mem = handle
                        .iface
                        .memory_interface(&ap)
                        .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;
                    mem.write_word_16(address as u64, value)
                        .map_err(|e| format!("probe-rs write_word_16 失败: {}", e))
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
                let mut args = json!({
                    "address": format!("0x{:08X}", address),
                    "value": value,
                    "frequency": (swd_khz as u64) * 1000
                });
                if let Some(ref pid) = eff_probe {
                    args["probe_id"] = json!(pid);
                }
                match self.daemon.call_tool("write_memory_16", args) {
                    Ok(_) => Ok("pyocd"),
                    Err(e)
                        if e.contains("Method not found")
                            || e.contains("Unknown tool")
                            || e.contains("not allowed") =>
                    {
                        let le = value.to_le_bytes();
                        for (i, b) in le.into_iter().enumerate() {
                            let mut b_args = json!({
                                "address": format!("0x{:08X}", address + i as u32),
                                "value": b,
                                "frequency": (swd_khz as u64) * 1000
                            });
                            if let Some(ref pid) = eff_probe {
                                b_args["probe_id"] = json!(pid);
                            }
                            self.daemon.call_tool("write_memory_byte", b_args)?;
                        }
                        Ok("pyocd")
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// High-speed SWD 32-bit word write using the configured backend.
    pub fn write_memory_u32(
        &self,
        address: u32,
        value: u32,
        swd_khz: u32,
    ) -> Result<&'static str, String> {
        self.write_memory_u32_for_probe(address, value, swd_khz, None)
    }

    pub fn write_memory_u32_for_probe(
        &self,
        address: u32,
        value: u32,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<&'static str, String> {
        if address % 4 != 0 {
            return Err("32-bit 写入要求地址 4 字节对齐".into());
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let mut guard = self
                    .probe_rs_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.is_live_watch_paused() {
                    *guard = None;
                    return Err(self.paused_err());
                }
                Self::ensure_probe_rs_handle(&mut guard, swd_khz, eff_probe.as_deref(), true)?;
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
                let mut args = json!({
                    "address": format!("0x{:08X}", address),
                    "value": format!("0x{:08X}", value),
                    "frequency": (swd_khz as u64) * 1000
                });
                if let Some(pid) = eff_probe {
                    args["probe_id"] = json!(pid);
                }
                self.daemon.call_tool("write_memory", args)?;
                Ok("pyocd")
            }
        }
    }

    /// Coalesced 64-bit aligned word-pair write (`write_32(&[lo, hi])` / `write_memory_64`).
    pub fn write_memory_u64(
        &self,
        address: u32,
        value: u64,
        swd_khz: u32,
    ) -> Result<&'static str, String> {
        self.write_memory_u64_for_probe(address, value, swd_khz, None)
    }

    pub fn write_memory_u64_for_probe(
        &self,
        address: u32,
        value: u64,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<&'static str, String> {
        if address % 4 != 0 {
            return Err("64-bit 写入要求地址 4 字节对齐".into());
        }
        if (address as u64) + 8 > 0x1_0000_0000 {
            return Err(format!("64-bit 写入区间 0x{:08X} + 8 超出 32 位地址空间", address));
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        let lo = (value & 0xFFFF_FFFF) as u32;
        let hi = (value >> 32) as u32;
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let mut guard = self
                    .probe_rs_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.is_live_watch_paused() {
                    *guard = None;
                    return Err(self.paused_err());
                }
                Self::ensure_probe_rs_handle(&mut guard, swd_khz, eff_probe.as_deref(), true)?;
                let handle = guard.as_mut().unwrap();
                handle.last_used = Instant::now();
                let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
                let res = (|| -> Result<(), String> {
                    let mut mem = handle
                        .iface
                        .memory_interface(&ap)
                        .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;
                    mem.write_32(address as u64, &[lo, hi])
                        .map_err(|e| format!("probe-rs write_32(64-bit) 失败: {}", e))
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
                let mut args = json!({
                    "address": format!("0x{:08X}", address),
                    "value": format!("0x{:016X}", value),
                    "frequency": (swd_khz as u64) * 1000
                });
                if let Some(ref pid) = eff_probe {
                    args["probe_id"] = json!(pid);
                }
                match self.daemon.call_tool("write_memory_64", args) {
                    Ok(_) => Ok("pyocd"),
                    Err(e)
                        if e.contains("Method not found")
                            || e.contains("Unknown tool")
                            || e.contains("not allowed") =>
                    {
                        self.write_memory_u32_for_probe(address, lo, swd_khz, eff_probe.as_deref())?;
                        self.write_memory_u32_for_probe(
                            address + 4,
                            hi,
                            swd_khz,
                            eff_probe.as_deref(),
                        )
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Write arbitrary 1/2/4/8-byte scalar or buffer directly to target RAM, automatically promoting
    /// aligned 16/32/64-bit scalars to atomic bus-width MEM-AP writes.
    pub fn write_memory_bytes_for_probe(
        &self,
        address: u32,
        data: &[u8],
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<&'static str, String> {
        if data.is_empty() || data.len() > 256 {
            return Err("写入字节数必须在 1..=256 之间".into());
        }
        if (address as u64)
            .checked_add(data.len() as u64)
            .map_or(true, |end| end > 0x1_0000_0000)
        {
            return Err(format!(
                "写入区间 0x{:08X} + {} 超出 32 位地址空间",
                address,
                data.len()
            ));
        }
        if data.len() == 2 && address % 2 == 0 {
            let hw = u16::from_le_bytes([data[0], data[1]]);
            return self.write_memory_u16_for_probe(address, hw, swd_khz, probe_id);
        }
        if data.len() == 4 && address % 4 == 0 {
            let word = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
            return self.write_memory_u32_for_probe(address, word, swd_khz, probe_id);
        }
        if data.len() == 8 && address % 4 == 0 {
            let qword = u64::from_le_bytes(data[0..8].try_into().unwrap());
            return self.write_memory_u64_for_probe(address, qword, swd_khz, probe_id);
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        match self.mode() {
            DebugBackendMode::ProbeRsHybrid => {
                let mut guard = self
                    .probe_rs_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.is_live_watch_paused() {
                    *guard = None;
                    return Err(self.paused_err());
                }
                Self::ensure_probe_rs_handle(&mut guard, swd_khz, eff_probe.as_deref(), true)?;
                let handle = guard.as_mut().unwrap();
                handle.last_used = Instant::now();
                let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
                let res = (|| -> Result<(), String> {
                    let mut mem = handle
                        .iface
                        .memory_interface(&ap)
                        .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;
                    if address % 4 == 0 && data.len() % 4 == 0 {
                        let words: Vec<u32> = data
                            .chunks_exact(4)
                            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                            .collect();
                        mem.write_32(address as u64, &words)
                            .map_err(|e| format!("probe-rs write_32 失败: {}", e))
                    } else {
                        mem.write_8(address as u64, data)
                            .map_err(|e| format!("probe-rs write_8 失败: {}", e))
                    }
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
                let mut offset = 0usize;
                while offset < data.len() {
                    let cur_addr = address
                        .checked_add(offset as u32)
                        .ok_or_else(|| format!("地址溢出 (已写入 {}/{} 字节)", offset, data.len()))?;
                    if cur_addr % 4 == 0 && (data.len() - offset) >= 4 {
                        let word = u32::from_le_bytes([
                            data[offset],
                            data[offset + 1],
                            data[offset + 2],
                            data[offset + 3],
                        ]);
                        let mut args = json!({
                            "address": format!("0x{:08X}", cur_addr),
                            "value": format!("0x{:08X}", word),
                            "frequency": (swd_khz as u64) * 1000
                        });
                        if let Some(ref pid) = eff_probe {
                            args["probe_id"] = json!(pid);
                        }
                        self.daemon.call_tool("write_memory", args).map_err(|e| {
                            format!(
                                "写入失败（已写入 {}/{} 字节，地址 0x{:08X}）: {}",
                                offset,
                                data.len(),
                                cur_addr,
                                e
                            )
                        })?;
                        offset += 4;
                    } else if cur_addr % 2 == 0 && (data.len() - offset) >= 2 {
                        let hw = u16::from_le_bytes([data[offset], data[offset + 1]]);
                        self.write_memory_u16_for_probe(
                            cur_addr,
                            hw,
                            swd_khz,
                            eff_probe.as_deref(),
                        )
                        .map_err(|e| {
                            format!(
                                "写入失败（已写入 {}/{} 字节，地址 0x{:08X}）: {}",
                                offset,
                                data.len(),
                                cur_addr,
                                e
                            )
                        })?;
                        offset += 2;
                    } else {
                        let mut args = json!({
                            "address": format!("0x{:08X}", cur_addr),
                            "value": data[offset],
                            "frequency": (swd_khz as u64) * 1000
                        });
                        if let Some(ref pid) = eff_probe {
                            args["probe_id"] = json!(pid);
                        }
                        self.daemon.call_tool("write_memory_byte", args).map_err(|e| {
                            format!(
                                "写入失败（已写入 {}/{} 字节，地址 0x{:08X}）: {}",
                                offset,
                                data.len(),
                                cur_addr,
                                e
                            )
                        })?;
                        offset += 1;
                    }
                }
                Ok("pyocd")
            }
        }
    }

    /// Flash download uses PyOCD with full options (releases probe-rs & pauses Live Watch).
    pub fn flash_firmware(&self, path: &str) -> Result<Value, String> {
        self.flash_firmware_with_options(path, &SwdFlashOptions::default())
    }

    pub fn flash_firmware_with_options(
        &self,
        path: &str,
        opts: &SwdFlashOptions,
    ) -> Result<Value, String> {
        let _guard = ExclusiveSwdGuard::acquire(self, "SWD 固件烧录中");
        let eff_probe = self.effective_probe_id(opts.probe_id.as_deref());
        let target_str = opts
            .target_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let pack_str = opts
            .pack_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // In ProbeRsHybrid mode, prefer pure-Rust probe-rs + CMSIS-Pack .FLM flashing when supported;
        // fall back seamlessly to PyOCD daemon if target has no registered FLM or user selects PyOcd mode.
        if self.mode() == DebugBackendMode::ProbeRsHybrid {
            if let Some(t) = target_str {
                if hil_runtime::native_flash::supports_target(t, pack_str).is_some() {
                    self.drop_native_handle_only();
                    let req = hil_runtime::native_flash::NativeFlashRequest {
                        file_path: Some(path.to_string()),
                        target_name: t.to_string(),
                        pack_path: pack_str.map(str::to_string),
                        probe_id: eff_probe,
                        swd_khz: opts.swd_khz.unwrap_or(4000).clamp(100, 12_000),
                        base_address: opts.base_address.map(|a| a as u64),
                        verify: true,
                        after_flash: opts
                            .after_flash
                            .clone()
                            .unwrap_or_else(|| "reset".into()),
                    };
                    return hil_runtime::native_flash::flash_firmware_native(&req);
                }
            }
        }

        let mut args = json!({ "file_path": path });
        if let Some(pid) = eff_probe {
            args["probe_id"] = json!(pid);
        }
        if let Some(t) = target_str {
            args["target_override"] = json!(t);
        }
        if let Some(khz) = opts.swd_khz.filter(|&k| k > 0) {
            args["frequency"] = json!((khz as u64) * 1000);
        }
        if let Some(pack) = pack_str {
            args["pack_path"] = json!(pack);
        }
        if let Some(after) = opts.after_flash.as_deref().filter(|s| !s.trim().is_empty()) {
            args["after_flash"] = json!(after);
        }
        if let Some(base) = opts.base_address {
            args["offset"] = json!(format!("0x{:08X}", base));
        }
        self.daemon.call_tool("flash_firmware", args)
    }

    pub fn erase_flash(&self, opts: &SwdFlashOptions) -> Result<Value, String> {
        let _guard = ExclusiveSwdGuard::acquire(self, "SWD 全片擦除中");
        let eff_probe = self.effective_probe_id(opts.probe_id.as_deref());
        let target_str = opts
            .target_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let pack_str = opts
            .pack_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if self.mode() == DebugBackendMode::ProbeRsHybrid {
            if let Some(t) = target_str {
                if hil_runtime::native_flash::supports_target(t, pack_str).is_some() {
                    self.drop_native_handle_only();
                    let req = hil_runtime::native_flash::NativeFlashRequest {
                        file_path: None,
                        target_name: t.to_string(),
                        pack_path: pack_str.map(str::to_string),
                        probe_id: eff_probe,
                        swd_khz: opts.swd_khz.unwrap_or(4000).clamp(100, 12_000),
                        base_address: None,
                        verify: false,
                        after_flash: "none".into(),
                    };
                    return hil_runtime::native_flash::erase_flash_native(&req);
                }
            }
        }

        let mut args = json!({});
        if let Some(pid) = eff_probe {
            args["probe_id"] = json!(pid);
        }
        if let Some(t) = target_str {
            args["target_override"] = json!(t);
        }
        if let Some(khz) = opts.swd_khz.filter(|&k| k > 0) {
            args["frequency"] = json!((khz as u64) * 1000);
        }
        if let Some(pack) = pack_str {
            args["pack_path"] = json!(pack);
        }
        self.daemon.call_tool("erase_flash", args)
    }

    pub fn reset_target(&self, halt: bool, opts: &SwdFlashOptions) -> Result<Value, String> {
        let _guard =
            ExclusiveSwdGuard::acquire(self, if halt { "SWD 复位并挂起" } else { "SWD 复位" });
        let mut args = json!({ "halt": halt });
        if let Some(pid) = self.effective_probe_id(opts.probe_id.as_deref()) {
            args["probe_id"] = json!(pid);
        }
        if let Some(t) = opts
            .target_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            args["target_override"] = json!(t);
        }
        if let Some(khz) = opts.swd_khz.filter(|&k| k > 0) {
            args["frequency"] = json!((khz as u64) * 1000);
        }
        if let Some(pack) = opts.pack_path.as_deref().filter(|s| !s.trim().is_empty()) {
            args["pack_path"] = json!(pack);
        }
        self.daemon.call_tool("reset_target", args)
    }

    pub fn diagnose_hardfault(
        &self,
        probe_id: Option<&str>,
        target_override: Option<&str>,
        axf_path: Option<&str>,
    ) -> Result<Value, String> {
        let _guard = ExclusiveSwdGuard::acquire(self, "HardFault 现场抓取中");
        let mut args = json!({});
        if let Some(pid) = self.effective_probe_id(probe_id) {
            args["probe_id"] = json!(pid);
        }
        if let Some(t) = target_override.filter(|s| !s.trim().is_empty()) {
            args["target_override"] = json!(t);
        }
        if let Some(p) = axf_path.filter(|s| !s.trim().is_empty()) {
            args["axf_path"] = json!(p);
        }
        self.daemon.call_tool("diagnose_hardfault", args)
    }

    /// Scan target SRAM over SWD MEM-AP for the `"SEGGER RTT"` control block (native, zero external server).
    pub fn discover_native_rtt(
        &self,
        ram_start: u32,
        ram_size: u32,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<NativeRttBlock, String> {
        const MAGIC16: &[u8; 16] = b"SEGGER RTT\0\0\0\0\0\0";
        const OVERLAP: u32 = 16;
        let eff_probe = self.effective_probe_id(probe_id);
        let chunk_len = 4096usize;
        let mut off = 0u32;
        while off < ram_size {
            let cur_addr = ram_start.saturating_add(off);
            let cur_len = ((ram_size - off) as usize).min(chunk_len);
            let res =
                self.read_memory_for_probe(cur_addr, cur_len, swd_khz, eff_probe.as_deref())?;
            let mut search_from = 0usize;
            while search_from + MAGIC16.len() <= res.bytes.len() {
                let Some(rel) = res.bytes[search_from..]
                    .windows(MAGIC16.len())
                    .position(|w| w == MAGIC16)
                else {
                    break;
                };
                let pos = search_from + rel;
                search_from = pos + 1;
                let Some(cb_addr) = cur_addr.checked_add(pos as u32) else {
                    continue;
                };
                if cb_addr % 4 != 0 {
                    continue;
                }
                let Ok(hdr) =
                    self.read_memory_for_probe(cb_addr, 48, swd_khz, eff_probe.as_deref())
                else {
                    continue;
                };
                if hdr.bytes.len() < 48 || &hdr.bytes[0..16] != MAGIC16 {
                    continue;
                }
                let u32_hdr = |o: usize| -> u32 {
                    u32::from_le_bytes([
                        hdr.bytes[o],
                        hdr.bytes[o + 1],
                        hdr.bytes[o + 2],
                        hdr.bytes[o + 3],
                    ])
                };
                let max_up = u32_hdr(16);
                let max_down = u32_hdr(20);
                if max_up == 0 || max_up > 16 || max_down > 16 {
                    continue;
                }
                let up_buf_addr = u32_hdr(28);
                let up_buf_size = u32_hdr(32);
                if up_buf_addr == 0 || up_buf_size == 0 || up_buf_size > 1024 * 1024 {
                    continue;
                }
                let down_cb_offset = NativeRttBlock::calc_down_cb_offset(max_up);
                let (down_buf_addr, down_buf_size) = if max_down > 0 {
                    match self.read_memory_for_probe(
                        cb_addr.saturating_add(down_cb_offset),
                        24,
                        swd_khz,
                        eff_probe.as_deref(),
                    ) {
                        Ok(down_desc) if down_desc.bytes.len() >= 12 => {
                            let d_addr = u32::from_le_bytes([
                                down_desc.bytes[4],
                                down_desc.bytes[5],
                                down_desc.bytes[6],
                                down_desc.bytes[7],
                            ]);
                            let d_size = u32::from_le_bytes([
                                down_desc.bytes[8],
                                down_desc.bytes[9],
                                down_desc.bytes[10],
                                down_desc.bytes[11],
                            ]);
                            if d_addr != 0 && d_size >= 2 && d_size <= 1024 * 1024 {
                                (d_addr, d_size)
                            } else {
                                (0, 0)
                            }
                        }
                        _ => (0, 0),
                    }
                } else {
                    (0, 0)
                };
                let block = NativeRttBlock {
                    cb_address: cb_addr,
                    max_up,
                    max_down,
                    up_buf_addr,
                    up_buf_size,
                    down_cb_offset,
                    down_buf_addr,
                    down_buf_size,
                };
                *self.rtt_block.lock().unwrap_or_else(|e| e.into_inner()) = Some(block.clone());
                self.rtt_active.store(true, Ordering::Release);
                return Ok(block);
            }
            if cur_len < chunk_len {
                break;
            }
            off = off.saturating_add((chunk_len as u32).saturating_sub(OVERLAP));
        }
        Err(format!(
            "在 SRAM 0x{:08X}..0x{:08X} 未扫描到有效的 SEGGER RTT 控制块",
            ram_start,
            ram_start.saturating_add(ram_size)
        ))
    }

    /// Poll available bytes from discovered SEGGER RTT Up Channel 0.
    pub fn poll_native_rtt(&self, swd_khz: u32, probe_id: Option<&str>) -> Result<Vec<u8>, String> {
        if self.is_live_watch_paused() {
            return Ok(Vec::new());
        }
        let block = self
            .rtt_block
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "原生 RTT 尚未初始化".to_string())?;
        let eff_probe = self.effective_probe_id(probe_id);
        let up_wr_addr = block
            .cb_address
            .checked_add(36)
            .ok_or("RTT Up WrOff 地址溢出")?;
        let up_rd_addr = block
            .cb_address
            .checked_add(40)
            .ok_or("RTT Up RdOff 地址溢出")?;
        let offs = match self.read_memory_for_probe(up_wr_addr, 8, swd_khz, eff_probe.as_deref()) {
            Ok(r) => r,
            Err(e) if is_swd_paused_error(&e) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        if offs.bytes.len() < 8 {
            return Ok(Vec::new());
        }
        let wr_off =
            u32::from_le_bytes([offs.bytes[0], offs.bytes[1], offs.bytes[2], offs.bytes[3]]);
        let rd_off =
            u32::from_le_bytes([offs.bytes[4], offs.bytes[5], offs.bytes[6], offs.bytes[7]]);
        if wr_off == rd_off || wr_off >= block.up_buf_size || rd_off >= block.up_buf_size {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if wr_off > rd_off {
            let count = ((wr_off - rd_off) as usize).min(4096);
            let read_addr = block
                .up_buf_addr
                .checked_add(rd_off)
                .ok_or("RTT Up 缓冲区地址溢出")?;
            let chunk =
                self.read_memory_for_probe(read_addr, count, swd_khz, eff_probe.as_deref())?;
            out.extend_from_slice(&chunk.bytes);
            let new_rd = rd_off
                .checked_add(chunk.bytes.len() as u32)
                .ok_or("RTT RdOff 溢出")?;
            self.write_memory_u32_for_probe(up_rd_addr, new_rd, swd_khz, eff_probe.as_deref())?;
        } else {
            let tail = ((block.up_buf_size - rd_off) as usize).min(4096);
            let read_addr = block
                .up_buf_addr
                .checked_add(rd_off)
                .ok_or("RTT Up 缓冲区地址溢出")?;
            let c1 = self.read_memory_for_probe(read_addr, tail, swd_khz, eff_probe.as_deref())?;
            out.extend_from_slice(&c1.bytes);
            let mut new_rd = rd_off
                .checked_add(c1.bytes.len() as u32)
                .ok_or("RTT RdOff 溢出")?
                % block.up_buf_size;
            if new_rd == 0 && wr_off > 0 && out.len() < 4096 {
                let head = (wr_off as usize).min(4096 - out.len());
                let c2 = self.read_memory_for_probe(
                    block.up_buf_addr,
                    head,
                    swd_khz,
                    eff_probe.as_deref(),
                )?;
                out.extend_from_slice(&c2.bytes);
                new_rd = c2.bytes.len() as u32;
            }
            self.write_memory_u32_for_probe(up_rd_addr, new_rd, swd_khz, eff_probe.as_deref())?;
        }
        Ok(out)
    }

    /// Write bytes into discovered SEGGER RTT Down Channel 0.
    pub fn write_native_rtt(
        &self,
        data: &[u8],
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<usize, String> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.is_live_watch_paused() {
            return Err(self.paused_err());
        }
        let block = self
            .rtt_block
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "原生 RTT 尚未初始化".to_string())?;
        if block.down_buf_addr == 0
            || block.down_buf_size < 2
            || block.down_buf_size > 1024 * 1024
        {
            return Err("目标固件未配置有效的 RTT Down Channel 0".into());
        }
        let eff_probe = self.effective_probe_id(probe_id);
        let down_wr_addr = block
            .cb_address
            .saturating_add(block.down_cb_offset)
            .saturating_add(12);
        let offs = self.read_memory_for_probe(down_wr_addr, 8, swd_khz, eff_probe.as_deref())?;
        if offs.bytes.len() < 8 {
            return Err("RTT DownBuffer 指针读取不完整".into());
        }
        let wr_off =
            u32::from_le_bytes([offs.bytes[0], offs.bytes[1], offs.bytes[2], offs.bytes[3]]);
        let rd_off =
            u32::from_le_bytes([offs.bytes[4], offs.bytes[5], offs.bytes[6], offs.bytes[7]]);
        if wr_off >= block.down_buf_size || rd_off >= block.down_buf_size {
            return Err("RTT DownBuffer 指针异常".into());
        }
        let free_space = if rd_off > wr_off {
            (rd_off - wr_off - 1) as usize
        } else {
            (block.down_buf_size - wr_off + rd_off - 1) as usize
        };
        let to_write = data.len().min(free_space).min(256);
        if to_write == 0 {
            return Err("目标 RTT DownBuffer 已满".into());
        }
        let first_len = to_write.min((block.down_buf_size - wr_off) as usize);
        let write_addr = block
            .down_buf_addr
            .checked_add(wr_off)
            .ok_or("RTT Down 缓冲区地址溢出")?;
        self.write_memory_bytes_for_probe(
            write_addr,
            &data[..first_len],
            swd_khz,
            eff_probe.as_deref(),
        )?;
        let mut new_wr = wr_off
            .checked_add(first_len as u32)
            .ok_or("RTT WrOff 溢出")?
            % block.down_buf_size;
        if first_len < to_write {
            let rem = to_write - first_len;
            self.write_memory_bytes_for_probe(
                block.down_buf_addr,
                &data[first_len..to_write],
                swd_khz,
                eff_probe.as_deref(),
            )?;
            new_wr = rem as u32;
        }
        self.write_memory_u32_for_probe(down_wr_addr, new_wr, swd_khz, eff_probe.as_deref())?;
        Ok(to_write)
    }

    /// Explicitly terminate active native SEGGER RTT session state and release native handle if idle.
    pub fn stop_native_rtt(&self) {
        self.rtt_active.store(false, Ordering::Release);
        *self.rtt_block.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn ensure_probe_rs_handle(
        guard: &mut Option<PersistentArmHandle>,
        swd_khz: u32,
        probe_id: Option<&str>,
        strict_multi_probe: bool,
    ) -> Result<(), String> {
        let needs_open = match guard.as_ref() {
            None => true,
            Some(h) => h.speed_khz != swd_khz || h.probe_key.as_deref() != probe_id,
        };
        if !needs_open {
            return Ok(());
        }
        *guard = None;
        let lister = Lister::new();
        let probes = lister.list_all();
        if probes.is_empty() {
            return Err("probe-rs 未检测到 SWD 调试探针 (DAPLink / J-Link / ST-Link)".into());
        }
        let probe_info = if let Some(wanted) = probe_id {
            if let Some(exact) = probes.iter().position(|p| {
                p.serial_number.as_deref() == Some(wanted) || p.identifier == wanted
            }) {
                probes.into_iter().nth(exact).unwrap()
            } else {
                let partial: Vec<_> = probes
                    .into_iter()
                    .filter(|p| {
                        p.serial_number
                            .as_deref()
                            .map(|s| s.contains(wanted))
                            .unwrap_or(false)
                    })
                    .collect();
                if partial.len() == 1 {
                    partial.into_iter().next().unwrap()
                } else if partial.len() > 1 {
                    return Err(format!(
                        "探针标识 '{}' 匹配到 {} 个设备，请指定完整序列号",
                        wanted,
                        partial.len()
                    ));
                } else {
                    return Err(format!("未找到指定 SWD 探针: {}", wanted));
                }
            }
        } else if probes.len() > 1 && strict_multi_probe {
            return Err(format!(
                "检测到 {} 个 SWD 探针，为防止误操作，请先在界面中选择目标探针后再执行",
                probes.len()
            ));
        } else if probes.len() > 1 {
            return Err(format!(
                "检测到 {} 个 SWD 探针，请先明确指定目标探针 (probe_id)",
                probes.len()
            ));
        } else {
            probes.into_iter().next().unwrap()
        };

        // Acquire cross-process `%TEMP%/ai-hil-probe-leases/<sha256>.lock` BEFORE opening USB!
        let lease_key = probe_info
            .serial_number
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&probe_info.identifier);
        let lease = CrossProcessProbeLease::try_acquire(lease_key)?;

        let mut probe = probe_info
            .open()
            .map_err(|e| format!("probe-rs 打开探针失败: {}", e))?;
        let _ = probe.select_protocol(WireProtocol::Swd);
        let _ = probe.set_speed(swd_khz.clamp(100, 12_000));
        let iface = probe
            .try_into_arm_interface()
            .map_err(|(_, e)| format!("探针不支持 ARM SWD 接口: {}", e))?;
        let initialized = iface
            .initialize_unspecified(DpAddress::Default)
            .map_err(|(_, e)| format!("SWD 初始化失败: {}", e))?;
        let _ = initialized.current_debug_port();
        *guard = Some(PersistentArmHandle {
            iface: initialized,
            speed_khz: swd_khz,
            probe_key: probe_id.map(str::to_string),
            last_used: Instant::now(),
            _lease: lease,
        });
        Ok(())
    }

    fn read_memory_pyocd_fast(
        &self,
        address: u32,
        count: usize,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<MemoryReadResult, String> {
        let t0 = Instant::now();
        let mut args = json!({
            "address": format!("0x{:08X}", address),
            "count": count,
            "frequency": (swd_khz.clamp(100, 12_000) as u64) * 1000,
            "compact": true
        });
        if let Some(pid) = probe_id {
            args["probe_id"] = json!(pid);
        }
        let resp = self.daemon.call_tool("read_memory", args)?;

        let result_obj = resp.get("result").unwrap_or(&resp);
        let bytes = if let Some(b64) = result_obj.get("bytes_b64").and_then(|v| v.as_str()) {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("Base64 解码失败: {}", e))?
        } else if let Some(arr) = result_obj.get("bytes").and_then(|v| v.as_array()) {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                let n = v
                    .as_u64()
                    .filter(|&x| x <= 255)
                    .ok_or_else(|| "PyOCD 返回非法字节值".to_string())?;
                out.push(n as u8);
            }
            out
        } else {
            return Err(format!("PyOCD 返回数据缺少字节载荷: {}", resp));
        };
        if bytes.len() != count {
            return Err(format!(
                "PyOCD 内存返回长度不符（期望 {} B，实际 {} B）",
                count,
                bytes.len()
            ));
        }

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
        probe_id: Option<&str>,
    ) -> Result<MemoryReadResult, String> {
        let t0 = Instant::now();
        let mut guard = self
            .probe_rs_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Re-check exclusive pause state INSIDE `probe_rs_handle.lock()` to eliminate TOCTOU!
        if self.is_live_watch_paused() {
            *guard = None;
            return Err(self.paused_err());
        }
        Self::ensure_probe_rs_handle(&mut guard, swd_khz, probe_id, false)?;

        let handle = guard.as_mut().unwrap();
        handle.last_used = Instant::now();
        let ap = FullyQualifiedApAddress::v1_with_default_dp(0);
        let read_result = (|| -> Result<Vec<u8>, String> {
            let mut mem = handle
                .iface
                .memory_interface(&ap)
                .map_err(|e| format!("获取 ARM MEM-AP 失败: {}", e))?;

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
    fn backend_mode_switches_cleanly_and_parses_pyocd_probes() {
        let daemon = Arc::new(DaemonClient::new());
        let mgr = DebugProbeManager::new(daemon);
        assert_eq!(mgr.mode(), DebugBackendMode::PyOcd);
        mgr.set_mode(DebugBackendMode::ProbeRsHybrid);
        assert_eq!(mgr.mode(), DebugBackendMode::ProbeRsHybrid);
        assert_eq!(mgr.mode().short_badge(), "probe-rs Hybrid");
        mgr.set_mode(DebugBackendMode::PyOcd);
        assert_eq!(mgr.mode(), DebugBackendMode::PyOcd);

        assert!(DebugProbeManager::parse_pyocd_probe_list(&json!([]))
            .unwrap()
            .is_empty());
        let parsed = DebugProbeManager::parse_pyocd_probe_list(&json!([
            {"unique_id": "0d28:0204:1234", "description": "DAPLink", "type_label": "CMSIS-DAP"}
        ]))
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].probe_id(), "0d28:0204:1234");
    }

    #[test]
    fn exclusive_guard_pauses_returns_transient_marker_and_preserves_rtt_session() {
        let mgr = Arc::new(DebugProbeManager::new(Arc::new(DaemonClient::new())));
        mgr.rtt_active.store(true, Ordering::Release);
        *mgr.rtt_block.lock().unwrap() = Some(NativeRttBlock {
            cb_address: 0x2000_0000,
            max_up: 1,
            max_down: 1,
            up_buf_addr: 0x2000_0100,
            up_buf_size: 1024,
            down_cb_offset: 48,
            down_buf_addr: 0x2000_0500,
            down_buf_size: 256,
        });
        // Stopping Live Watch / Memory Stream must NOT destroy active Native RTT session
        mgr.release_native_probe();
        assert!(mgr.is_native_rtt_active());
        assert!(mgr.rtt_block.lock().unwrap().is_some());

        {
            let _g = mgr.enter_exclusive_operation("flashing");
            assert!(mgr.is_live_watch_paused());
            let err = mgr.read_memory(0x2000_0000, 16, 4000).unwrap_err();
            assert!(is_swd_paused_error(&err), "expected transient pause prefix, got {}", err);
            // RTT metadata survives exclusive yield
            assert!(mgr.is_native_rtt_active());
        }
        assert!(!mgr.is_live_watch_paused());
        mgr.stop_native_rtt();
        assert!(!mgr.is_native_rtt_active());
    }

    #[test]
    fn cross_process_probe_lease_matches_python_sha256_and_enforces_exclusion() {
        // Known SHA-256 vector for "abc"
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let probe_key = format!("rust-unit-probe-{}", std::process::id());
        let l1 = CrossProcessProbeLease::try_acquire(&probe_key).unwrap();
        #[cfg(windows)]
        assert!(CrossProcessProbeLease::try_acquire(&probe_key).is_err());
        drop(l1);
        let _l2 = CrossProcessProbeLease::try_acquire(&probe_key).unwrap();
    }

    #[test]
    fn native_rtt_down_cb_offset_accounts_for_max_up_buffers() {
        assert_eq!(NativeRttBlock::calc_down_cb_offset(1), 48);
        assert_eq!(NativeRttBlock::calc_down_cb_offset(3), 96);
        assert_eq!(NativeRttBlock::calc_down_cb_offset(8), 216);
    }
}
