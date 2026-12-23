use serde::{Deserialize, Serialize};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

const EVENT_QUEUE_CAPACITY: usize = 8192;

#[derive(Debug, Clone)]
pub struct SerialRxEvent {
    pub port: Arc<str>,
    pub data: Arc<[u8]>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone)]
pub struct SerialTxEvent {
    pub port: Arc<str>,
    pub data: Arc<[u8]>,
    pub timestamp_ms: u64,
    pub source: Arc<str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveformPoint {
    pub channel: String,
    pub value: f64,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TelemetrySourceKind {
    Serial,
    Network,
    Rtt,
    SwdWatch,
    Simulated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveformPointsEvent {
    pub port: String,
    pub points: Vec<WaveformPoint>,
}

impl WaveformPointsEvent {
    pub fn source_kind(&self) -> TelemetrySourceKind {
        let p = self.port.trim();
        let upper = p.to_ascii_uppercase();
        if upper == "SIM" || upper.starts_with("SIM") {
            TelemetrySourceKind::Simulated
        } else if p.eq_ignore_ascii_case("swd-live-watch") || upper.starts_with("SWD") {
            TelemetrySourceKind::SwdWatch
        } else if upper.starts_with("RTT") {
            TelemetrySourceKind::Rtt
        } else if upper.starts_with("TCP") || upper.starts_with("UDP") || p.contains(':') {
            TelemetrySourceKind::Network
        } else {
            TelemetrySourceKind::Serial
        }
    }

    /// Build a source-qualified channel key (e.g. `COM3:CH1`) without double-prefixing.
    pub fn qualified_channel_name(&self, raw_channel: &str) -> String {
        if self.source_kind() == TelemetrySourceKind::Simulated
            || raw_channel.starts_with("[SIM]")
            || raw_channel.starts_with("SWD:")
        {
            return raw_channel.to_string();
        }
        let prefix = format!("{}:", self.port.trim());
        if raw_channel.starts_with(&prefix) {
            raw_channel.to_string()
        } else {
            format!("{}{}", prefix, raw_channel)
        }
    }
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
    SerialTx(SerialTxEvent),
    SerialOpened { port: String, baud_rate: u32 },
    SerialDisconnected { port: String, reason: String },
    WaveformPoints(WaveformPointsEvent),
    IngFlashProgress(IngFlashProgressEvent),
    Toast { level: ToastLevel, message: String },
    ConfigChanged { revision: u64 },
    WorkspaceChanged,
}

type Subscriber = Arc<dyn Fn(&BackendEvent) + Send + Sync>;

enum BusCommand {
    Dispatch(BackendEvent),
    Flush(SyncSender<()>),
}

#[derive(Clone)]
pub struct EventBus {
    subscribers: Arc<RwLock<Vec<(u64, Subscriber)>>>,
    next_id: Arc<AtomicU64>,
    tx: SyncSender<BusCommand>,
    dropped_events: Arc<AtomicU64>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        let subscribers: Arc<RwLock<Vec<(u64, Subscriber)>>> = Arc::new(RwLock::new(Vec::new()));
        let sub_worker = Arc::clone(&subscribers);
        let (tx, rx) = mpsc::sync_channel::<BusCommand>(EVENT_QUEUE_CAPACITY);

        let _ = thread::Builder::new()
            .name("ai-hil-event-bus".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        BusCommand::Dispatch(event) => {
                            let snapshot: Vec<Subscriber> = sub_worker
                                .read()
                                .unwrap_or_else(|e| e.into_inner())
                                .iter()
                                .map(|(_, cb)| Arc::clone(cb))
                                .collect();
                            for cb in snapshot {
                                let _ = catch_unwind(AssertUnwindSafe(|| cb(&event)));
                            }
                        }
                        BusCommand::Flush(ack) => {
                            let _ = ack.try_send(());
                        }
                    }
                }
            });

        Self {
            subscribers,
            next_id: Arc::new(AtomicU64::new(0)),
            tx,
            dropped_events: Arc::new(AtomicU64::new(0)),
        }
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

    /// Non-blocking async dispatch: hardware serial/network threads never stall behind UI locks.
    pub fn emit(&self, event: BackendEvent) {
        if let Err(mpsc::TrySendError::Full(_)) = self.tx.try_send(BusCommand::Dispatch(event)) {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Wait until all events queued prior to this call have been delivered by the dispatcher thread.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(BusCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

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
        bus.flush();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        bus.unsubscribe(id);
        bus.emit(BackendEvent::SerialOpened {
            port: "COM3".into(),
            baud_rate: 115200,
        });
        bus.flush();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn emit_never_blocks_caller_when_subscriber_is_slow() {
        let bus = EventBus::new();
        let _id = bus.subscribe(|_ev| {
            thread::sleep(Duration::from_millis(120));
        });
        let t0 = Instant::now();
        for _ in 0..16 {
            bus.emit(BackendEvent::WorkspaceChanged);
        }
        assert!(
            t0.elapsed() < Duration::from_millis(25),
            "emit blocked caller for {:?}",
            t0.elapsed()
        );
    }
}
