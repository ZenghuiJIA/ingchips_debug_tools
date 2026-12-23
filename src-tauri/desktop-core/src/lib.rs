pub mod backend;
pub mod ble_central;
pub mod ble_ota;
pub mod ble_pcap;
pub mod ble_protocol;
pub mod checksum;
pub mod config;
pub mod config_store;
pub mod daemon;
pub mod desktop_bridge;
pub mod dsp;
pub mod elf_watch;
pub mod event_bus;
pub mod live_watch;
pub mod metrics;
pub mod modbus;
pub mod network;
pub mod probe_backend;
pub mod serial;
pub mod telemetry;
pub mod workspace_ctx;

pub use backend::DesktopBackend;
pub use ble_central::{
    BleCentralService, BleCentralSnapshot, BleGattChar, BleGattLogEntry, BleGattService,
    BleScannedDevice, BLE_GATT_WAVE_PORT, BLE_RSSI_WAVE_PORT,
};
pub use ble_ota::{
    build_ingchips_fota_commit, build_ingchips_fota_page_meta, build_ingchips_fota_start,
    crc16_ccitt_false, spawn_ble_ota_transfer, split_firmware_chunks, BleOtaConfig, BleOtaProfile,
    BleOtaProgress, INGCHIPS_FOTA_CTRL_UUID, INGCHIPS_FOTA_DATA_UUID, INGCHIPS_FOTA_SERVICE_UUID,
    INGCHIPS_FOTA_VERSION_UUID,
};
pub use ble_pcap::{
    decode_ble_ll_air_packet, parse_pcap_bytes, ParsedPcapFile, PcapDecodedFrame,
    DLT_BLUETOOTH_HCI_H4, DLT_BLUETOOTH_HCI_H4_WITH_PHDR, DLT_BLUETOOTH_LE_LL,
    DLT_BLUETOOTH_LE_LL_WITH_PHDR,
};
pub use ble_protocol::{
    att_error_reason, build_ad_payload, decode_ad_structures, decode_hci_h4_packet,
    evaluate_ble_connection_params, format_hex_spaced, format_short_uuid, hci_error_reason,
    lookup_company_name, lookup_gatt_uuid_name, parse_hex_bytes_flexible, smp_error_reason,
    AdBuildInput, AdBuildOutput, BleCalcInput, BleCalcReport, BlePhyKind, DecodedAdField,
    DecodedHciPacket,
};
pub use config::{
    AppConfig, PersistedCommandGroup, PersistedCommandGroupItem, PersistedControlWidget,
    PersistedHighlightRule, PersistedProtoField, PersistedTriggerRule, PersistedWatchVar,
    WorkspaceProfile,
};
pub use config_store::{
    load_custom_themes_dir, load_custom_themes_from_dir, ConfigStore, CustomThemeEntry,
};
pub use desktop_bridge::DesktopBridgeServer;
pub use elf_watch::{
    decode_cortex_m_exception_frame, diff_memory_snapshots, parse_elf_global_symbols,
    parse_elf_watch_variables, resolve_elf_address, search_bytes_in_memory,
    CortexMExceptionFrame, ElfAddressLocation, ElfFunctionRange, ElfLoadSummary,
    ElfSectionSummary, ElfSymbolInfo, ParsedElfArtifact, WatchValue, WatchVarType,
};
pub use event_bus::{BackendEvent, EventBus, TelemetrySourceKind, ToastLevel};
pub use live_watch::{
    add_watch_entry_dedup, coalesce_memory_regions, CoalescedBlock, LiveWatchEntry,
    LiveWatchService, LiveWatchSnapshot, LIVE_WATCH_INTERVALS_MS, SWD_ELF_SOURCE_PORT,
};
pub use network::{
    NetworkService, NetworkSessionConfig, NetworkSessionEvent, NetworkTransportKind,
};
pub use probe_backend::{
    is_swd_paused_error, CrossProcessProbeLease, DebugBackendMode, DebugProbeManager,
    MemoryReadResult, NativeRttBlock, ProbeSummary, SwdExclusiveGuard, SwdFlashOptions,
    SWD_PAUSED_PREFIX,
};
pub use serial::{
    encode_custom_protocol_frame_with_options, encode_tx_payload, AutoLogger,
    CustomProtocolRxSchema, JustFloatStreamDecoder, PortTelemetryOverride, SerialDataBits,
    SerialFlowControl, SerialOpenOptions, TelemetryParserMode, TxEol, TxFormat, Utf8StreamCarry,
};
pub use telemetry::{
    ActiveTelemetrySource, EffectiveTelemetryConfig, StreamTelemetryDecoder, TelemetryRouter,
};
pub use workspace_ctx::{WorkspaceContext, WorkspaceSnapshot};
