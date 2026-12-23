//! Lazy, single-threaded pure-Rust PC Native Bluetooth LE Central service (`btleplug` 0.11).
//!
//! Zero-cost at startup: allocates NO tokio runtime and spawns NO OS thread until the user
//! explicitly triggers BLE scanning or connection. Works natively on Windows (WinRT) and Linux (BlueZ).

use crate::ble_protocol::{
    format_hex_spaced, format_short_uuid, lookup_company_name, lookup_gatt_uuid_name,
};
use crate::event_bus::{BackendEvent, EventBus, WaveformPoint, WaveformPointsEvent};
use crate::telemetry::TelemetryRouter;
use btleplug::api::{
    Central, CentralEvent, CharPropFlags, Manager as _, Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const MAX_SCANNED_DEVICES: usize = 200;
const MAX_GATT_LOGS: usize = 1_000;
pub const BLE_RSSI_WAVE_PORT: &str = "BLE_RSSI";
pub const BLE_GATT_WAVE_PORT: &str = "BLE_GATT";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleScannedDevice {
    pub id: String,
    pub address: String,
    pub name: String,
    pub rssi: Option<i16>,
    pub tx_power: Option<i16>,
    pub connectable: bool,
    pub service_uuids: Vec<String>,
    pub manufacturer_data: BTreeMap<u16, Vec<u8>>,
    pub service_data: BTreeMap<String, Vec<u8>>,
    pub vendor_label: Option<String>,
    pub last_seen_ms: u64,
    pub seen_count: u32,
    pub est_adv_interval_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleGattChar {
    pub service_uuid: String,
    pub uuid: String,
    pub short_uuid: String,
    pub display_name: String,
    pub can_read: bool,
    pub can_write: bool,
    pub can_write_no_rsp: bool,
    pub can_notify: bool,
    pub can_indicate: bool,
    pub last_value_hex: Option<String>,
    pub last_value_utf8: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleGattService {
    pub uuid: String,
    pub short_uuid: String,
    pub display_name: String,
    pub characteristics: Vec<BleGattChar>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleGattLogEntry {
    pub timestamp_ms: u64,
    pub direction: String, // "NTF" | "RD" | "WR" | "SYS" | "ERR"
    pub char_label: String,
    pub hex: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct BleCentralSnapshot {
    pub scanning: bool,
    pub busy: bool,
    pub adapter_info: Option<String>,
    pub connected_device_id: Option<String>,
    pub connected_device_name: Option<String>,
    pub devices: Vec<BleScannedDevice>,
    pub services: Vec<BleGattService>,
    pub subscribed_chars: Vec<String>,
    pub logs: Vec<BleGattLogEntry>,
    pub rx_packets_total: u64,
    pub rx_bytes_total: u64,
    pub rx_bytes_per_sec: f64,
    pub push_rssi_device: Option<String>,
    pub push_notify_to_waveform: bool,
    pub last_error: Option<String>,
    pub revision: u64,
}

enum BleCommand {
    StartScan,
    StopScan,
    Connect {
        device_id: String,
    },
    Disconnect,
    ReadChar {
        service_uuid: Uuid,
        char_uuid: Uuid,
    },
    WriteChar {
        service_uuid: Uuid,
        char_uuid: Uuid,
        data: Vec<u8>,
        with_response: bool,
    },
    SetNotify {
        service_uuid: Uuid,
        char_uuid: Uuid,
        enable: bool,
    },
    Shutdown,
}

struct SharedState {
    scanning: bool,
    busy: bool,
    adapter_info: Option<String>,
    connected_device_id: Option<String>,
    connected_device_name: Option<String>,
    devices: HashMap<String, BleScannedDevice>,
    services: Vec<BleGattService>,
    subscribed_chars: HashSet<String>,
    logs: VecDeque<BleGattLogEntry>,
    rx_packets_total: u64,
    rx_bytes_total: u64,
    rate_window_start: Instant,
    rate_window_bytes: u64,
    rx_bytes_per_sec: f64,
    push_rssi_device: Option<String>,
    push_notify_to_waveform: bool,
    last_error: Option<String>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            scanning: false,
            busy: false,
            adapter_info: None,
            connected_device_id: None,
            connected_device_name: None,
            devices: HashMap::new(),
            services: Vec::new(),
            subscribed_chars: HashSet::new(),
            logs: VecDeque::with_capacity(256),
            rx_packets_total: 0,
            rx_bytes_total: 0,
            rate_window_start: Instant::now(),
            rate_window_bytes: 0,
            rx_bytes_per_sec: 0.0,
            push_rssi_device: None,
            push_notify_to_waveform: false,
            last_error: None,
        }
    }

    fn push_log(&mut self, dir: &str, char_label: impl Into<String>, raw: &[u8], text: impl Into<String>) {
        if self.logs.len() >= MAX_GATT_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(BleGattLogEntry {
            timestamp_ms: now_ms(),
            direction: dir.to_string(),
            char_label: char_label.into(),
            hex: format_hex_spaced(raw),
            text: text.into(),
        });
    }
}

pub struct BleCentralService {
    events: EventBus,
    _telemetry: Arc<TelemetryRouter>,
    state: Arc<Mutex<SharedState>>,
    revision: Arc<AtomicU64>,
    worker_started: AtomicBool,
    worker_tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<BleCommand>>>,
}

impl BleCentralService {
    pub fn new(events: EventBus, telemetry: Arc<TelemetryRouter>) -> Self {
        Self {
            events,
            _telemetry: telemetry,
            state: Arc::new(Mutex::new(SharedState::new())),
            revision: Arc::new(AtomicU64::new(1)),
            worker_started: AtomicBool::new(false),
            worker_tx: Mutex::new(None),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn bump_rev(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub fn snapshot(&self) -> BleCentralSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut devs: Vec<BleScannedDevice> = st.devices.values().cloned().collect();
        devs.sort_by(|a, b| {
            b.rssi
                .unwrap_or(-127)
                .cmp(&a.rssi.unwrap_or(-127))
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut subs: Vec<String> = st.subscribed_chars.iter().cloned().collect();
        subs.sort();
        BleCentralSnapshot {
            scanning: st.scanning,
            busy: st.busy,
            adapter_info: st.adapter_info.clone(),
            connected_device_id: st.connected_device_id.clone(),
            connected_device_name: st.connected_device_name.clone(),
            devices: devs,
            services: st.services.clone(),
            subscribed_chars: subs,
            logs: st.logs.iter().cloned().collect(),
            rx_packets_total: st.rx_packets_total,
            rx_bytes_total: st.rx_bytes_total,
            rx_bytes_per_sec: st.rx_bytes_per_sec,
            push_rssi_device: st.push_rssi_device.clone(),
            push_notify_to_waveform: st.push_notify_to_waveform,
            last_error: st.last_error.clone(),
            revision: self.revision(),
        }
    }

    pub fn set_push_rssi_device(&self, device_id: Option<String>) {
        if let Ok(mut st) = self.state.lock() {
            st.push_rssi_device = device_id;
        }
        self.bump_rev();
    }

    pub fn set_push_notify_to_waveform(&self, enabled: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.push_notify_to_waveform = enabled;
        }
        self.bump_rev();
    }

    pub fn clear_logs(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.logs.clear();
            st.rx_packets_total = 0;
            st.rx_bytes_total = 0;
            st.rx_bytes_per_sec = 0.0;
            st.rate_window_bytes = 0;
            st.rate_window_start = Instant::now();
        }
        self.bump_rev();
    }

    pub fn clear_devices(&self) {
        if let Ok(mut st) = self.state.lock() {
            let keep = st.connected_device_id.clone();
            st.devices.retain(|k, _| keep.as_deref() == Some(k.as_str()));
        }
        self.bump_rev();
    }

    fn ensure_worker(&self) -> Result<tokio::sync::mpsc::UnboundedSender<BleCommand>, String> {
        let mut guard = self.worker_tx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref tx) = *guard {
            if !tx.is_closed() {
                return Ok(tx.clone());
            }
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::clone(&self.state);
        let rev = Arc::clone(&self.revision);
        let events = self.events.clone();
        std::thread::Builder::new()
            .name("ble-central-rt".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(r) => r,
                    Err(e) => {
                        if let Ok(mut st) = state.lock() {
                            st.last_error = Some(format!("BLE Tokio runtime init failed: {e}"));
                        }
                        rev.fetch_add(1, Ordering::Release);
                        return;
                    }
                };
                rt.block_on(run_ble_worker(rx, state, rev, events));
            })
            .map_err(|e| format!("Failed to spawn ble-central-rt thread: {e}"))?;
        self.worker_started.store(true, Ordering::Release);
        *guard = Some(tx.clone());
        Ok(tx)
    }

    pub fn start_scan(&self) -> Result<(), String> {
        let tx = self.ensure_worker()?;
        tx.send(BleCommand::StartScan)
            .map_err(|_| "BLE worker channel closed".to_string())
    }

    pub fn stop_scan(&self) {
        if !self.worker_started.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.worker_tx.lock() {
            if let Some(ref tx) = *guard {
                let _ = tx.send(BleCommand::StopScan);
            }
        }
    }

    pub fn connect(&self, device_id: String) -> Result<(), String> {
        let tx = self.ensure_worker()?;
        tx.send(BleCommand::Connect { device_id })
            .map_err(|_| "BLE worker channel closed".to_string())
    }

    pub fn disconnect(&self) {
        if !self.worker_started.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.worker_tx.lock() {
            if let Some(ref tx) = *guard {
                let _ = tx.send(BleCommand::Disconnect);
            }
        }
    }

    pub fn read_characteristic(&self, service_uuid: &str, char_uuid: &str) -> Result<(), String> {
        let su = Uuid::parse_str(service_uuid).map_err(|e| format!("Invalid service UUID: {e}"))?;
        let cu = Uuid::parse_str(char_uuid).map_err(|e| format!("Invalid char UUID: {e}"))?;
        let tx = self.ensure_worker()?;
        tx.send(BleCommand::ReadChar {
            service_uuid: su,
            char_uuid: cu,
        })
        .map_err(|_| "BLE worker channel closed".to_string())
    }

    pub fn write_characteristic(
        &self,
        service_uuid: &str,
        char_uuid: &str,
        data: Vec<u8>,
        with_response: bool,
    ) -> Result<(), String> {
        let su = Uuid::parse_str(service_uuid).map_err(|e| format!("Invalid service UUID: {e}"))?;
        let cu = Uuid::parse_str(char_uuid).map_err(|e| format!("Invalid char UUID: {e}"))?;
        let tx = self.ensure_worker()?;
        tx.send(BleCommand::WriteChar {
            service_uuid: su,
            char_uuid: cu,
            data,
            with_response,
        })
        .map_err(|_| "BLE worker channel closed".to_string())
    }

    pub fn set_notify(
        &self,
        service_uuid: &str,
        char_uuid: &str,
        enable: bool,
    ) -> Result<(), String> {
        let su = Uuid::parse_str(service_uuid).map_err(|e| format!("Invalid service UUID: {e}"))?;
        let cu = Uuid::parse_str(char_uuid).map_err(|e| format!("Invalid char UUID: {e}"))?;
        let tx = self.ensure_worker()?;
        tx.send(BleCommand::SetNotify {
            service_uuid: su,
            char_uuid: cu,
            enable,
        })
        .map_err(|_| "BLE worker channel closed".to_string())
    }

    pub fn shutdown(&self) {
        if !self.worker_started.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.worker_tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(BleCommand::Shutdown);
            }
        }
    }
}

async fn ensure_adapter(
    adapter_slot: &mut Option<Adapter>,
    state: &Arc<Mutex<SharedState>>,
    rev: &Arc<AtomicU64>,
) -> Result<Adapter, String> {
    if let Some(ref a) = adapter_slot {
        return Ok(a.clone());
    }
    let mgr = Manager::new()
        .await
        .map_err(|e| format!("无法初始化系统蓝牙管理器: {e}"))?;
    let adapters = mgr
        .adapters()
        .await
        .map_err(|e| format!("获取蓝牙适配器失败: {e}"))?;
    let adapter = adapters
        .into_iter()
        .next()
        .ok_or_else(|| "未检测到本机蓝牙适配器（请确认电脑蓝牙已开启）".to_string())?;
    let info = adapter
        .adapter_info()
        .await
        .unwrap_or_else(|_| "System Bluetooth Adapter".into());
    if let Ok(mut st) = state.lock() {
        st.adapter_info = Some(info);
        st.last_error = None;
    }
    rev.fetch_add(1, Ordering::Release);
    *adapter_slot = Some(adapter.clone());
    Ok(adapter)
}

async fn refresh_peripheral_entry(
    adapter: &Adapter,
    id: &btleplug::platform::PeripheralId,
    state: &Arc<Mutex<SharedState>>,
    rev: &Arc<AtomicU64>,
    events: &EventBus,
) {
    let Ok(periph) = adapter.peripheral(id).await else {
        return;
    };
    let Ok(Some(props)) = periph.properties().await else {
        return;
    };
    let id_str = id.to_string();
    let now = now_ms();
    let mut service_uuids: Vec<String> = props.services.iter().map(|u| u.to_string()).collect();
    service_uuids.sort();
    let mut mfg_map: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    let mut vendor_label = None;
    for (cid, data) in props.manufacturer_data {
        if vendor_label.is_none() {
            vendor_label = lookup_company_name(cid)
                .map(str::to_string)
                .or_else(|| Some(format!("0x{cid:04X}")));
        }
        mfg_map.insert(cid, data);
    }
    let mut svc_data: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (u, d) in props.service_data {
        svc_data.insert(u.to_string(), d);
    }
    let addr = props.address.to_string();
    let name = props
        .local_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Unnamed ({addr})"));

    let mut emit_rssi_pt: Option<(String, i16)> = None;
    if let Ok(mut st) = state.lock() {
        if st.devices.len() >= MAX_SCANNED_DEVICES && !st.devices.contains_key(&id_str) {
            if let Some(oldest_k) = st
                .devices
                .iter()
                .filter(|(k, _)| st.connected_device_id.as_deref() != Some(k.as_str()))
                .min_by_key(|(_, d)| d.last_seen_ms)
                .map(|(k, _)| k.clone())
            {
                st.devices.remove(&oldest_k);
            }
        }
        let prev = st.devices.get(&id_str);
        let seen_count = prev.map(|p| p.seen_count.saturating_add(1)).unwrap_or(1);
        let est_adv_interval_ms = prev.and_then(|p| {
            let dt = now.saturating_sub(p.last_seen_ms);
            if (15..=10_000).contains(&dt) {
                Some(dt as u32)
            } else {
                p.est_adv_interval_ms
            }
        });
        if let Some(rssi_val) = props.rssi {
            if st.push_rssi_device.as_deref() == Some(id_str.as_str()) {
                emit_rssi_pt = Some((name.clone(), rssi_val));
            }
        }
        st.devices.insert(
            id_str.clone(),
            BleScannedDevice {
                id: id_str,
                address: addr,
                name,
                rssi: props.rssi,
                tx_power: props.tx_power_level,
                connectable: true,
                service_uuids,
                manufacturer_data: mfg_map,
                service_data: svc_data,
                vendor_label,
                last_seen_ms: now,
                seen_count,
                est_adv_interval_ms,
            },
        );
    }
    rev.fetch_add(1, Ordering::Release);
    if let Some((dev_name, rssi_val)) = emit_rssi_pt {
        events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
            port: BLE_RSSI_WAVE_PORT.into(),
            points: vec![WaveformPoint {
                channel: format!("BLE:{dev_name}:RSSI"),
                value: rssi_val as f64,
                timestamp_ms: now,
            }],
        }));
    }
}

fn find_char(periph: &Peripheral, service_uuid: Uuid, char_uuid: Uuid) -> Option<btleplug::api::Characteristic> {
    periph
        .characteristics()
        .into_iter()
        .find(|c| c.service_uuid == service_uuid && c.uuid == char_uuid)
}

async fn run_ble_worker(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<BleCommand>,
    state: Arc<Mutex<SharedState>>,
    rev: Arc<AtomicU64>,
    events: EventBus,
) {
    let mut adapter_opt: Option<Adapter> = None;
    let mut connected_periph: Option<Peripheral> = None;
    let mut scan_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut notify_task: Option<tokio::task::JoinHandle<()>> = None;

    while let Some(cmd) = rx.recv().await {
        match cmd {
            BleCommand::StartScan => {
                let adapter = match ensure_adapter(&mut adapter_opt, &state, &rev).await {
                    Ok(a) => a,
                    Err(e) => {
                        if let Ok(mut st) = state.lock() {
                            st.last_error = Some(e.clone());
                            st.push_log("ERR", "ADAPTER", &[], e);
                        }
                        rev.fetch_add(1, Ordering::Release);
                        continue;
                    }
                };
                if let Some(h) = scan_task.take() {
                    h.abort();
                }
                if let Err(e) = adapter.start_scan(ScanFilter::default()).await {
                    if let Ok(mut st) = state.lock() {
                        st.scanning = false;
                        st.last_error = Some(format!("启动扫描失败: {e}"));
                        st.push_log("ERR", "SCAN", &[], format!("启动扫描失败: {e}"));
                    }
                    rev.fetch_add(1, Ordering::Release);
                    continue;
                }
                if let Ok(mut st) = state.lock() {
                    st.scanning = true;
                    st.last_error = None;
                    st.push_log("SYS", "SCAN", &[], "开始本机蓝牙 BLE 广播扫描");
                }
                rev.fetch_add(1, Ordering::Release);

                // Seed already-known peripherals
                if let Ok(known) = adapter.peripherals().await {
                    for p in known {
                        refresh_peripheral_entry(&adapter, &p.id(), &state, &rev, &events).await;
                    }
                }

                // Spawn lightweight event pump on the same current_thread executor
                if let Ok(mut ev_stream) = adapter.events().await {
                    let a_c = adapter.clone();
                    let st_c = Arc::clone(&state);
                    let rev_c = Arc::clone(&rev);
                    let ev_c = events.clone();
                    scan_task = Some(tokio::task::spawn(async move {
                        while let Some(ev) = ev_stream.next().await {
                            match ev {
                                CentralEvent::DeviceDiscovered(id)
                                | CentralEvent::DeviceUpdated(id)
                                | CentralEvent::ManufacturerDataAdvertisement { id, .. }
                                | CentralEvent::ServiceDataAdvertisement { id, .. }
                                | CentralEvent::ServicesAdvertisement { id, .. } => {
                                    refresh_peripheral_entry(&a_c, &id, &st_c, &rev_c, &ev_c).await;
                                }
                                CentralEvent::DeviceDisconnected(id) => {
                                    let id_s = id.to_string();
                                    if let Ok(mut st) = st_c.lock() {
                                        if st.connected_device_id.as_deref() == Some(id_s.as_str()) {
                                            st.connected_device_id = None;
                                            st.connected_device_name = None;
                                            st.services.clear();
                                            st.subscribed_chars.clear();
                                            st.push_log("SYS", "GATT", &[], format!("设备已断开: {id_s}"));
                                        }
                                    }
                                    rev_c.fetch_add(1, Ordering::Release);
                                }
                                _ => {}
                            }
                        }
                    }));
                }
            }
            BleCommand::StopScan => {
                if let Some(h) = scan_task.take() {
                    h.abort();
                }
                if let Some(ref adapter) = adapter_opt {
                    let _ = adapter.stop_scan().await;
                }
                if let Ok(mut st) = state.lock() {
                    st.scanning = false;
                    st.push_log("SYS", "SCAN", &[], "已停止 BLE 广播扫描");
                }
                rev.fetch_add(1, Ordering::Release);
            }
            BleCommand::Connect { device_id } => {
                let adapter = match ensure_adapter(&mut adapter_opt, &state, &rev).await {
                    Ok(a) => a,
                    Err(e) => {
                        if let Ok(mut st) = state.lock() {
                            st.last_error = Some(e);
                        }
                        rev.fetch_add(1, Ordering::Release);
                        continue;
                    }
                };
                if let Some(prev) = connected_periph.take() {
                    let _ = prev.disconnect().await;
                }
                if let Some(h) = notify_task.take() {
                    h.abort();
                }
                if let Ok(mut st) = state.lock() {
                    st.busy = true;
                    st.last_error = None;
                }
                rev.fetch_add(1, Ordering::Release);

                let target_periph = match adapter.peripherals().await {
                    Ok(list) => list.into_iter().find(|p| p.id().to_string() == device_id),
                    Err(_) => None,
                };
                let Some(periph) = target_periph else {
                    if let Ok(mut st) = state.lock() {
                        st.busy = false;
                        st.last_error = Some(format!("未找到设备 {device_id}，请重新扫描"));
                    }
                    rev.fetch_add(1, Ordering::Release);
                    continue;
                };

                let conn_res = tokio::time::timeout(Duration::from_secs(12), async {
                    if !periph.is_connected().await.unwrap_or(false) {
                        periph.connect().await?;
                    }
                    periph.discover_services().await?;
                    Ok::<(), btleplug::Error>(())
                })
                .await;

                match conn_res {
                    Ok(Ok(())) => {
                        // Build structured GATT tree
                        let mut by_svc: BTreeMap<String, Vec<BleGattChar>> = BTreeMap::new();
                        for ch in periph.characteristics() {
                            let su = ch.service_uuid.to_string();
                            let cu = ch.uuid.to_string();
                            let short = format_short_uuid(&cu);
                            let name = lookup_gatt_uuid_name(&cu)
                                .unwrap_or("Custom Characteristic")
                                .to_string();
                            by_svc.entry(su.clone()).or_default().push(BleGattChar {
                                service_uuid: su,
                                uuid: cu,
                                short_uuid: short,
                                display_name: name,
                                can_read: ch.properties.contains(CharPropFlags::READ),
                                can_write: ch.properties.contains(CharPropFlags::WRITE),
                                can_write_no_rsp: ch
                                    .properties
                                    .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE),
                                can_notify: ch.properties.contains(CharPropFlags::NOTIFY),
                                can_indicate: ch.properties.contains(CharPropFlags::INDICATE),
                                last_value_hex: None,
                                last_value_utf8: None,
                            });
                        }
                        let services: Vec<BleGattService> = by_svc
                            .into_iter()
                            .map(|(su, chars)| BleGattService {
                                short_uuid: format_short_uuid(&su),
                                display_name: lookup_gatt_uuid_name(&su)
                                    .unwrap_or("Custom Service")
                                    .to_string(),
                                uuid: su,
                                characteristics: chars,
                            })
                            .collect();

                        let dev_name = state
                            .lock()
                            .ok()
                            .and_then(|st| st.devices.get(&device_id).map(|d| d.name.clone()))
                            .unwrap_or_else(|| device_id.clone());

                        // Start notification listener for this connected peripheral
                        if let Ok(mut ntf_stream) = periph.notifications().await {
                            let st_c = Arc::clone(&state);
                            let rev_c = Arc::clone(&rev);
                            let ev_c = events.clone();
                            notify_task = Some(tokio::task::spawn(async move {
                                while let Some(n) = ntf_stream.next().await {
                                    let cu = n.uuid.to_string();
                                    let short = format_short_uuid(&cu);
                                    let utf8 = String::from_utf8_lossy(&n.value).to_string();
                                    let mut push_wave_val: Option<f64> = None;
                                    if let Ok(mut st) = st_c.lock() {
                                        st.rx_packets_total += 1;
                                        st.rx_bytes_total += n.value.len() as u64;
                                        st.rate_window_bytes += n.value.len() as u64;
                                        let dt = st.rate_window_start.elapsed().as_secs_f64();
                                        if dt >= 0.5 {
                                            st.rx_bytes_per_sec = st.rate_window_bytes as f64 / dt;
                                            st.rate_window_bytes = 0;
                                            st.rate_window_start = Instant::now();
                                        }
                                        for svc in &mut st.services {
                                            for ch in &mut svc.characteristics {
                                                if ch.uuid == cu {
                                                    ch.last_value_hex = Some(format_hex_spaced(&n.value));
                                                    ch.last_value_utf8 = Some(utf8.clone());
                                                }
                                            }
                                        }
                                        if st.push_notify_to_waveform {
                                            push_wave_val = extract_numeric_sample(&n.value);
                                        }
                                        st.push_log("NTF", short.clone(), &n.value, utf8);
                                    }
                                    rev_c.fetch_add(1, Ordering::Release);
                                    if let Some(val) = push_wave_val {
                                        ev_c.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                            port: BLE_GATT_WAVE_PORT.into(),
                                            points: vec![WaveformPoint {
                                                channel: format!("BLE_GATT:{short}"),
                                                value: val,
                                                timestamp_ms: now_ms(),
                                            }],
                                        }));
                                    }
                                }
                            }));
                        }

                        if let Ok(mut st) = state.lock() {
                            let svc_cnt = services.len();
                            st.busy = false;
                            st.connected_device_id = Some(device_id.clone());
                            st.connected_device_name = Some(dev_name.clone());
                            st.services = services;
                            st.subscribed_chars.clear();
                            st.push_log(
                                "SYS",
                                "GATT",
                                &[],
                                format!("已连接 {}，发现 {} 个 GATT 服务", dev_name, svc_cnt),
                            );
                        }
                        connected_periph = Some(periph);
                    }
                    Ok(Err(e)) => {
                        if let Ok(mut st) = state.lock() {
                            st.busy = false;
                            st.last_error = Some(format!("BLE 连接/服务发现失败: {e}"));
                            st.push_log("ERR", "GATT", &[], format!("连接失败: {e}"));
                        }
                    }
                    Err(_) => {
                        if let Ok(mut st) = state.lock() {
                            st.busy = false;
                            st.last_error = Some("BLE 连接超时 (12s)".into());
                            st.push_log("ERR", "GATT", &[], "连接超时 (12s)");
                        }
                    }
                }
                rev.fetch_add(1, Ordering::Release);
            }
            BleCommand::Disconnect => {
                if let Some(h) = notify_task.take() {
                    h.abort();
                }
                if let Some(p) = connected_periph.take() {
                    let _ = p.disconnect().await;
                }
                if let Ok(mut st) = state.lock() {
                    st.connected_device_id = None;
                    st.connected_device_name = None;
                    st.services.clear();
                    st.subscribed_chars.clear();
                    st.push_log("SYS", "GATT", &[], "已主动断开 BLE 连接");
                }
                rev.fetch_add(1, Ordering::Release);
            }
            BleCommand::ReadChar {
                service_uuid,
                char_uuid,
            } => {
                let Some(ref periph) = connected_periph else {
                    continue;
                };
                if let Some(ch) = find_char(periph, service_uuid, char_uuid) {
                    let short = format_short_uuid(&char_uuid.to_string());
                    match periph.read(&ch).await {
                        Ok(val) => {
                            let utf8 = String::from_utf8_lossy(&val).to_string();
                            if let Ok(mut st) = state.lock() {
                                let cu = char_uuid.to_string();
                                for svc in &mut st.services {
                                    for c in &mut svc.characteristics {
                                        if c.uuid == cu {
                                            c.last_value_hex = Some(format_hex_spaced(&val));
                                            c.last_value_utf8 = Some(utf8.clone());
                                        }
                                    }
                                }
                                st.push_log("RD", short, &val, utf8);
                            }
                        }
                        Err(e) => {
                            if let Ok(mut st) = state.lock() {
                                st.last_error = Some(format!("读取失败: {e}"));
                                st.push_log("ERR", short, &[], format!("读取失败: {e}"));
                            }
                        }
                    }
                    rev.fetch_add(1, Ordering::Release);
                }
            }
            BleCommand::WriteChar {
                service_uuid,
                char_uuid,
                data,
                with_response,
            } => {
                let Some(ref periph) = connected_periph else {
                    continue;
                };
                if let Some(ch) = find_char(periph, service_uuid, char_uuid) {
                    let short = format_short_uuid(&char_uuid.to_string());
                    let wt = if with_response {
                        WriteType::WithResponse
                    } else {
                        WriteType::WithoutResponse
                    };
                    match periph.write(&ch, &data, wt).await {
                        Ok(()) => {
                            if let Ok(mut st) = state.lock() {
                                st.push_log(
                                    "WR",
                                    short,
                                    &data,
                                    format!(
                                        "{} ({} B)",
                                        if with_response { "WR Req" } else { "WR NoRsp" },
                                        data.len()
                                    ),
                                );
                            }
                        }
                        Err(e) => {
                            if let Ok(mut st) = state.lock() {
                                st.last_error = Some(format!("写入失败: {e}"));
                                st.push_log("ERR", short, &[], format!("写入失败: {e}"));
                            }
                        }
                    }
                    rev.fetch_add(1, Ordering::Release);
                }
            }
            BleCommand::SetNotify {
                service_uuid,
                char_uuid,
                enable,
            } => {
                let Some(ref periph) = connected_periph else {
                    continue;
                };
                if let Some(ch) = find_char(periph, service_uuid, char_uuid) {
                    let cu = char_uuid.to_string();
                    let short = format_short_uuid(&cu);
                    let res = if enable {
                        periph.subscribe(&ch).await
                    } else {
                        periph.unsubscribe(&ch).await
                    };
                    match res {
                        Ok(()) => {
                            if let Ok(mut st) = state.lock() {
                                if enable {
                                    st.subscribed_chars.insert(cu);
                                } else {
                                    st.subscribed_chars.remove(&cu);
                                }
                                st.push_log(
                                    "SYS",
                                    short,
                                    &[],
                                    if enable { "已开启 Notify/Indicate 订阅" } else { "已取消订阅" },
                                );
                            }
                        }
                        Err(e) => {
                            if let Ok(mut st) = state.lock() {
                                st.last_error = Some(format!("订阅操作失败: {e}"));
                                st.push_log("ERR", short, &[], format!("订阅失败: {e}"));
                            }
                        }
                    }
                    rev.fetch_add(1, Ordering::Release);
                }
            }
            BleCommand::Shutdown => {
                if let Some(h) = scan_task.take() {
                    h.abort();
                }
                if let Some(h) = notify_task.take() {
                    h.abort();
                }
                if let Some(p) = connected_periph.take() {
                    let _ = p.disconnect().await;
                }
                if let Some(ref a) = adapter_opt {
                    let _ = a.stop_scan().await;
                }
                break;
            }
        }
    }
}

/// Extract a numeric value from a GATT Notify payload for real-time waveform plotting:
/// 1) ASCII numeric string (e.g. `"26.5"` or `"temp:26.5"`);
/// 2) 4-byte LE `f32` (finite) or `u32`;
/// 3) 2-byte LE `i16`;
/// 4) 1-byte `u8` (e.g. Battery Level / Heart Rate).
fn extract_numeric_sample(raw: &[u8]) -> Option<f64> {
    if raw.is_empty() {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        let trimmed = s.trim();
        if let Ok(v) = trimmed.parse::<f64>() {
            if v.is_finite() {
                return Some(v);
            }
        }
        if let Some((_, rhs)) = trimmed.split_once(':').or_else(|| trimmed.split_once('=')) {
            if let Ok(v) = rhs.trim().trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.').parse::<f64>() {
                if v.is_finite() {
                    return Some(v);
                }
            }
        }
    }
    match raw.len() {
        1 => Some(raw[0] as f64),
        2 => Some(i16::from_le_bytes([raw[0], raw[1]]) as f64),
        4 => {
            let f = f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            if f.is_finite() && f.abs() > 1e-12 && f.abs() < 1e9 {
                Some(f as f64)
            } else {
                Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f64)
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_notify_extractor_handles_ascii_and_binary_scalars() {
        assert_eq!(extract_numeric_sample(b"26.5\r\n"), Some(26.5));
        assert_eq!(extract_numeric_sample(b"hr=78"), Some(78.0));
        assert_eq!(extract_numeric_sample(&[85]), Some(85.0));
        assert_eq!(extract_numeric_sample(&(-120i16).to_le_bytes()), Some(-120.0));
        let f = extract_numeric_sample(&3.25f32.to_le_bytes()).unwrap();
        assert!((f - 3.25).abs() < 1e-4);
    }

    #[test]
    fn ble_central_service_is_zero_cost_lazy_on_startup() {
        let ev = EventBus::new();
        let tel = Arc::new(TelemetryRouter::new());
        let svc = BleCentralService::new(ev, tel);
        assert!(!svc.worker_started.load(Ordering::Acquire));
        let snap = svc.snapshot();
        assert!(!snap.scanning);
        assert!(snap.devices.is_empty());
    }
}
