use crate::config_store::ConfigStore;
use crate::elf_watch::ParsedElfArtifact;
use crate::event_bus::{BackendEvent, EventBus};
use crate::probe_backend::DebugProbeManager;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub selected_probe_id: Option<String>,
    pub target_mcu: String,
    pub swd_clock_khz: u32,
    pub pack_path: Option<PathBuf>,
    pub elf_path: Option<PathBuf>,
}

impl Default for WorkspaceSnapshot {
    fn default() -> Self {
        Self {
            selected_probe_id: None,
            target_mcu: "ing9188xx".into(),
            swd_clock_khz: 4000,
            pack_path: None,
            elf_path: None,
        }
    }
}

struct CachedElfEntry {
    key: (PathBuf, Option<SystemTime>, u64),
    artifact: Arc<ParsedElfArtifact>,
}

/// Shared board-level workspace context (`selected_probe_id`, `target_mcu`, `swd_clock_khz`,
/// `pack_path`, `elf_path`) + `(path, mtime, len)`-keyed singleton ELF symbol/section cache.
pub struct WorkspaceContext {
    state: RwLock<WorkspaceSnapshot>,
    elf_cache: Mutex<Option<CachedElfEntry>>,
    events: EventBus,
    config: Arc<ConfigStore>,
    debug_probe: Arc<DebugProbeManager>,
}

impl WorkspaceContext {
    pub fn new(
        events: EventBus,
        config: Arc<ConfigStore>,
        debug_probe: Arc<DebugProbeManager>,
    ) -> Arc<Self> {
        let cfg = config.get();
        let initial = WorkspaceSnapshot {
            selected_probe_id: debug_probe.selected_probe_id(),
            target_mcu: if cfg.default_target_mcu.trim().is_empty() {
                "ing9188xx".into()
            } else {
                cfg.default_target_mcu.clone()
            },
            swd_clock_khz: if cfg.default_swd_clock_khz == 0 {
                4000
            } else {
                cfg.default_swd_clock_khz.clamp(100, 20_000)
            },
            pack_path: cfg
                .last_pack_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
            elf_path: cfg
                .last_elf_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
        };
        Arc::new(Self {
            state: RwLock::new(initial),
            elf_cache: Mutex::new(None),
            events,
            config,
            debug_probe,
        })
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn selected_probe_id(&self) -> Option<String> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .selected_probe_id
            .clone()
            .or_else(|| self.debug_probe.selected_probe_id())
    }

    pub fn target_mcu(&self) -> String {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .target_mcu
            .clone()
    }

    pub fn swd_clock_khz(&self) -> u32 {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .swd_clock_khz
    }

    pub fn pack_path(&self) -> Option<PathBuf> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pack_path
            .clone()
    }

    pub fn elf_path(&self) -> Option<PathBuf> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .elf_path
            .clone()
    }

    pub fn default_flash_base_for_mcu(mcu: &str) -> u32 {
        let low = mcu.trim().to_ascii_lowercase();
        if low.starts_with("ing918") || low.starts_with("ing916") || low.starts_with("ing20") {
            0x0200_0000
        } else if low.starts_with("nrf52") || low.starts_with("nrf53") {
            0x0000_0000
        } else {
            0x0800_0000
        }
    }

    pub fn default_flash_base(&self) -> u32 {
        Self::default_flash_base_for_mcu(&self.target_mcu())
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
        let changed = {
            let mut w = self.state.write().unwrap_or_else(|e| e.into_inner());
            if w.selected_probe_id != normalized {
                w.selected_probe_id = normalized.clone();
                true
            } else {
                false
            }
        };
        self.debug_probe.set_selected_probe_id(normalized);
        if changed {
            self.events.emit(BackendEvent::WorkspaceChanged);
        }
    }

    pub fn set_target_mcu(&self, target_mcu: impl Into<String>) {
        let mcu = target_mcu.into().trim().to_string();
        if mcu.is_empty() {
            return;
        }
        let changed = {
            let mut w = self.state.write().unwrap_or_else(|e| e.into_inner());
            if w.target_mcu != mcu {
                w.target_mcu = mcu.clone();
                true
            } else {
                false
            }
        };
        if changed {
            self.config.update(|cfg| cfg.default_target_mcu = mcu);
            self.events.emit(BackendEvent::WorkspaceChanged);
        }
    }

    pub fn set_swd_clock_khz(&self, swd_clock_khz: u32) {
        let clamped = swd_clock_khz.clamp(100, 20_000);
        let changed = {
            let mut w = self.state.write().unwrap_or_else(|e| e.into_inner());
            if w.swd_clock_khz != clamped {
                w.swd_clock_khz = clamped;
                true
            } else {
                false
            }
        };
        if changed {
            self.config.update(|cfg| cfg.default_swd_clock_khz = clamped);
            self.events.emit(BackendEvent::WorkspaceChanged);
        }
    }

    pub fn set_pack_path(&self, pack_path: Option<PathBuf>) {
        let changed = {
            let mut w = self.state.write().unwrap_or_else(|e| e.into_inner());
            if w.pack_path != pack_path {
                w.pack_path = pack_path.clone();
                true
            } else {
                false
            }
        };
        if changed {
            let str_opt = pack_path.map(|p| p.display().to_string());
            self.config.update(|cfg| cfg.last_pack_path = str_opt);
            self.events.emit(BackendEvent::WorkspaceChanged);
        }
    }

    pub fn set_elf_path(&self, elf_path: Option<PathBuf>) {
        let changed = {
            let mut w = self.state.write().unwrap_or_else(|e| e.into_inner());
            if w.elf_path != elf_path {
                w.elf_path = elf_path.clone();
                true
            } else {
                false
            }
        };
        if changed {
            if elf_path.is_none() {
                *self.elf_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            let str_opt = elf_path.map(|p| p.display().to_string());
            self.config.update(|cfg| cfg.last_elf_path = str_opt);
            self.events.emit(BackendEvent::WorkspaceChanged);
        }
    }

    /// Singleton `(path, mtime, len)`-cached ELF loader. Parses once and shares `Arc<ParsedElfArtifact>`
    /// across all views; automatically invalidates and reparses when compiler/linker updates the file.
    pub fn load_or_get_elf(&self, path: &Path) -> Result<Arc<ParsedElfArtifact>, String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let meta = fs::metadata(&canonical).map_err(|e| format!("无法读取 ELF 元数据: {}", e))?;
        let key = (canonical.clone(), meta.modified().ok(), meta.len());

        {
            let guard = self.elf_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref entry) = *guard {
                if entry.key == key {
                    return Ok(Arc::clone(&entry.artifact));
                }
            }
        }

        let parsed = Arc::new(ParsedElfArtifact::parse_from_path(&canonical)?);
        {
            let mut guard = self.elf_cache.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(CachedElfEntry {
                key,
                artifact: Arc::clone(&parsed),
            });
        }
        self.set_elf_path(Some(canonical));
        Ok(parsed)
    }

    /// Return the cached `ParsedElfArtifact` for the active `elf_path` (refreshing if rebuilt on disk).
    pub fn current_elf(&self) -> Option<Arc<ParsedElfArtifact>> {
        let p = self.elf_path()?;
        self.load_or_get_elf(&p).ok()
    }

    /// Check that a compiler output file (`.bin`/`.hex`/`.elf`) has non-zero size and its
    /// `(mtime, len)` stays stable over `settle_window`, preventing torn-write auto-flashing.
    pub fn wait_for_file_stability(path: &Path, settle_window: Duration, max_wait: Duration) -> bool {
        let start = std::time::Instant::now();
        let read_sig = |p: &Path| -> Option<(Option<SystemTime>, u64)> {
            let m = fs::metadata(p).ok()?;
            if !m.is_file() || m.len() == 0 {
                return None;
            }
            Some((m.modified().ok(), m.len()))
        };
        let Some(mut prev) = read_sig(path) else {
            return false;
        };
        while start.elapsed() < max_wait {
            thread::sleep(settle_window);
            let Some(cur) = read_sig(path) else {
                return false;
            };
            if cur == prev {
                return true;
            }
            prev = cur;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::DaemonClient;

    #[test]
    fn workspace_context_shares_board_settings_and_emits_events() {
        let bus = EventBus::new();
        let cfg = ConfigStore::in_memory(crate::config::AppConfig::default(), Some(bus.clone()));
        let probe = Arc::new(DebugProbeManager::new(Arc::new(DaemonClient::new())));
        let ws = WorkspaceContext::new(bus.clone(), cfg, Arc::clone(&probe));

        assert_eq!(ws.target_mcu(), "ing9188xx");
        assert_eq!(ws.default_flash_base(), 0x0200_0000);
        assert_eq!(ws.swd_clock_khz(), 4000);

        ws.set_target_mcu("stm32f4xx");
        ws.set_swd_clock_khz(1000);
        ws.set_selected_probe_id(Some("0d28:0204:ABCD".into()));
        assert_eq!(ws.target_mcu(), "stm32f4xx");
        assert_eq!(ws.default_flash_base(), 0x0800_0000);
        assert_eq!(ws.swd_clock_khz(), 1000);
        assert_eq!(probe.selected_probe_id().as_deref(), Some("0d28:0204:ABCD"));
    }
}
