pub mod backend;
pub mod checksum;
pub mod config;
pub mod daemon;
pub mod dsp;
pub mod event_bus;
pub mod metrics;
pub mod modbus;
pub mod probe_backend;
pub mod serial;

pub use backend::DesktopBackend;
pub use config::AppConfig;
pub use event_bus::{BackendEvent, EventBus, ToastLevel};
pub use probe_backend::{DebugBackendMode, DebugProbeManager, MemoryReadResult};
