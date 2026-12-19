use crate::config::{atomic_write_bytes, config_io_lock, AppConfig};
use crate::event_bus::{BackendEvent, EventBus, ToastLevel};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomThemeEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub is_dark: bool,
    pub raw_json: Value,
}

enum WriterSignal {
    Dirty,
    Shutdown,
}

/// Single in-memory source of truth for `AppConfig` with monotonic revisioning,
/// single serialized background debounced persistence, and synchronous shutdown flush.
pub struct ConfigStore {
    current: Arc<RwLock<Arc<AppConfig>>>,
    update_gate: Mutex<()>,
    revision: Arc<AtomicU64>,
    flushed_revision: Arc<AtomicU64>,
    path: Option<PathBuf>,
    events: Option<EventBus>,
    signal_tx: SyncSender<WriterSignal>,
    writer_handle: Mutex<Option<JoinHandle<()>>>,
}

impl ConfigStore {
    /// Load `AppConfig` once from default `%APPDATA%/ai-hil-debugger/config.json`
    /// (or in-memory during `cfg!(test)` so unit tests never overwrite developer config).
    pub fn new(events: Option<EventBus>) -> Arc<Self> {
        if cfg!(test) {
            Self::in_memory(AppConfig::default(), events)
        } else {
            Self::with_optional_path(AppConfig::config_path(), events)
        }
    }

    pub fn with_path(path: PathBuf, events: Option<EventBus>) -> Arc<Self> {
        Self::with_optional_path(Some(path), events)
    }

    pub fn in_memory(initial: AppConfig, events: Option<EventBus>) -> Arc<Self> {
        Self::build(Arc::new(initial), None, events)
    }

    fn with_optional_path(path: Option<PathBuf>, events: Option<EventBus>) -> Arc<Self> {
        let initial = match path.as_deref() {
            Some(p) => AppConfig::load_from_file(p),
            None => AppConfig::default(),
        };
        Self::build(Arc::new(initial), path, events)
    }

    fn build(
        initial: Arc<AppConfig>,
        path: Option<PathBuf>,
        events: Option<EventBus>,
    ) -> Arc<Self> {
        let current = Arc::new(RwLock::new(initial));
        let revision = Arc::new(AtomicU64::new(0));
        let flushed_revision = Arc::new(AtomicU64::new(0));
        let (signal_tx, signal_rx) = mpsc::sync_channel::<WriterSignal>(4);

        let cur_w = Arc::clone(&current);
        let rev_w = Arc::clone(&revision);
        let flushed_w = Arc::clone(&flushed_revision);
        let path_w = path.clone();
        let events_w = events.clone();

        let handle = thread::Builder::new()
            .name("ai-hil-config-writer".into())
            .spawn(move || {
                while let Ok(sig) = signal_rx.recv() {
                    match sig {
                        WriterSignal::Shutdown => {
                            Self::flush_if_needed(&cur_w, &rev_w, &flushed_w, path_w.as_deref(), events_w.as_ref());
                            break;
                        }
                        WriterSignal::Dirty => {
                            // Coalesce burst mutations within DEBOUNCE_WINDOW
                            loop {
                                match signal_rx.recv_timeout(DEBOUNCE_WINDOW) {
                                    Ok(WriterSignal::Dirty) => continue,
                                    Ok(WriterSignal::Shutdown) => {
                                        Self::flush_if_needed(
                                            &cur_w,
                                            &rev_w,
                                            &flushed_w,
                                            path_w.as_deref(),
                                            events_w.as_ref(),
                                        );
                                        return;
                                    }
                                    Err(RecvTimeoutError::Timeout) => break,
                                    Err(RecvTimeoutError::Disconnected) => {
                                        Self::flush_if_needed(
                                            &cur_w,
                                            &rev_w,
                                            &flushed_w,
                                            path_w.as_deref(),
                                            events_w.as_ref(),
                                        );
                                        return;
                                    }
                                }
                            }
                            Self::flush_if_needed(&cur_w, &rev_w, &flushed_w, path_w.as_deref(), events_w.as_ref());
                        }
                    }
                }
            })
            .ok();

        Arc::new(Self {
            current,
            update_gate: Mutex::new(()),
            revision,
            flushed_revision,
            path,
            events,
            signal_tx,
            writer_handle: Mutex::new(handle),
        })
    }

    fn flush_if_needed(
        current: &Arc<RwLock<Arc<AppConfig>>>,
        revision: &Arc<AtomicU64>,
        flushed_revision: &Arc<AtomicU64>,
        path: Option<&Path>,
        events: Option<&EventBus>,
    ) {
        let Some(target_path) = path else {
            flushed_revision.store(revision.load(Ordering::Acquire), Ordering::Release);
            return;
        };
        let _io_guard = config_io_lock().lock().unwrap_or_else(|e| e.into_inner());
        let rev = revision.load(Ordering::Acquire);
        if flushed_revision.load(Ordering::Acquire) >= rev {
            return;
        }
        let snap = Arc::clone(&current.read().unwrap_or_else(|e| e.into_inner()));
        match serde_json::to_string_pretty(snap.as_ref())
            .map_err(|e| e.to_string())
            .and_then(|json| atomic_write_bytes(target_path, json.as_bytes()))
        {
            Ok(()) => {
                // Monotonic update in case flush_sync already wrote an equal or newer revision
                let _ = flushed_revision.fetch_max(rev, Ordering::AcqRel);
            }
            Err(err) => {
                if let Some(bus) = events {
                    bus.emit(BackendEvent::Toast {
                        level: ToastLevel::Warning,
                        message: format!("保存配置文件失败: {}", err),
                    });
                }
            }
        }
    }

    /// Zero-I/O read of the latest immutable `AppConfig` snapshot.
    pub fn get(&self) -> Arc<AppConfig> {
        Arc::clone(&self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn flushed_revision(&self) -> u64 {
        self.flushed_revision.load(Ordering::Acquire)
    }

    /// Atomic in-memory mutation serialized against all other `ConfigStore::update` callers.
    /// Never loses concurrent updates across tabs/views, and schedules background debounced flush.
    pub fn update<F>(&self, mutate: F) -> Arc<AppConfig>
    where
        F: FnOnce(&mut AppConfig),
    {
        let _gate = self.update_gate.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = (*self.get()).clone();
        mutate(&mut next);
        let next_arc = Arc::new(next);
        {
            let mut w = self.current.write().unwrap_or_else(|e| e.into_inner());
            *w = Arc::clone(&next_arc);
        }
        let rev = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.signal_tx.try_send(WriterSignal::Dirty);
        if let Some(ref bus) = self.events {
            bus.emit(BackendEvent::ConfigChanged { revision: rev });
        }
        next_arc
    }

    /// Blocking synchronous flush to disk (guaranteed to persist the latest revision before window/app exit).
    pub fn flush_sync(&self) -> Result<(), String> {
        let Some(ref target_path) = self.path else {
            self.flushed_revision
                .store(self.revision.load(Ordering::Acquire), Ordering::Release);
            return Ok(());
        };
        let _io_guard = config_io_lock().lock().unwrap_or_else(|e| e.into_inner());
        let rev = self.revision.load(Ordering::Acquire);
        let snap = self.get();
        let json = serde_json::to_string_pretty(snap.as_ref()).map_err(|e| e.to_string())?;
        atomic_write_bytes(target_path, json.as_bytes())?;
        let _ = self.flushed_revision.fetch_max(rev, Ordering::AcqRel);
        Ok(())
    }

    pub fn custom_themes_dir(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.join("themes")))
            .or_else(AppConfig::themes_dir)
    }

    pub fn load_custom_themes_dir(&self) -> Vec<CustomThemeEntry> {
        let Some(dir) = self.custom_themes_dir() else {
            return Vec::new();
        };
        load_custom_themes_from_dir(&dir)
    }
}

impl Drop for ConfigStore {
    fn drop(&mut self) {
        let _ = self.signal_tx.send(WriterSignal::Shutdown);
        if let Some(handle) = self
            .writer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

/// Scan a `themes/` directory for `*.json` custom theme definitions (max 1 MiB per file).
pub fn load_custom_themes_from_dir(dir: &Path) -> Vec<CustomThemeEntry> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| e.eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if !is_json {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom")
            .to_string();
        let name = val
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&stem)
            .to_string();
        let id = val
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("custom:{}", stem));
        let is_dark = val
            .get("is_dark")
            .and_then(|v| v.as_bool())
            .or_else(|| {
                val.get("mode")
                    .and_then(|v| v.as_str())
                    .map(|m| !m.eq_ignore_ascii_case("light"))
            })
            .unwrap_or(true);
        out.push(CustomThemeEntry {
            id,
            name,
            path,
            is_dark,
            raw_json: val,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn load_custom_themes_dir() -> Vec<CustomThemeEntry> {
    let Some(dir) = AppConfig::themes_dir() else {
        return Vec::new();
    };
    load_custom_themes_from_dir(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_updates_never_clobber_and_flush_sync_persists_all_fields() {
        let dir = std::env::temp_dir().join(format!("ai_hil_cfg_store_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let cfg_file = dir.join("config.json");
        let _ = fs::remove_file(&cfg_file);

        let bus = EventBus::new();
        let store = ConfigStore::with_path(cfg_file.clone(), Some(bus.clone()));

        let s1 = Arc::clone(&store);
        let t1 = thread::spawn(move || {
            for i in 0..25u16 {
                s1.update(|c| c.ui_scale_percent = 100 + i);
            }
        });
        let s2 = Arc::clone(&store);
        let t2 = thread::spawn(move || {
            for i in 0..25 {
                s2.update(|c| c.push_cmd_history(&format!("CMD_{}", i)));
            }
        });
        let s3 = Arc::clone(&store);
        let t3 = thread::spawn(move || {
            s3.update(|c| {
                c.window_x = Some(320.0);
                c.window_y = Some(180.0);
                c.window_state = "Maximized".into();
                c.last_tab = "waveform".into();
            });
        });

        t1.join().unwrap();
        t2.join().unwrap();
        t3.join().unwrap();

        store.flush_sync().unwrap();
        assert_eq!(store.revision(), 51);
        assert_eq!(store.flushed_revision(), 51);

        let disk_cfg = AppConfig::load_from_file(&cfg_file);
        assert_eq!(disk_cfg.ui_scale_percent, 124);
        assert_eq!(disk_cfg.cmd_history.len(), 25);
        assert_eq!(disk_cfg.window_x, Some(320.0));
        assert_eq!(disk_cfg.window_state, "Maximized");
        assert_eq!(disk_cfg.last_tab, "waveform");

        // Also test custom themes loader in `themes/`
        let themes_dir = dir.join("themes");
        fs::create_dir_all(&themes_dir).unwrap();
        fs::write(
            themes_dir.join("solarized_dark.json"),
            r##"{"name":"Solarized Dark","mode":"dark","accent":"#268bd2"}"##,
        )
        .unwrap();
        let themes = store.load_custom_themes_dir();
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].name, "Solarized Dark");
        assert!(themes[0].is_dark);

        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }
}
