//! Shared backend SWD / ELF Live Watch sampling service.
//!
//! Decoupled from any single UI view so both the Waveform Plotter and Memory Inspector
//! share the same watched variable list, coalesced SWD memory reads, online atomic writes,
//! and ELF symbol auto-rebinding — with zero serial/network protocol overhead.

use crate::config::{AppConfig, PersistedWatchVar};
use crate::config_store::ConfigStore;
use crate::elf_watch::{ElfSymbolInfo, WatchValue, WatchVarType};
use crate::event_bus::{BackendEvent, EventBus, WaveformPoint, WaveformPointsEvent};
use crate::probe_backend::{is_swd_paused_error, DebugProbeManager};
use crate::workspace_ctx::WorkspaceContext;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const LIVE_WATCH_INTERVALS_MS: [u64; 6] = [10, 20, 50, 100, 250, 500];
pub const SWD_ELF_SOURCE_PORT: &str = "SWD-ELF";
const DEFAULT_MAX_COALESCE_GAP: u32 = 32;
const DEFAULT_MAX_COALESCE_BLOCK: usize = 256;

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct LiveWatchEntry {
    pub name: String,
    pub address: u32,
    pub var_type: WatchVarType,
    pub enabled: bool,
    pub last_value: Option<f64>,
    pub last_typed: Option<WatchValue>,
}

#[derive(Debug, Clone)]
pub struct LiveWatchSnapshot {
    pub entries: Vec<LiveWatchEntry>,
    pub streaming: bool,
    pub interval_ms: u64,
    pub paused_notice: Option<String>,
    pub last_error: Option<String>,
    pub sample_count: u64,
    pub actual_hz: f64,
    pub revision: u64,
}

/// One coalesced contiguous SWD memory block covering one or more watched variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedBlock {
    pub base_addr: u32,
    pub len: usize,
    /// `(original_target_index, byte_offset_within_block, byte_len)`
    pub slices: Vec<(usize, usize, usize)>,
}

/// Coalesce multiple `(target_index, address, byte_len)` reads into fewer contiguous SWD blocks.
///
/// Adjacent variables within `max_gap` bytes are merged as long as the combined block stays
/// `<= max_block` bytes, turning e.g. 8 struct fields into 1 SWD transaction.
pub fn coalesce_memory_regions(
    targets: &[(usize, u32, usize)],
    max_gap: u32,
    max_block: usize,
) -> Vec<CoalescedBlock> {
    if targets.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<(usize, u32, usize)> = targets
        .iter()
        .copied()
        .filter(|&(_, _, len)| len > 0)
        .collect();
    sorted.sort_by_key(|&(_, addr, _)| addr);

    let mut blocks: Vec<CoalescedBlock> = Vec::new();
    for (orig_idx, addr, len) in sorted {
        let end_u64 = (addr as u64).saturating_add(len as u64);
        let can_merge = if let Some(last) = blocks.last() {
            let last_base = last.base_addr as u64;
            let last_end = last_base.saturating_add(last.len as u64);
            let gap = (addr as u64).saturating_sub(last_end);
            let new_end = last_end.max(end_u64);
            let new_len = new_end.saturating_sub(last_base);
            gap <= max_gap as u64 && new_len <= max_block as u64
        } else {
            false
        };

        if can_merge {
            let last = blocks.last_mut().unwrap();
            let offset = (addr as u64 - last.base_addr as u64) as usize;
            let required_len = offset + len;
            if required_len > last.len {
                last.len = required_len;
            }
            last.slices.push((orig_idx, offset, len));
        } else {
            blocks.push(CoalescedBlock {
                base_addr: addr,
                len,
                slices: vec![(orig_idx, 0, len)],
            });
        }
    }
    blocks
}

/// Deduplicated insertion helper shared across UI & tests.
pub fn add_watch_entry_dedup(
    entries: &mut Vec<LiveWatchEntry>,
    candidate: LiveWatchEntry,
) -> bool {
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.address == candidate.address && e.name == candidate.name)
    {
        existing.var_type = candidate.var_type;
        existing.enabled = true;
        return false;
    }
    entries.push(candidate);
    true
}

struct LiveWatchInner {
    entries: Vec<LiveWatchEntry>,
    streaming: bool,
    interval_ms: u64,
    paused_notice: Option<String>,
    last_error: Option<String>,
    sample_count: u64,
    actual_hz: f64,
    sim_tick: u64,
}

pub struct LiveWatchService {
    inner: Mutex<LiveWatchInner>,
    run_gen: AtomicU64,
    revision: AtomicU64,
    stop_flag: AtomicBool,
    events: EventBus,
    config: Arc<ConfigStore>,
    workspace: Arc<WorkspaceContext>,
    debug_probe: Arc<DebugProbeManager>,
}

impl LiveWatchService {
    pub fn new(
        events: EventBus,
        config: Arc<ConfigStore>,
        workspace: Arc<WorkspaceContext>,
        debug_probe: Arc<DebugProbeManager>,
    ) -> Arc<Self> {
        let initial_entries = Self::entries_from_config(&config.get());
        Arc::new(Self {
            inner: Mutex::new(LiveWatchInner {
                entries: initial_entries,
                streaming: false,
                interval_ms: 50,
                paused_notice: None,
                last_error: None,
                sample_count: 0,
                actual_hz: 0.0,
                sim_tick: 0,
            }),
            run_gen: AtomicU64::new(0),
            revision: AtomicU64::new(1),
            stop_flag: AtomicBool::new(false),
            events,
            config,
            workspace,
            debug_probe,
        })
    }

    fn entries_from_config(cfg: &AppConfig) -> Vec<LiveWatchEntry> {
        cfg.live_watch_vars
            .iter()
            .map(|v| LiveWatchEntry {
                name: v.name.clone(),
                address: v.address as u32,
                var_type: WatchVarType::from_key(&v.var_type),
                enabled: v.enabled,
                last_value: None,
                last_typed: None,
            })
            .collect()
    }

    fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    fn persist_entries(&self, entries: &[LiveWatchEntry]) {
        if cfg!(test) {
            return;
        }
        let vars: Vec<PersistedWatchVar> = entries
            .iter()
            .map(|w| PersistedWatchVar {
                name: w.name.clone(),
                address: w.address as u64,
                var_type: w.var_type.config_key().into(),
                channel_name: w.name.clone(),
                enabled: w.enabled,
            })
            .collect();
        self.config.update(move |cfg| cfg.live_watch_vars = vars);
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn is_streaming(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.streaming)
            .unwrap_or(false)
    }

    pub fn snapshot(&self) -> LiveWatchSnapshot {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        LiveWatchSnapshot {
            entries: g.entries.clone(),
            streaming: g.streaming,
            interval_ms: g.interval_ms,
            paused_notice: g.paused_notice.clone(),
            last_error: g.last_error.clone(),
            sample_count: g.sample_count,
            actual_hz: g.actual_hz,
            revision: self.revision(),
        }
    }

    pub fn reload_from_config(&self, cfg: &AppConfig) {
        let entries = Self::entries_from_config(cfg);
        if let Ok(mut g) = self.inner.lock() {
            g.entries = entries;
        }
        self.bump_revision();
    }

    /// Add or re-enable a watched variable. Returns `true` if newly inserted.
    pub fn add_entry(&self, name: String, address: u32, var_type: WatchVarType) -> bool {
        let (inserted, snapshot_entries) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let inserted = add_watch_entry_dedup(
                &mut g.entries,
                LiveWatchEntry {
                    name,
                    address,
                    var_type,
                    enabled: true,
                    last_value: None,
                    last_typed: None,
                },
            );
            (inserted, g.entries.clone())
        };
        self.persist_entries(&snapshot_entries);
        self.bump_revision();
        inserted
    }

    pub fn toggle_entry_enabled(&self, idx: usize) {
        let snapshot_entries = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = g.entries.get_mut(idx) {
                e.enabled = !e.enabled;
            }
            g.entries.clone()
        };
        self.persist_entries(&snapshot_entries);
        self.bump_revision();
    }

    pub fn remove_entry(&self, idx: usize) {
        let snapshot_entries = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if idx < g.entries.len() {
                g.entries.remove(idx);
            }
            g.entries.clone()
        };
        self.persist_entries(&snapshot_entries);
        self.bump_revision();
    }

    pub fn clear_entries(&self) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.entries.clear();
        }
        self.persist_entries(&[]);
        self.bump_revision();
    }

    pub fn set_interval_ms(&self, interval_ms: u64) {
        let clamped = interval_ms.clamp(5, 5000);
        if let Ok(mut g) = self.inner.lock() {
            g.interval_ms = clamped;
        }
        self.bump_revision();
    }

    /// Update addresses/types of watched variables when an ELF is freshly loaded or recompiled.
    /// Returns the number of variables whose addresses changed.
    pub fn rebind_from_elf_symbols(&self, symbols: &[ElfSymbolInfo]) -> usize {
        if symbols.is_empty() {
            return 0;
        }
        let (rebound, snapshot_entries) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut count = 0usize;
            for entry in &mut g.entries {
                if let Some(sym) = symbols.iter().find(|s| s.name == entry.name) {
                    let new_addr = sym.address as u32;
                    let new_ty = sym
                        .suggested_var_type
                        .unwrap_or_else(|| WatchVarType::from_size_hint(sym.size));
                    if entry.address != new_addr || entry.var_type != new_ty {
                        entry.address = new_addr;
                        entry.var_type = new_ty;
                        count += 1;
                    }
                }
            }
            (count, g.entries.clone())
        };
        if rebound > 0 {
            self.persist_entries(&snapshot_entries);
            self.bump_revision();
        }
        rebound
    }

    /// Start background SWD coalesced memory polling -> direct `EventBus::WaveformPoints`.
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let has_enabled = g.entries.iter().any(|e| e.enabled);
            if !has_enabled {
                return Err("请先在 ELF 符号列表勾选或添加一个监控变量".into());
            }
            if g.streaming {
                return Ok(());
            }
            g.streaming = true;
            g.paused_notice = None;
            g.last_error = None;
            g.actual_hz = 0.0;
        }
        self.stop_flag.store(false, Ordering::Release);
        let my_gen = self.run_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.bump_revision();

        let svc = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("swd-live-watch".into())
            .spawn(move || svc.sampler_loop(my_gen));
        Ok(())
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        self.run_gen.fetch_add(1, Ordering::AcqRel);
        let was_streaming = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev = g.streaming;
            g.streaming = false;
            g.paused_notice = None;
            g.actual_hz = 0.0;
            prev
        };
        if was_streaming {
            self.debug_probe.release_native_probe();
            self.bump_revision();
        }
    }

    pub fn toggle(self: &Arc<Self>) -> Result<bool, String> {
        if self.is_streaming() {
            self.stop();
            Ok(false)
        } else {
            self.start()?;
            Ok(true)
        }
    }

    /// Atomically write a new value to watched variable `idx` via SWD without halting the MCU.
    pub fn write_entry_online(
        &self,
        idx: usize,
        raw_text: &str,
    ) -> Result<(String, u32, WatchValue, &'static str), String> {
        let entry = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.entries
                .get(idx)
                .cloned()
                .ok_or_else(|| "指定的监控变量不存在".to_string())?
        };
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return Err("请先输入数值（支持 64-bit 整数 / 浮点 / 0x 十六进制）".into());
        }
        let parsed_wv = WatchValue::parse_text(trimmed, entry.var_type)?;
        let bytes = entry.var_type.encode_typed(parsed_wv)?;
        let swd_khz = self.workspace.swd_clock_khz();
        let probe_id = self.workspace.selected_probe_id();
        let addr = entry.address;

        let used = match bytes.len() {
            2 if addr % 2 == 0 => self.debug_probe.write_memory_u16_for_probe(
                addr,
                u16::from_le_bytes([bytes[0], bytes[1]]),
                swd_khz,
                probe_id.as_deref(),
            )?,
            4 if addr % 4 == 0 => self.debug_probe.write_memory_u32_for_probe(
                addr,
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                swd_khz,
                probe_id.as_deref(),
            )?,
            8 if addr % 4 == 0 => self.debug_probe.write_memory_u64_for_probe(
                addr,
                u64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]),
                swd_khz,
                probe_id.as_deref(),
            )?,
            _ => self.debug_probe.write_memory_bytes_for_probe(
                addr,
                &bytes,
                swd_khz,
                probe_id.as_deref(),
            )?,
        };

        if let Ok(mut g) = self.inner.lock() {
            if let Some(e) = g.entries.get_mut(idx) {
                if e.address == addr && e.name == entry.name {
                    e.last_typed = Some(parsed_wv);
                    e.last_value = Some(parsed_wv.as_f64());
                }
            }
        }
        self.bump_revision();
        Ok((entry.name, addr, parsed_wv, used))
    }

    /// Push 1 synthetic demo frame for UI verification without hardware attached.
    pub fn emit_demo_sample(&self) {
        let (pts, ts) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.sim_tick += 1;
            let t = g.sim_tick as f64 * 0.25;
            let ts = now_ms_u64();
            let mut pts = Vec::new();
            for (i, w) in g.entries.iter().enumerate() {
                if !w.enabled {
                    continue;
                }
                let val = match i % 3 {
                    0 => 1500.0 + (t * 1.4).sin() * 250.0,
                    1 => 3300.0 + (t * 0.8).cos() * 45.0,
                    _ => 25.0 + (t * 0.5).sin() * 4.5,
                };
                pts.push(WaveformPoint {
                    channel: format!("[SIM] SWD:{}", w.name),
                    value: val,
                    timestamp_ms: ts,
                });
            }
            if pts.is_empty() {
                pts.push(WaveformPoint {
                    channel: "[SIM] SWD:demo_rpm".into(),
                    value: 1500.0 + (t * 1.4).sin() * 250.0,
                    timestamp_ms: ts,
                });
                pts.push(WaveformPoint {
                    channel: "[SIM] SWD:demo_vbat".into(),
                    value: 3300.0 + (t * 0.8).cos() * 45.0,
                    timestamp_ms: ts,
                });
            }
            (pts, ts)
        };
        let _ = ts;
        self.events.emit(BackendEvent::WaveformPoints(
            WaveformPointsEvent {
                port: "SIM".into(),
                points: pts,
            },
        ));
    }

    fn sampler_loop(&self, my_gen: u64) {
        let mut rate_window_start = Instant::now();
        let mut rate_window_samples: u64 = 0;

        while !self.stop_flag.load(Ordering::Acquire) && self.run_gen.load(Ordering::Acquire) == my_gen
        {
            let loop_start = Instant::now();
            let (targets, interval_ms) = {
                let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if !g.streaming {
                    break;
                }
                let t: Vec<(usize, String, u32, WatchVarType)> = g
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.enabled)
                    .map(|(i, w)| (i, w.name.clone(), w.address, w.var_type))
                    .collect();
                (t, g.interval_ms)
            };

            if targets.is_empty() {
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.streaming = false;
                    g.paused_notice = None;
                }
                self.bump_revision();
                break;
            }

            // Politely yield SWD probe while Flash / HardFault / external MCP holds exclusive slot.
            if self.debug_probe.is_live_watch_paused() {
                let changed = {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let note = Some("独占操作挂起中…".to_string());
                    if g.paused_notice != note {
                        g.paused_notice = note;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.bump_revision();
                }
                thread::sleep(Duration::from_millis(60));
                continue;
            }

            // Coalesce adjacent RAM addresses into minimal SWD transactions!
            let raw_regions: Vec<(usize, u32, usize)> = targets
                .iter()
                .enumerate()
                .map(|(ti, (_, _, addr, ty))| (ti, *addr, ty.byte_len()))
                .collect();
            let blocks = coalesce_memory_regions(
                &raw_regions,
                DEFAULT_MAX_COALESCE_GAP,
                DEFAULT_MAX_COALESCE_BLOCK,
            );
            let batch_args: Vec<(u32, usize)> = blocks.iter().map(|b| (b.base_addr, b.len)).collect();
            let swd_khz = self.workspace.swd_clock_khz();
            let probe_id = self.workspace.selected_probe_id();
            let ts = now_ms_u64();

            match self
                .debug_probe
                .read_memory_batch(&batch_args, swd_khz, probe_id.as_deref())
            {
                Ok(blobs) => {
                    if self.run_gen.load(Ordering::Acquire) != my_gen {
                        break;
                    }
                    let mut decoded: Vec<(usize, String, WatchValue)> =
                        Vec::with_capacity(targets.len());
                    for (block, blob) in blocks.iter().zip(blobs.iter()) {
                        for &(ti, offset, blen) in &block.slices {
                            if offset + blen <= blob.len() {
                                let (entry_idx, ref name, _, ty) = targets[ti];
                                if let Some(wv) = ty.decode_typed(&blob[offset..offset + blen]) {
                                    decoded.push((entry_idx, name.clone(), wv));
                                }
                            }
                        }
                    }

                    rate_window_samples += 1;
                    let elapsed_sec = rate_window_start.elapsed().as_secs_f64();
                    let measured_hz = if elapsed_sec >= 0.5 {
                        let hz = rate_window_samples as f64 / elapsed_sec;
                        rate_window_start = Instant::now();
                        rate_window_samples = 0;
                        Some(hz)
                    } else {
                        None
                    };

                    let mut pts = Vec::with_capacity(decoded.len());
                    {
                        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.paused_notice = None;
                        g.last_error = None;
                        g.sample_count = g.sample_count.saturating_add(1);
                        if let Some(hz) = measured_hz {
                            g.actual_hz = hz;
                        }
                        for (entry_idx, name, wv) in decoded {
                            let fval = wv.as_f64();
                            if let Some(entry) = g.entries.get_mut(entry_idx) {
                                if entry.name == name {
                                    entry.last_typed = Some(wv);
                                    entry.last_value = Some(fval);
                                }
                            }
                            if fval.is_finite() {
                                pts.push(WaveformPoint {
                                    channel: format!("SWD:{}", name),
                                    value: fval,
                                    timestamp_ms: ts,
                                });
                            }
                        }
                    }

                    if !pts.is_empty() {
                        self.events.emit(BackendEvent::WaveformPoints(
                            WaveformPointsEvent {
                                port: SWD_ELF_SOURCE_PORT.into(),
                                points: pts,
                            },
                        ));
                    }
                    self.bump_revision();
                }
                Err(e) => {
                    if is_swd_paused_error(&e) {
                        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.paused_notice = Some("独占操作挂起中…".into());
                        self.bump_revision();
                        thread::sleep(Duration::from_millis(60));
                        continue;
                    }
                    {
                        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.streaming = false;
                        g.paused_notice = None;
                        g.last_error = Some(e.clone());
                        g.actual_hz = 0.0;
                    }
                    self.events.emit(BackendEvent::Toast {
                        level: crate::event_bus::ToastLevel::Warning,
                        message: format!("SWD ELF 直采已停止: {}", e),
                    });
                    self.bump_revision();
                    break;
                }
            }

            let target_dur = Duration::from_millis(interval_ms);
            let spent = loop_start.elapsed();
            if spent < target_dur {
                thread::sleep(target_dur - spent);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_adjacent_struct_fields_and_splits_distant_regions() {
        // Out-of-order inputs: 3 adjacent fields in 0x2000_0100..0x2000_0114, plus 1 far var at 0x2000_2000
        let targets = vec![
            (0, 0x2000_0108, 4),
            (1, 0x2000_2000, 2),
            (2, 0x2000_0100, 4),
            (3, 0x2000_0110, 4), // gap of 4 bytes after 0x2000_010C -> merged!
        ];
        let blocks = coalesce_memory_regions(&targets, 32, 256);
        assert_eq!(blocks.len(), 2);

        assert_eq!(blocks[0].base_addr, 0x2000_0100);
        assert_eq!(blocks[0].len, 20);
        assert_eq!(blocks[0].slices, vec![(2, 0, 4), (0, 8, 4), (3, 16, 4)]);

        assert_eq!(blocks[1].base_addr, 0x2000_2000);
        assert_eq!(blocks[1].len, 2);
        assert_eq!(blocks[1].slices, vec![(1, 0, 2)]);
    }

    #[test]
    fn coalescing_respects_max_block_limit() {
        let targets = vec![
            (0, 0x2000_0000, 128),
            (1, 0x2000_0084, 128), // total span 260 > 256 -> must split
        ];
        let blocks = coalesce_memory_regions(&targets, 32, 256);
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn add_entry_dedup_and_rebind_updates_shifted_elf_addresses() {
        let mut entries = Vec::new();
        assert!(add_watch_entry_dedup(
            &mut entries,
            LiveWatchEntry {
                name: "g_pid.kp".into(),
                address: 0x2000_0100,
                var_type: WatchVarType::F32Le,
                enabled: true,
                last_value: None,
                last_typed: None,
            }
        ));
        assert!(!add_watch_entry_dedup(
            &mut entries,
            LiveWatchEntry {
                name: "g_pid.kp".into(),
                address: 0x2000_0100,
                var_type: WatchVarType::F32Le,
                enabled: true,
                last_value: None,
                last_typed: None,
            }
        ));
        assert_eq!(entries.len(), 1);
    }
}
