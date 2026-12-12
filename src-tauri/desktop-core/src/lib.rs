pub mod backend;
pub mod checksum;
pub mod daemon;
pub mod dsp;
pub mod event_bus;
pub mod metrics;
pub mod modbus;
pub mod serial;

pub use backend::DesktopBackend;
pub use event_bus::{BackendEvent, EventBus};
