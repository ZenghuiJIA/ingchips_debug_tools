use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct SerialRxEvent {
    pub port: Arc<str>,
    pub data: Arc<[u8]>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveformPoint {
    pub channel: String,
    pub value: f64,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveformPointsEvent {
    pub port: String,
    pub points: Vec<WaveformPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngFlashProgressEvent {
    pub port_name: String,
    pub stage: String,
    pub percentage: f32,
    pub speed_kbps: f32,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    SerialRx(SerialRxEvent),
    SerialOpened { port: String, baud_rate: u32 },
    SerialDisconnected { port: String, reason: String },
    WaveformPoints(WaveformPointsEvent),
    IngFlashProgress(IngFlashProgressEvent),
    Toast { level: ToastLevel, message: String },
}

type Subscriber = Arc<dyn Fn(&BackendEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct EventBus {
    subscribers: Arc<RwLock<Vec<(u64, Subscriber)>>>,
    next_id: Arc<AtomicU64>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self, cb: impl Fn(&BackendEvent) + Send + Sync + 'static) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.subscribers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, Arc::new(cb)));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        self.subscribers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(sub_id, _)| *sub_id != id);
    }

    pub fn emit(&self, event: BackendEvent) {
        // Snapshot subscriber handles before invoking callbacks so re-entrant subscribe/unsubscribe
        // never deadlocks on writer-preferring RwLocks (Windows SRWLock / glibc).
        let snapshot: Vec<Subscriber> = self
            .subscribers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| Arc::clone(cb))
            .collect();
        for cb in snapshot {
            cb(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn event_bus_delivers_and_unsubscribes() {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let id = bus.subscribe(move |ev| {
            if matches!(ev, BackendEvent::SerialOpened { .. }) {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });
        bus.emit(BackendEvent::SerialOpened {
            port: "COM3".into(),
            baud_rate: 115200,
        });
        assert_eq!(count.load(Ordering::SeqCst), 1);
        bus.unsubscribe(id);
        bus.emit(BackendEvent::SerialOpened {
            port: "COM3".into(),
            baud_rate: 115200,
        });
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
