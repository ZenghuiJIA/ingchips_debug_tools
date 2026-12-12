pub mod backend;
pub mod checksum;
pub mod config;
pub mod daemon;
pub mod dsp;
pub mod elf_watch;
pub mod event_bus;
pub mod metrics;
pub mod modbus;
pub mod probe_backend;
pub mod serial;

pub use backend::DesktopBackend;
pub use config::{
    AppConfig, PersistedControlWidget, PersistedHighlightRule, PersistedProtoField,
    PersistedTriggerRule, PersistedWatchVar, WorkspaceProfile,
};
pub use elf_watch::{
    diff_memory_snapshots, parse_elf_global_symbols, search_bytes_in_memory, ElfSymbolInfo,
    WatchVarType,
};
pub use event_bus::{BackendEvent, EventBus, ToastLevel};
pub use probe_backend::{DebugBackendMode, DebugProbeManager, MemoryReadResult};
pub use serial::{AutoLogger, SerialDataBits, SerialFlowControl, SerialOpenOptions};
