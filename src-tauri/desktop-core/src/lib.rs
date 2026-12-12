pub mod backend;
pub mod checksum;
pub mod config;
pub mod daemon;
pub mod desktop_bridge;
pub mod dsp;
pub mod elf_watch;
pub mod event_bus;
pub mod metrics;
pub mod modbus;
pub mod network;
pub mod probe_backend;
pub mod serial;

pub use backend::DesktopBackend;
pub use network::{
    NetworkService, NetworkSessionConfig, NetworkSessionEvent, NetworkTransportKind,
};
pub use config::{
    AppConfig, PersistedCommandGroup, PersistedCommandGroupItem, PersistedControlWidget,
    PersistedHighlightRule, PersistedProtoField, PersistedTriggerRule, PersistedWatchVar,
    WorkspaceProfile,
};
pub use desktop_bridge::DesktopBridgeServer;
pub use elf_watch::{
    decode_cortex_m_exception_frame, diff_memory_snapshots, parse_elf_global_symbols,
    parse_elf_watch_variables, resolve_elf_address, search_bytes_in_memory,
    CortexMExceptionFrame, ElfAddressLocation, ElfLoadSummary, ElfSymbolInfo, WatchVarType,
};
pub use event_bus::{BackendEvent, EventBus, ToastLevel};
pub use probe_backend::{
    DebugBackendMode, DebugProbeManager, MemoryReadResult, NativeRttBlock, ProbeSummary,
    SwdFlashOptions,
};
pub use serial::{
    AutoLogger, CustomProtocolRxSchema, JustFloatStreamDecoder, SerialDataBits, SerialFlowControl,
    SerialOpenOptions, TelemetryParserMode, Utf8StreamCarry,
};
