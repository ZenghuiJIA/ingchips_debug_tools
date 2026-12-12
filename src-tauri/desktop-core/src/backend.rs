use crate::daemon::DaemonClient;
use crate::event_bus::{BackendEvent, EventBus, ToastLevel};
use crate::metrics::{MetricsCollector, SystemMetrics};
use crate::probe_backend::DebugProbeManager;
use crate::serial::SerialService;
use std::sync::Arc;

#[derive(Clone)]
pub struct DesktopBackend {
    pub events: EventBus,
    pub serial: Arc<SerialService>,
    pub daemon: Arc<DaemonClient>,
    pub debug_probe: Arc<DebugProbeManager>,
    pub metrics: Arc<MetricsCollector>,
}

impl Default for DesktopBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopBackend {
    pub fn new() -> Self {
        let events = EventBus::new();
        let serial = Arc::new(SerialService::new(events.clone()));
        let daemon = Arc::new(DaemonClient::new());
        let debug_probe = Arc::new(DebugProbeManager::new(Arc::clone(&daemon)));
        let metrics = Arc::new(MetricsCollector::new());
        Self {
            events,
            serial,
            daemon,
            debug_probe,
            metrics,
        }
    }

    pub fn collect_metrics(&self) -> SystemMetrics {
        self.metrics.collect(self.daemon.pid())
    }

    pub fn notify(&self, level: ToastLevel, message: impl Into<String>) {
        self.events.emit(BackendEvent::Toast {
            level,
            message: message.into(),
        });
    }

    pub fn notify_success(&self, message: impl Into<String>) {
        self.notify(ToastLevel::Success, message);
    }

    pub fn notify_error(&self, message: impl Into<String>) {
        self.notify(ToastLevel::Error, message);
    }

    pub fn notify_info(&self, message: impl Into<String>) {
        self.notify(ToastLevel::Info, message);
    }

    pub fn notify_warn(&self, message: impl Into<String>) {
        self.notify(ToastLevel::Warning, message);
    }

    pub fn shutdown(&self) {
        self.debug_probe.release_native_probe();
        self.serial.close_all();
        self.daemon.stop();
    }
}
