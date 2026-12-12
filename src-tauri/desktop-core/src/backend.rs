use crate::daemon::DaemonClient;
use crate::event_bus::EventBus;
use crate::metrics::{MetricsCollector, SystemMetrics};
use crate::serial::SerialService;
use std::sync::Arc;

#[derive(Clone)]
pub struct DesktopBackend {
    pub events: EventBus,
    pub serial: Arc<SerialService>,
    pub daemon: Arc<DaemonClient>,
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
        let metrics = Arc::new(MetricsCollector::new());
        Self {
            events,
            serial,
            daemon,
            metrics,
        }
    }

    pub fn collect_metrics(&self) -> SystemMetrics {
        self.metrics.collect(self.daemon.pid())
    }

    pub fn shutdown(&self) {
        self.serial.close_all();
        self.daemon.stop();
    }
}
