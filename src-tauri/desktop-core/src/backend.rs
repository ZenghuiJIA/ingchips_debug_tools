use crate::ble_central::BleCentralService;
use crate::config_store::ConfigStore;
use crate::daemon::DaemonClient;
use crate::desktop_bridge::DesktopBridgeServer;
use crate::event_bus::{BackendEvent, EventBus, ToastLevel};
use crate::live_watch::LiveWatchService;
use crate::metrics::{MetricsCollector, SystemMetrics};
use crate::network::NetworkService;
use crate::probe_backend::DebugProbeManager;
use crate::serial::SerialService;
use crate::telemetry::TelemetryRouter;
use crate::workspace_ctx::WorkspaceContext;
use std::sync::Arc;

#[derive(Clone)]
pub struct DesktopBackend {
    pub events: EventBus,
    pub config: Arc<ConfigStore>,
    pub workspace: Arc<WorkspaceContext>,
    pub telemetry: Arc<TelemetryRouter>,
    pub live_watch: Arc<LiveWatchService>,
    pub serial: Arc<SerialService>,
    pub network: Arc<NetworkService>,
    pub ble_central: Arc<BleCentralService>,
    pub daemon: Arc<DaemonClient>,
    pub debug_probe: Arc<DebugProbeManager>,
    pub bridge: Arc<DesktopBridgeServer>,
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
        let config = ConfigStore::new(Some(events.clone()));
        let initial_cfg = config.get();
        let telemetry = Arc::new(TelemetryRouter::new());
        let serial = Arc::new(SerialService::with_telemetry(
            events.clone(),
            Arc::clone(&telemetry),
        ));
        let network = Arc::new(NetworkService::with_telemetry(
            events.clone(),
            Arc::clone(&telemetry),
        ));
        let ble_central = Arc::new(BleCentralService::new(
            events.clone(),
            Arc::clone(&telemetry),
        ));
        let daemon = Arc::new(DaemonClient::new());
        let debug_probe = Arc::new(DebugProbeManager::new(Arc::clone(&daemon)));
        debug_probe.set_mode(initial_cfg.debug_backend);
        let workspace = WorkspaceContext::new(
            events.clone(),
            Arc::clone(&config),
            Arc::clone(&debug_probe),
        );
        let live_watch = LiveWatchService::new(
            events.clone(),
            Arc::clone(&config),
            Arc::clone(&workspace),
            Arc::clone(&debug_probe),
        );
        let bridge = DesktopBridgeServer::new_with_ble(
            Arc::clone(&serial),
            Arc::clone(&debug_probe),
            Some(Arc::clone(&ble_central)),
            events.clone(),
        );
        if !cfg!(test) {
            let _ = bridge.start(true);
        }
        let metrics = Arc::new(MetricsCollector::new());
        Self {
            events,
            config,
            workspace,
            telemetry,
            live_watch,
            serial,
            network,
            ble_central,
            daemon,
            debug_probe,
            bridge,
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
        let _ = self.config.flush_sync();
        self.live_watch.stop();
        self.bridge.stop();
        self.debug_probe.stop_native_rtt();
        self.debug_probe.release_native_probe();
        self.network.stop_all();
        self.ble_central.shutdown();
        self.serial.close_all();
        self.daemon.stop();
    }
}
