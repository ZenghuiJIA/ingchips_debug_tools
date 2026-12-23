use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _,
    StyledExt as _,
};
use hil_desktop_core::{
    crc16_ccitt_false, parse_pcap_bytes, spawn_ble_ota_transfer, BackendEvent, BleCalcInput,
    BleOtaConfig, BleOtaProgress, DesktopBackend, PcapDecodedFrame, SerialOpenOptions,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_VIEW_LOGS: usize = 500;
const BLE_PORT_OWNER: &str = "ble-hci";

const BLE_PAYLOADS: [(&str, u8); 6] = [
    ("PRBS9", 0x00),
    ("11110000", 0x01),
    ("10101010", 0x02),
    ("PRBS15", 0x03),
    ("All 1s", 0x04),
    ("All 0s", 0x05),
];
const BLE_LENGTHS: [u8; 7] = [0, 16, 37, 63, 64, 128, 255];
const BLE_BAUD_PRESETS: [u32; 5] = [19200, 115200, 921600, 1_000_000, 2_000_000];
const MAX_BLE_PCAP_FRAMES: usize = 20_000;
const MAX_H4_FRAME_PAYLOAD: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BleProtocolMode {
    HciH4,
    TwoWireDtm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BleSubTab {
    Central,
    RfHci,
    AdvTools,
    ParamCalc,
    Ota,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RfSweepPreset {
    ThreePoint,
    AdvChannels,
    All40,
}

impl RfSweepPreset {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ThreePoint => "3点 (0/19/39)",
            Self::AdvChannels => "广播 (37/38/39)",
            Self::All40 => "全40信道 (0..39)",
        }
    }

    pub(crate) fn channels(self) -> Vec<u8> {
        match self {
            Self::ThreePoint => vec![0, 19, 39],
            Self::AdvChannels => vec![37, 38, 39],
            Self::All40 => (0..40).collect(),
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::ThreePoint => Self::AdvChannels,
            Self::AdvChannels => Self::All40,
            Self::All40 => Self::ThreePoint,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RfSweepPoint {
    pub channel: u8,
    pub freq_mhz: u16,
    pub rx_packets: u16,
    pub expected_pkts: u16,
}

#[derive(Debug, Clone)]
pub(crate) struct PcapRecord {
    pub timestamp_us: u64,
    pub direction_rx: bool, // false = Host->Controller (0), true = Controller->Host (1)
    pub bytes: Vec<u8>,
}

/// Unified monotonic microsecond clock anchored once at startup so TX and RX PCAP records
/// share the exact same monotonic timebase (zero Wireshark negative delta or ms-truncation skew).
#[derive(Clone)]
pub(crate) struct MonotonicEpochClock {
    base_epoch_us: u64,
    base_instant: Instant,
}

impl MonotonicEpochClock {
    pub fn new() -> Self {
        let base_epoch_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(1_700_000_000_000_000);
        Self {
            base_epoch_us,
            base_instant: Instant::now(),
        }
    }

    pub fn now_us(&self) -> u64 {
        self.base_epoch_us
            .saturating_add(self.base_instant.elapsed().as_micros() as u64)
    }
}

pub(crate) struct BleRxShared {
    pub active_port: Option<String>,
    pub protocol_mode: BleProtocolMode,
    pub rx_acc: Vec<u8>,
    pub pending_frames: Vec<PcapRecord>,
    pub rx_logs: Vec<String>,
    pub last_rx_packets: Option<u16>,
    pub last_command_status: Option<u8>,
    pub dirty: bool,
}

/// Parse incoming HCI H4 stream (supporting ACL `0x02`, SCO `0x03`, Event `0x04`, and
/// BLE 5.2+ ISO Data `0x05` with 4B header & 14-bit length) with explicit desync recovery.
pub(crate) fn consume_hci_h4_stream(st: &mut BleRxShared, ts_us: u64) {
    if st.rx_acc.len() > 16_384 {
        let dropped = st.rx_acc.len();
        st.rx_acc.clear();
        st.rx_logs.push(format!(
            "[WARN] H4 接收缓冲积压 {} B 超限，已重置帧同步状态",
            dropped
        ));
        st.dirty = true;
        return;
    }

    let mut skipped_desync_bytes = 0usize;
    while !st.rx_acc.is_empty() {
        match st.rx_acc[0] {
            0x02 => {
                // HCI ACL Data Packet: [0x02, Handle_L, Handle_H, Len_L, Len_H, Payload...]
                if st.rx_acc.len() < 5 {
                    break;
                }
                let acl_len = u16::from_le_bytes([st.rx_acc[3], st.rx_acc[4]]) as usize;
                if acl_len > MAX_H4_FRAME_PAYLOAD {
                    st.rx_acc.remove(0);
                    skipped_desync_bytes += 1;
                    continue;
                }
                let total = 5 + acl_len;
                if st.rx_acc.len() < total {
                    break;
                }
                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                st.pending_frames.push(PcapRecord {
                    timestamp_us: ts_us,
                    direction_rx: true,
                    bytes: pkt,
                });
                st.dirty = true;
            }
            0x03 => {
                // HCI Synchronous (SCO) Data Packet: [0x03, Handle_L, Handle_H, Len_8, Payload...]
                if st.rx_acc.len() < 4 {
                    break;
                }
                let total = 4 + st.rx_acc[3] as usize;
                if st.rx_acc.len() < total {
                    break;
                }
                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                st.pending_frames.push(PcapRecord {
                    timestamp_us: ts_us,
                    direction_rx: true,
                    bytes: pkt,
                });
                st.dirty = true;
            }
            0x04 => {
                // HCI Event Packet: [0x04, Event_Code, Param_Total_Len, Params...]
                if st.rx_acc.len() < 3 {
                    break;
                }
                let param_len = st.rx_acc[2] as usize;
                let total = 3 + param_len;
                if st.rx_acc.len() < total {
                    break;
                }
                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                let hex: String = pkt
                    .iter()
                    .map(|b| format!("{:02X}", b))
                    .collect::<Vec<_>>()
                    .join(" ");
                if pkt[1] == 0x0E && pkt.len() >= 7 {
                    let opcode = u16::from_le_bytes([pkt[4], pkt[5]]);
                    let status = pkt[6];
                    st.last_command_status = Some(status);
                    if opcode == 0x201F && pkt.len() >= 9 {
                        let rx_cnt = u16::from_le_bytes([pkt[7], pkt[8]]);
                        st.last_rx_packets = Some(rx_cnt);
                        st.rx_logs.push(format!(
                            "[RX ← HCI_LE_Test_End] status=0x{:02X} ({}), RX={} pkts | {}",
                            status,
                            if status == 0 { "OK" } else { "ERR" },
                            rx_cnt,
                            hex
                        ));
                    } else {
                        st.rx_logs.push(format!(
                            "[RX ← HCI_Cmd_Complete op=0x{:04X}] status=0x{:02X} | {}",
                            opcode, status, hex
                        ));
                    }
                } else {
                    st.rx_logs
                        .push(format!("[RX ← HCI_Evt 0x{:02X}] {}", pkt[1], hex));
                }
                st.pending_frames.push(PcapRecord {
                    timestamp_us: ts_us,
                    direction_rx: true,
                    bytes: pkt,
                });
                st.dirty = true;
            }
            0x05 => {
                // BLE 5.2+ HCI ISO Data Packet: [0x05, Handle_Flags_L, Handle_Flags_H, Len_RFU_L, Len_RFU_H, Payload...]
                // ISO_Data_Load_Length occupies the lower 14 bits (bits 0..=13) of bytes [3..=4].
                if st.rx_acc.len() < 5 {
                    break;
                }
                let iso_len =
                    (u16::from_le_bytes([st.rx_acc[3], st.rx_acc[4]]) & 0x3FFF) as usize;
                if iso_len > MAX_H4_FRAME_PAYLOAD {
                    st.rx_acc.remove(0);
                    skipped_desync_bytes += 1;
                    continue;
                }
                let total = 5 + iso_len;
                if st.rx_acc.len() < total {
                    break;
                }
                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                st.rx_logs.push(format!(
                    "[RX ← HCI_ISO_Data ({}B)] {:02X} {:02X} {:02X} {:02X} {:02X} ...",
                    pkt.len(),
                    pkt[0],
                    pkt[1],
                    pkt[2],
                    pkt[3],
                    pkt[4]
                ));
                st.pending_frames.push(PcapRecord {
                    timestamp_us: ts_us,
                    direction_rx: true,
                    bytes: pkt,
                });
                st.dirty = true;
            }
            _ => {
                st.rx_acc.remove(0);
                skipped_desync_bytes += 1;
            }
        }
    }
    if skipped_desync_bytes > 0 {
        st.rx_logs.push(format!(
            "[WARN] H4 帧同步已跳过 {} B 非法前导/失步字节",
            skipped_desync_bytes
        ));
        st.dirty = true;
    }
}

pub struct BleRfHciConsoleView {
    pub(super) backend: DesktopBackend,
    pub(super) sub_tab: BleSubTab,
    pub(super) hci_decode_view: bool,
    pub(super) ports: Vec<String>,
    selected_port_idx: usize,
    leased_port: Option<String>,
    port_conflict_holder: Option<String>,
    baud_idx: usize,
    protocol_mode: BleProtocolMode,
    pub(super) channel: u8,
    phy_idx: usize,
    payload_idx: usize,
    len_idx: usize,
    pub(super) hci_frames: Vec<PcapRecord>,
    pub(super) logs: Vec<String>,
    last_rx_packets: Option<u16>,
    last_status_label: String,
    clock: MonotonicEpochClock,
    rx_shared: Arc<Mutex<BleRxShared>>,
    port_select: Entity<SelectState<Vec<String>>>,
    last_port_items: Vec<String>,
    baud_select: Entity<SelectState<Vec<String>>>,
    phy_select: Entity<SelectState<Vec<String>>>,
    payload_select: Entity<SelectState<Vec<String>>>,
    len_select: Entity<SelectState<Vec<String>>>,
    pub(super) central_filter_input: Entity<InputState>,
    pub(super) central_min_rssi: Option<i16>,
    pub(super) selected_ble_device_id: Option<String>,
    pub(super) selected_gatt_char: Option<(String, String)>,
    pub(super) gatt_write_input: Entity<InputState>,
    pub(super) gatt_write_hex: bool,
    pub(super) adv_decode_input: Entity<InputState>,
    pub(super) adv_build_name_input: Entity<InputState>,
    pub(super) adv_build_uuids_input: Entity<InputState>,
    pub(super) adv_build_cid_input: Entity<InputState>,
    pub(super) adv_build_mfg_input: Entity<InputState>,
    pub(super) adv_build_flags_on: bool,
    pub(super) adv_build_extended: bool,
    pub(super) adv_build_tx_power: Option<i8>,
    pub(super) calc_input: BleCalcInput,
    // Phase 2: RF Sweep + Dual-port Golden TX + Custom Vendor HCI + PCAP Replay
    pub(super) sweep_preset: RfSweepPreset,
    pub(super) sweep_running: Arc<AtomicBool>,
    pub(super) sweep_results: Arc<Mutex<Vec<RfSweepPoint>>>,
    pub(super) golden_port_idx: Option<usize>,
    pub(super) custom_hci_input: Entity<InputState>,
    pub(super) imported_pcap_frames: Vec<PcapDecodedFrame>,
    pub(super) imported_pcap_label: Option<String>,
    // Phase 3: BLE FOTA / Generic GATT OTA
    pub(super) ota_cfg: BleOtaConfig,
    pub(super) ota_file_path: Option<String>,
    pub(super) ota_fw_bytes: Vec<u8>,
    pub(super) ota_progress: Arc<Mutex<BleOtaProgress>>,
    pub(super) ota_cancel: Arc<AtomicBool>,
    _rx_sub_id: u64,
    _subscriptions: Vec<Subscription>,
}

impl Drop for BleRfHciConsoleView {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._rx_sub_id);
        if let Some(ref p) = self.leased_port {
            self.backend.serial.clear_port_telemetry_override(p);
            let _ = self.backend.serial.close_for_owner(p, BLE_PORT_OWNER);
        }
    }
}

impl BleRfHciConsoleView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ports: Vec<String> = backend
            .serial
            .list_ports()
            .into_iter()
            .map(|p| p.port_name)
            .collect();
        let init_port_items: Vec<String> = if ports.is_empty() {
            vec!["(无串口)".into()]
        } else {
            ports.clone()
        };
        let port_select = cx.new(|cx| {
            SelectState::new(
                init_port_items.clone(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let baud_items: Vec<String> = BLE_BAUD_PRESETS.iter().map(|b| b.to_string()).collect();
        let baud_select = cx.new(|cx| {
            SelectState::new(baud_items, Some(IndexPath::default().row(1)), window, cx)
        });
        let phy_items: Vec<String> = vec![
            "1M PHY".into(),
            "2M PHY".into(),
            "Coded S8".into(),
            "Coded S2".into(),
        ];
        let phy_select = cx.new(|cx| {
            SelectState::new(phy_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let payload_items: Vec<String> = BLE_PAYLOADS.iter().map(|(l, _)| (*l).to_string()).collect();
        let payload_select = cx.new(|cx| {
            SelectState::new(payload_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let len_items: Vec<String> = BLE_LENGTHS.iter().map(|l| format!("{} B", l)).collect();
        let len_select = cx.new(|cx| {
            SelectState::new(len_items, Some(IndexPath::default().row(2)), window, cx)
        });
        let central_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("过滤名称 / MAC / 厂商 / UUID...")
        });
        let gatt_write_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("01 02 03")
                .placeholder("输入要写入特征的 HEX (如 01 02) 或 UTF-8 文本...")
        });
        let adv_decode_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("02 01 06 05 03 0F 18 E0 FF 08 09 49 4E 47 5F 42 4C 45 05 FF AC 06 01 02")
                .placeholder("粘贴 BLE 广播包原始 HEX 字节流...")
        });
        let adv_build_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("ING_BLE")
                .placeholder("广播本地名称 (如 ING_BLE)")
        });
        let adv_build_uuids_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("180F, FFE0")
                .placeholder("16-bit Service UUID 逗号分隔 (如 180F, FFE0)")
        });
        let adv_build_cid_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0x06AC")
                .placeholder("Company ID")
        });
        let adv_build_mfg_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("01 02")
                .placeholder("厂商载荷 HEX (如 01 02)")
        });
        let custom_hci_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("01 09 10 00")
                .placeholder("自定义 HCI H4 HEX 指令 (如 01 09 10 00 Read BD_ADDR / Vendor 01 01 FC ...)")
        });
        let sweep_running = Arc::new(AtomicBool::new(false));
        let sweep_results = Arc::new(Mutex::new(Vec::new()));
        let ota_progress = Arc::new(Mutex::new(BleOtaProgress::default()));
        let ota_cancel = Arc::new(AtomicBool::new(false));

        let port_sub = cx.subscribe_in(
            &port_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = this.ports.iter().position(|p| p == chosen) {
                        this.selected_port_idx = pos;
                        this.port_conflict_holder = None;
                        this.sync_rx_binding();
                        cx.notify();
                    }
                }
            },
        );
        let baud_sub = cx.subscribe_in(
            &baud_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = BLE_BAUD_PRESETS
                        .iter()
                        .position(|b| b.to_string() == chosen.as_str())
                    {
                        this.baud_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        let phy_sub = cx.subscribe_in(
            &phy_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.phy_idx = match chosen.as_str() {
                        "2M PHY" => 1,
                        "Coded S8" => 2,
                        "Coded S2" => 3,
                        _ => 0,
                    };
                    cx.notify();
                }
            },
        );
        let payload_sub = cx.subscribe_in(
            &payload_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = BLE_PAYLOADS.iter().position(|(l, _)| *l == chosen.as_str())
                    {
                        this.payload_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        let len_sub = cx.subscribe_in(
            &len_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = BLE_LENGTHS
                        .iter()
                        .position(|l| format!("{} B", l) == chosen.as_str())
                    {
                        this.len_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        let clock = MonotonicEpochClock::new();
        let clock_rx = clock.clone();
        let rx_shared = Arc::new(Mutex::new(BleRxShared {
            active_port: None,
            protocol_mode: BleProtocolMode::HciH4,
            rx_acc: Vec::new(),
            pending_frames: Vec::new(),
            rx_logs: Vec::new(),
            last_rx_packets: None,
            last_command_status: None,
            dirty: false,
        }));
        let shared_ref = Arc::clone(&rx_shared);
        let sub_id = backend.events.subscribe(move |ev| {
            let BackendEvent::SerialRx(rx) = ev else {
                return;
            };
            let Ok(mut st) = shared_ref.lock() else {
                return;
            };
            let Some(ref target_port) = st.active_port else {
                return;
            };
            if !rx.port.eq_ignore_ascii_case(target_port) {
                return;
            }
            let ts_us = clock_rx.now_us();
            st.rx_acc.extend_from_slice(&rx.data);
            match st.protocol_mode {
                BleProtocolMode::HciH4 => consume_hci_h4_stream(&mut st, ts_us),
                BleProtocolMode::TwoWireDtm => {
                    while st.rx_acc.len() >= 2 {
                        let b0 = st.rx_acc[0];
                        let b1 = st.rx_acc[1];
                        st.rx_acc.drain(..2);
                        let word = u16::from_be_bytes([b0, b1]);
                        if (word & 0x8000) != 0 {
                            let pkt_count = word & 0x7FFF;
                            st.last_rx_packets = Some(pkt_count);
                            st.rx_logs.push(format!(
                                "[RX ← 2-Wire DTM Packet Report] RX={} pkts (0x{:04X})",
                                pkt_count, word
                            ));
                        } else {
                            let status_err = (word & 0x0001) != 0;
                            st.last_command_status = Some(if status_err { 1 } else { 0 });
                            st.rx_logs.push(format!(
                                "[RX ← 2-Wire DTM Status] {} (0x{:04X})",
                                if status_err { "FAIL" } else { "SUCCESS" },
                                word
                            ));
                        }
                        st.dirty = true;
                    }
                }
            }
        });

        let poll_ref = Arc::clone(&rx_shared);
        let ble_central_poll = Arc::clone(&backend.ble_central);
        let mut last_ble_rev = ble_central_poll.revision();
        cx.spawn(async move |view, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let cur_ble_rev = ble_central_poll.revision();
            let ble_changed = cur_ble_rev != last_ble_rev;
            if ble_changed {
                last_ble_rev = cur_ble_rev;
            }
            let pending = {
                let Ok(mut st) = poll_ref.lock() else {
                    break;
                };
                if !st.dirty {
                    None
                } else {
                    st.dirty = false;
                    Some((
                        std::mem::take(&mut st.rx_logs),
                        std::mem::take(&mut st.pending_frames),
                        st.last_rx_packets,
                        st.last_command_status,
                    ))
                }
            };
            if pending.is_none() && ble_changed {
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
                continue;
            }
            if let Some((new_logs, mut new_frames, rx_pkts, status)) = pending {
                let alive = view
                    .update(cx, |v, cx| {
                        v.logs.extend(new_logs);
                        if v.logs.len() > MAX_VIEW_LOGS {
                            let drop_n = v.logs.len() - MAX_VIEW_LOGS;
                            v.logs.drain(..drop_n);
                        }
                        new_frames.sort_by_key(|f| f.timestamp_us);
                        v.hci_frames.extend(new_frames);
                        if v.hci_frames.len() > MAX_BLE_PCAP_FRAMES {
                            let drop_f = v.hci_frames.len() - MAX_BLE_PCAP_FRAMES;
                            v.hci_frames.drain(..drop_f);
                        }
                        if rx_pkts.is_some() {
                            v.last_rx_packets = rx_pkts;
                        }
                        if let Some(s) = status {
                            v.last_status_label = if s == 0 {
                                "OK (0x00)".into()
                            } else {
                                format!("ERR (0x{:02X})", s)
                            };
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        Self {
            backend,
            sub_tab: BleSubTab::Central,
            hci_decode_view: true,
            ports,
            selected_port_idx: 0,
            leased_port: None,
            port_conflict_holder: None,
            baud_idx: 1,
            protocol_mode: BleProtocolMode::HciH4,
            channel: 19,
            phy_idx: 0,
            payload_idx: 0,
            len_idx: 2,
            hci_frames: Vec::new(),
            logs: vec![loc_text(
                "[HCI/DTM] 就绪 — 支持 HCI H4 (含 BLE 5.2+ ISO) 与 2-Wire UART DTM 独占租约收发及单调时钟 Wireshark PCAP 导出。",
                "[HCI/DTM] 就緒 — 支援 HCI H4 (含 BLE 5.2+ ISO) 與 2-Wire UART DTM 獨佔租約收發及單調時鐘 Wireshark PCAP 匯出。",
                "[HCI/DTM] Ready — Supports HCI H4 (incl. BLE 5.2+ ISO) & 2-Wire UART DTM with port lease & monotonic PCAP export.",
            )
            .into()],
            last_rx_packets: None,
            last_status_label: loc_text("未测量", "未測量", "N/A").into(),
            clock,
            rx_shared,
            port_select,
            last_port_items: init_port_items,
            baud_select,
            phy_select,
            payload_select,
            len_select,
            central_filter_input,
            central_min_rssi: None,
            selected_ble_device_id: None,
            selected_gatt_char: None,
            gatt_write_input,
            gatt_write_hex: true,
            adv_decode_input,
            adv_build_name_input,
            adv_build_uuids_input,
            adv_build_cid_input,
            adv_build_mfg_input,
            adv_build_flags_on: true,
            adv_build_extended: false,
            adv_build_tx_power: Some(0),
            calc_input: BleCalcInput::default(),
            sweep_preset: RfSweepPreset::ThreePoint,
            sweep_running,
            sweep_results,
            golden_port_idx: None,
            custom_hci_input,
            imported_pcap_frames: Vec::new(),
            imported_pcap_label: None,
            ota_cfg: BleOtaConfig::default(),
            ota_file_path: None,
            ota_fw_bytes: Vec::new(),
            ota_progress,
            ota_cancel,
            _rx_sub_id: sub_id,
            _subscriptions: vec![port_sub, baud_sub, phy_sub, payload_sub, len_sub],
        }
    }

    fn sync_rx_binding(&self) {
        let sel_port = self.ports.get(self.selected_port_idx).cloned();
        if let Some(ref p) = sel_port {
            if self.backend.serial.port_owner(p).as_deref() == Some(BLE_PORT_OWNER) {
                self.backend.serial.set_port_telemetry_enabled(p, false);
            }
        }
        if let Ok(mut st) = self.rx_shared.lock() {
            st.active_port = sel_port;
            st.protocol_mode = self.protocol_mode;
            st.rx_acc.clear();
        }
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > MAX_VIEW_LOGS {
            let drop_n = self.logs.len() - MAX_VIEW_LOGS;
            self.logs.drain(..drop_n);
        }
    }

    fn open_or_takeover_port(&mut self, force_takeover: bool, cx: &mut Context<Self>) {
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            return;
        };
        let backend = self.backend.clone();
        let baud = BLE_BAUD_PRESETS[self.baud_idx % BLE_BAUD_PRESETS.len()];
        let prev_leased = self.leased_port.clone();
        let owned_by_me = backend.serial.port_owner(&port).as_deref() == Some(BLE_PORT_OWNER);

        cx.spawn(async move |view, cx| {
            let port_c = port.clone();
            let res: Result<(bool, String), String> = cx
                .background_executor()
                .spawn(async move {
                    if owned_by_me && !force_takeover {
                        backend.serial.clear_port_telemetry_override(&port_c);
                        backend.serial.close_for_owner(&port_c, BLE_PORT_OWNER);
                        return Ok((false, format!("已释放并断开 {}", port_c)));
                    }
                    if let Some(prev) = prev_leased.filter(|p| !p.eq_ignore_ascii_case(&port_c)) {
                        backend.serial.clear_port_telemetry_override(&prev);
                        backend.serial.close_for_owner(&prev, BLE_PORT_OWNER);
                    }
                    let opts = SerialOpenOptions {
                        baud_rate: baud,
                        ..Default::default()
                    };
                    if force_takeover {
                        backend
                            .serial
                            .takeover_with_owner(&port_c, opts, BLE_PORT_OWNER)?;
                    } else {
                        backend
                            .serial
                            .open_with_owner(&port_c, opts, BLE_PORT_OWNER)?;
                    }
                    // Suppress text/JustFloat waveform parsing on this binary HCI/DTM port!
                    backend.serial.set_port_telemetry_enabled(&port_c, false);
                    Ok((
                        true,
                        format!(
                            "已独占打开 {} @ {} bps (已关闭该口普通波形解析防污染)",
                            port_c, baud
                        ),
                    ))
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok((opened, msg)) => {
                        v.port_conflict_holder = None;
                        v.leased_port = if opened { Some(port) } else { None };
                        v.sync_rx_binding();
                        v.push_log(format!("[PORT] {}", msg));
                    }
                    Err(e) => {
                        if e.starts_with("PORT_BUSY:") {
                            v.port_conflict_holder = v
                                .backend
                                .serial
                                .port_owner(&port)
                                .or_else(|| Some("串口终端".into()));
                            v.backend.notify_warn(e.clone());
                        } else {
                            v.backend.notify_error(e.clone());
                        }
                        v.push_log(format!("[PORT WARN] {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn send_ble_frame(&mut self, label: &str, raw_bytes: Vec<u8>, is_hci_h4: bool) {
        let hex_str: String = raw_bytes
            .iter()
            .map(|b| format!("{:02X}", b))
            .collect::<Vec<_>>()
            .join(" ");
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_log(format!("[ERR] 未选择串口，已拒绝发送 {}", label));
            self.backend
                .notify_error(loc_text("请先选择 HCI/DTM 串口", "請先選擇 HCI/DTM 序列埠", "Select HCI/DTM serial port first"));
            return;
        };
        if !self.backend.serial.is_open(&port) {
            self.push_log(format!(
                "[ERR] 串口 {} 未打开，请先点击「打开串口」获取独占租约",
                port
            ));
            self.backend.notify_warn(format!("{} 未打开", port));
            return;
        }
        if let Some(holder) = self
            .backend
            .serial
            .port_owner(&port)
            .filter(|o| o != BLE_PORT_OWNER)
        {
            self.port_conflict_holder = Some(holder.clone());
            self.push_log(format!(
                "[ERR] 串口 {} 正由 `{}` 占用，请点击「接管串口」避免二进制 HCI 与文本终端互扰",
                port, holder
            ));
            self.backend
                .notify_warn(format!("{} 正由 `{}` 占用，请先接管", port, holder));
            return;
        }
        // Disable ordinary telemetry parsing on this binary HCI port even if opened without owner tag
        self.backend.serial.set_port_telemetry_enabled(&port, false);
        self.sync_rx_binding();

        // Capture monotonic timestamp BEFORE wire send and enqueue into shared chronological stream
        let tx_ts_us = self.clock.now_us();
        match self.backend.serial.send(&port, &raw_bytes) {
            Ok(n) => {
                if is_hci_h4 {
                    if let Ok(mut st) = self.rx_shared.lock() {
                        st.pending_frames.push(PcapRecord {
                            timestamp_us: tx_ts_us,
                            direction_rx: false,
                            bytes: raw_bytes,
                        });
                        st.dirty = true;
                    }
                }
                self.push_log(format!(
                    "[TX → {} ({}B)] {} | {}",
                    port, n, label, hex_str
                ));
            }
            Err(e) => {
                self.push_log(format!("[TX ERR {}] {} -> {}", port, label, e));
                self.backend.notify_error(format!("TX Failed: {}", e));
            }
        }
    }

    pub(crate) fn encode_two_wire_dtm(
        cmd: u8,
        freq_ch: u8,
        len_bytes: u8,
        pkt_payload: u8,
    ) -> Result<Vec<u8>, String> {
        if cmd > 3 {
            return Err(format!("2-Wire DTM 命令码超范围: {} (0..=3)", cmd));
        }
        if freq_ch > 39 {
            return Err(format!("BLE RF 信道超范围: {} (0..=39)", freq_ch));
        }
        if len_bytes > 63 {
            return Err(format!(
                "2-Wire DTM 长度超范围: {} B (上限 0..=63 B，扩展包长请切 HCI H4)",
                len_bytes
            ));
        }
        if pkt_payload > 3 {
            return Err(format!(
                "2-Wire DTM 载荷码 0x{:02X} 不受支持 (仅 0x00..=0x03，请切 HCI H4)",
                pkt_payload
            ));
        }
        let word: u16 = ((cmd as u16) << 14)
            | ((freq_ch as u16) << 8)
            | ((len_bytes as u16) << 2)
            | (pkt_payload as u16);
        Ok(word.to_be_bytes().to_vec())
    }

    pub(crate) fn build_pcap_bytes(frames: &[PcapRecord]) -> Vec<u8> {
        let mut sorted = frames.to_vec();
        sorted.sort_by_key(|r| r.timestamp_us);
        let mut out = Vec::with_capacity(24 + sorted.len() * 32);
        // PCAP Global Header (LinkType 201 = DLT_BLUETOOTH_HCI_H4_WITH_PHDR)
        out.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&65535u32.to_le_bytes());
        out.extend_from_slice(&201u32.to_le_bytes());

        for rec in &sorted {
            let ts_sec = (rec.timestamp_us / 1_000_000) as u32;
            let ts_usec = (rec.timestamp_us % 1_000_000) as u32;
            let incl_len = (4 + rec.bytes.len()) as u32;
            out.extend_from_slice(&ts_sec.to_le_bytes());
            out.extend_from_slice(&ts_usec.to_le_bytes());
            out.extend_from_slice(&incl_len.to_le_bytes());
            out.extend_from_slice(&incl_len.to_le_bytes());
            let dir: u32 = if rec.direction_rx { 1 } else { 0 };
            out.extend_from_slice(&dir.to_be_bytes());
            out.extend_from_slice(&rec.bytes);
        }
        out
    }

    #[cfg(test)]
    pub fn test_exercise_ble_rf(&mut self, cx: &mut Context<Self>) -> (usize, usize, usize) {
        // 1. Toggle HCI H4 <-> 2-Wire DTM and verify channel/PHY/payload/len bounds
        self.protocol_mode = BleProtocolMode::TwoWireDtm;
        self.channel = 19;
        self.phy_idx = 1;
        self.payload_idx = 2;
        self.len_idx = 2;
        self.protocol_mode = BleProtocolMode::HciH4;

        // 2. Feed real HCI H4 Event (Command Complete for LE Test End: 0x04 0x0E 0x06 0x01 0x1F 0x20 0x00 0x34 0x01 => 0x0134 = 308 pkts)
        //    plus an ACL Data packet (0x02 handle=0x0040 len=4 payload=DE AD BE EF)
        {
            let mut st = self.rx_shared.lock().unwrap();
            st.protocol_mode = BleProtocolMode::HciH4;
            st.rx_acc.extend_from_slice(&[
                0x04, 0x0E, 0x06, 0x01, 0x1F, 0x20, 0x00, 0x34, 0x01,
                0x02, 0x40, 0x00, 0x04, 0x00, 0xDE, 0xAD, 0xBE, 0xEF,
            ]);
            consume_hci_h4_stream(&mut st, self.clock.now_us());
            self.hci_frames.extend(st.pending_frames.drain(..));
            self.logs.extend(st.rx_logs.drain(..));
            self.last_rx_packets = st.last_rx_packets;
        }
        let pcap = Self::build_pcap_bytes(&self.hci_frames);
        self.sub_tab = BleSubTab::RfHci;
        self.hci_decode_view = true;
        cx.notify();
        (self.hci_frames.len(), self.last_rx_packets.unwrap_or(0) as usize, pcap.len())
    }

    pub(super) fn start_or_stop_rf_sweep(&mut self, cx: &mut Context<Self>) {
        if self.sweep_running.load(Ordering::Acquire) {
            self.sweep_running.store(false, Ordering::Release);
            self.push_log("[SWEEP] 已请求停止自动扫频".into());
            cx.notify();
            return;
        }
        let Some(dut_port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.backend.notify_error("请先选择并打开 DUT 串口");
            return;
        };
        if !self.backend.serial.is_open(&dut_port) {
            self.backend.notify_warn(format!("请先打开 DUT 串口 {}", dut_port));
            return;
        }
        let golden_port = self
            .golden_port_idx
            .and_then(|i| self.ports.get(i))
            .filter(|p| !p.eq_ignore_ascii_case(&dut_port))
            .cloned();
        let channels = self.sweep_preset.channels();
        let is_h4 = self.protocol_mode == BleProtocolMode::HciH4;
        let backend = self.backend.clone();
        let rx_shared = Arc::clone(&self.rx_shared);
        let running = Arc::clone(&self.sweep_running);
        let results = Arc::clone(&self.sweep_results);
        if let Ok(mut r) = results.lock() {
            r.clear();
        }
        running.store(true, Ordering::Release);
        self.push_log(format!(
            "[SWEEP] 开始 {} ({} 信道, DUT={}, 金机={})",
            self.sweep_preset.label(),
            channels.len(),
            dut_port,
            golden_port.as_deref().unwrap_or("无/单板")
        ));
        cx.notify();

        cx.spawn(async move |view, cx| {
            let sweep_res = cx
                .background_executor()
                .spawn(async move {
                    let expected_pkts = 100u16;
                    for ch in channels {
                        if !running.load(Ordering::Acquire) {
                            break;
                        }
                        if let Ok(mut st) = rx_shared.lock() {
                            st.last_rx_packets = None;
                        }
                        // Start DUT RX
                        let dut_rx = if is_h4 {
                            vec![0x01, 0x1D, 0x20, 0x01, ch]
                        } else {
                            Self::encode_two_wire_dtm(1, ch, 37, 0).unwrap_or_default()
                        };
                        let _ = backend.serial.send(&dut_port, &dut_rx);

                        // Optional Golden Unit TX on second serial port
                        if let Some(ref gp) = golden_port {
                            if backend.serial.is_open(gp) {
                                let g_tx = if is_h4 {
                                    vec![0x01, 0x1E, 0x20, 0x03, ch, 37, 0x00]
                                } else {
                                    Self::encode_two_wire_dtm(2, ch, 37, 0).unwrap_or_default()
                                };
                                let _ = backend.serial.send(gp, &g_tx);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(220));
                        // Stop Golden TX then DUT RX & read packet count
                        let end_cmd = if is_h4 {
                            vec![0x01, 0x1F, 0x20, 0x00]
                        } else {
                            vec![0xC0, 0x00]
                        };
                        if let Some(ref gp) = golden_port {
                            if backend.serial.is_open(gp) {
                                let _ = backend.serial.send(gp, &end_cmd);
                            }
                        }
                        let _ = backend.serial.send(&dut_port, &end_cmd);
                        std::thread::sleep(Duration::from_millis(120));
                        let pkts = rx_shared
                            .lock()
                            .ok()
                            .and_then(|st| st.last_rx_packets)
                            .unwrap_or(0);
                        if let Ok(mut r) = results.lock() {
                            r.push(RfSweepPoint {
                                channel: ch,
                                freq_mhz: 2402 + (ch as u16) * 2,
                                rx_packets: pkts,
                                expected_pkts,
                            });
                        }
                    }
                    running.store(false, Ordering::Release);
                    results.lock().map(|r| r.len()).unwrap_or(0)
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.push_log(format!("[SWEEP] 自动扫频结束，共采样 {} 个信道", sweep_res));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn import_pcap_file(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let loaded = crate::file_dialog::spawn_sta_blocking(cx, || {
                let p = rfd::FileDialog::new()
                    .add_filter("Wireshark PCAP", &["pcap", "cap"])
                    .pick_file()?;
                let bytes = std::fs::read(&p).map_err(|e| e.to_string());
                let parsed = bytes.and_then(|b| parse_pcap_bytes(&b));
                Some((p, parsed))
            })
            .await
            .flatten();
            if let Some((path, res)) = loaded {
                let _ = view.update(cx, |v, cx| {
                    match res {
                        Ok(parsed) => {
                            let cnt = parsed.frames.len();
                            let lbl = format!(
                                "{} ({} · {} 帧)",
                                path.file_name().and_then(|s| s.to_str()).unwrap_or("capture.pcap"),
                                parsed.link_name,
                                cnt
                            );
                            v.imported_pcap_frames = parsed.frames;
                            v.imported_pcap_label = Some(lbl.clone());
                            v.hci_decode_view = true;
                            v.push_log(format!("[PCAP IMPORT] 已加载 {}", lbl));
                            backend.notify_success(format!("PCAP 回放已载入: {} 帧", cnt));
                        }
                        Err(e) => backend.notify_error(e),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_ota_firmware(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let loaded = crate::file_dialog::spawn_sta_blocking(cx, || {
                let p = rfd::FileDialog::new()
                    .add_filter("Firmware Binary", &["bin"])
                    .pick_file()?;
                let bytes = std::fs::read(&p).map_err(|e| e.to_string());
                Some((p, bytes))
            })
            .await
            .flatten();
            if let Some((path, res)) = loaded {
                let _ = view.update(cx, |v, cx| {
                    match res {
                        Ok(bytes) => {
                            let crc = crc16_ccitt_false(&bytes);
                            let sz = bytes.len();
                            v.ota_fw_bytes = bytes;
                            v.ota_file_path = Some(path.display().to_string());
                            backend.notify_success(format!(
                                "已加载 OTA 固件 ({} B, CRC16=0x{:04X})",
                                sz, crc
                            ));
                        }
                        Err(e) => backend.notify_error(format!("读取固件失败: {e}")),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn start_or_cancel_ota(&mut self, cx: &mut Context<Self>) {
        let is_running = self
            .ota_progress
            .lock()
            .map(|p| p.running)
            .unwrap_or(false);
        if is_running {
            self.ota_cancel.store(true, Ordering::Release);
            self.backend.notify_warn("已请求中止无线升级");
            cx.notify();
            return;
        }
        match spawn_ble_ota_transfer(
            Arc::clone(&self.backend.ble_central),
            self.ota_fw_bytes.clone(),
            self.ota_cfg.clone(),
            Arc::clone(&self.ota_progress),
            Arc::clone(&self.ota_cancel),
        ) {
            Ok(()) => {
                // Lightweight UI refresher while OTA runs
                let prog = Arc::clone(&self.ota_progress);
                cx.spawn(async move |view, cx| loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    let still = prog.lock().map(|p| p.running).unwrap_or(false);
                    if view.update(cx, |_, cx| cx.notify()).is_err() || !still {
                        break;
                    }
                })
                .detach();
            }
            Err(e) => self.backend.notify_error(e),
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_cycle_all_4_subtabs(&mut self, sub_idx: usize, cx: &mut Context<Self>) {
        self.sub_tab = match sub_idx % 5 {
            0 => BleSubTab::Central,
            1 => BleSubTab::RfHci,
            2 => BleSubTab::AdvTools,
            3 => BleSubTab::ParamCalc,
            _ => BleSubTab::Ota,
        };
        cx.notify();
    }
}

impl Render for BleRfHciConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desired_ports: Vec<String> = if self.ports.is_empty() {
            vec!["(无串口)".into()]
        } else {
            self.ports.clone()
        };
        if desired_ports != self.last_port_items {
            let sel = self.selected_port_idx.min(desired_ports.len().saturating_sub(1));
            self.last_port_items = desired_ports.clone();
            self.port_select.update(cx, |s, cx| {
                s.set_items(desired_ports, window, cx);
                s.set_selected_index(Some(IndexPath::default().row(sel)), window, cx);
            });
        }
        let theme = cx.theme().clone();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let blue: Hsla = sem.info;
        let phys = [
            ("LE 1M", 1u8),
            ("LE 2M", 2u8),
            ("LE Coded S=8", 3u8),
            ("LE Coded S=2", 4u8),
        ];
        let (phy_name, phy_code) = phys[self.phy_idx % phys.len()];
        let (payload_name, payload_code) = BLE_PAYLOADS[self.payload_idx % BLE_PAYLOADS.len()];
        let pkt_len = BLE_LENGTHS[self.len_idx % BLE_LENGTHS.len()];
        let is_h4 = self.protocol_mode == BleProtocolMode::HciH4;
        let dtm_param_invalid = !is_h4 && (pkt_len > 63 || payload_code > 3);
        let freq_mhz = 2402 + (self.channel as u16) * 2;
        let active_port = self
            .ports
            .get(self.selected_port_idx)
            .cloned()
            .unwrap_or_else(|| loc_text("无串口", "無序列埠", "No Port").into());
        let port_owner = self.backend.serial.port_owner(&active_port);
        let owned_by_ble = port_owner.as_deref() == Some(BLE_PORT_OWNER);
        let occupied_by_other = port_owner.as_deref().filter(|&o| o != BLE_PORT_OWNER);

        let rx_pkt_label = match self.last_rx_packets {
            Some(cnt) => format!("RX: {} pkts", cnt),
            None => loc_text("实测 RX: 未测量", "實測 RX: 未測量", "RX: N/A").into(),
        };
        let rf_summary_badge = if is_h4 {
            format!("CH {} ({} MHz) · {}", self.channel, freq_mhz, phy_name)
        } else {
            // Hide inapplicable HCI PHY badge in 2-Wire UART DTM mode!
            format!("CH {} ({} MHz) · 2-Wire DTM", self.channel, freq_mhz)
        };

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(32.))
                                    .h(rem_px(32.))
                                    .rounded_lg()
                                    .bg(blue.opacity(0.14))
                                    .border_1()
                                    .border_color(blue.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Globe).small().text_color(blue)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "BLE 综合调试工作台 (Central / RF-HCI / 广播构造 / 参数计算)",
                                        "BLE 綜合調試工作台 (Central / RF-HCI / 廣播構造 / 參數計算)",
                                        "BLE Workbench (Central / RF-HCI / ADV / Calculator)",
                                    )))
                                    .child(
                                        div()
                                            .text_size(rem_px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(loc_text(
                                                "纯 Rust 惰性本机蓝牙 Central · HCI/L2CAP/ATT 实时解码 · 广播 C 数组生成 · Core Spec 吞吐计算",
                                                "純 Rust 惰性本機藍牙 Central · HCI/L2CAP/ATT 即時解碼 · 廣播 C 陣列生成 · Core Spec 吞吐計算",
                                                "Lazy pure-Rust BLE Central · Live HCI/ATT Dissector · ADV C-Array Builder · Throughput Calculator",
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(Tag::info().small().child(rf_summary_badge))
                            .child(Tag::success().small().child(rx_pkt_label))
                            .child(
                                Tag::secondary()
                                    .small()
                                    .child(format!("{}: {}", loc_text("应答", "應答", "Status"), self.last_status_label)),
                            )
                            .when(is_h4, |this| {
                                this.child(
                                    Button::new("ble-export-pcap")
                                        .small()
                                        .disabled(self.hci_frames.is_empty())
                                        .label(format!(
                                            "{} ({})",
                                            loc_text("导出 PCAP", "匯出 PCAP", "Export PCAP"),
                                            self.hci_frames.len()
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.hci_frames.is_empty() {
                                                this.backend.notify_warn(loc_text(
                                                    "当前暂无真实收发的 HCI H4 帧可导出",
                                                    "目前暫無真實收發的 HCI H4 幀可匯出",
                                                    "No HCI H4 frames captured yet",
                                                ));
                                                return;
                                            }
                                            let pcap =
                                                BleRfHciConsoleView::build_pcap_bytes(&this.hci_frames);
                                            let backend = this.backend.clone();
                                            cx.spawn(async move |_, cx| {
                                                let saved =
                                                    crate::file_dialog::run_sta_file_dialog(
                                                        cx,
                                                        move || {
                                                            let p = rfd::FileDialog::new()
                                                                .add_filter(
                                                                    "Wireshark PCAP",
                                                                    &["pcap"],
                                                                )
                                                                .set_file_name(
                                                                    "ble_hci_capture.pcap",
                                                                )
                                                                .save_file()?;
                                                            Some((
                                                                p.clone(),
                                                                std::fs::write(&p, pcap),
                                                            ))
                                                        },
                                                    )
                                                    .await;
                                                if let Some((p, res)) = saved {
                                                    match res {
                                                        Ok(()) => backend.notify_success(format!(
                                                            "PCAP -> {}",
                                                            p.display()
                                                        )),
                                                        Err(e) => backend.notify_error(format!(
                                                            "PCAP Error: {}",
                                                            e
                                                        )),
                                                    }
                                                }
                                            })
                                            .detach();
                                        })),
                                )
                            }),
                    ),
            )
            .child(self.render_subtab_bar(cx))
            .when(self.sub_tab == BleSubTab::Central, |root| {
                root.child(self.render_central_panel(cx))
            })
            .when(self.sub_tab == BleSubTab::AdvTools, |root| {
                root.child(self.render_adv_tools_panel(cx))
            })
            .when(self.sub_tab == BleSubTab::ParamCalc, |root| {
                root.child(self.render_param_calc_panel(cx))
            })
            .when(self.sub_tab == BleSubTab::Ota, |root| {
                root.child(self.render_ota_panel(cx))
            })
            .when(self.sub_tab == BleSubTab::RfHci, |root| {
                root.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
                    .flex_wrap()
                    .items_center()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("ble-mode-tog")
                            .xsmall()
                            .primary()
                            .label(match self.protocol_mode {
                                BleProtocolMode::HciH4 => "协议: HCI H4",
                                BleProtocolMode::TwoWireDtm => "协议: 2-Wire DTM (0-63B)",
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.protocol_mode = match this.protocol_mode {
                                    BleProtocolMode::HciH4 => BleProtocolMode::TwoWireDtm,
                                    BleProtocolMode::TwoWireDtm => BleProtocolMode::HciH4,
                                };
                                this.sync_rx_binding();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(rem_px(108.))
                            .child(Select::new(&self.port_select).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(96.))
                            .child(Select::new(&self.baud_select).xsmall()),
                    )
                    .child({
                        let sel_baud = BLE_BAUD_PRESETS[self.baud_idx % BLE_BAUD_PRESETS.len()];
                        let b = Button::new("ble-port-open")
                            .xsmall()
                            .label(if owned_by_ble {
                                loc_text("释放并断开", "釋放並斷開", "Disconnect").to_string()
                            } else {
                                format!("{} {}", loc_text("打开", "開啟", "Open"), sel_baud)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_or_takeover_port(false, cx);
                            }));
                        if owned_by_ble { b.danger() } else { b.primary() }
                    })
                    .when(
                        occupied_by_other.is_some() || self.port_conflict_holder.is_some(),
                        |this| {
                            this.child(
                                Button::new("ble-port-takeover")
                                    .xsmall()
                                    .warning()
                                    .label(loc_text("接管串口", "接管序列埠", "Takeover Port"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_or_takeover_port(true, cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        Button::new("ble-port-refresh")
                            .xsmall()
                            .ghost()
                            .label(loc_text("刷新串口", "重新整理", "Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let backend = this.backend.clone();
                                cx.spawn(async move |view, cx| {
                                    let list: Vec<String> = cx
                                        .background_executor()
                                        .spawn(async move {
                                            backend
                                                .serial
                                                .list_ports()
                                                .into_iter()
                                                .map(|p| p.port_name)
                                                .collect()
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.ports = list;
                                        if v.selected_port_idx >= v.ports.len() {
                                            v.selected_port_idx = 0;
                                        }
                                        v.sync_rx_binding();
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .when(is_h4, |this| {
                        this.child(
                            div()
                                .w(rem_px(96.))
                                .child(Select::new(&self.phy_select).xsmall()),
                        )
                    })
                    .child(
                        div()
                            .w(rem_px(98.))
                            .child(Select::new(&self.payload_select).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(78.))
                            .child(Select::new(&self.len_select).xsmall()),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
                    .flex_wrap()
                    .items_center()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("ble-ch-dec")
                            .small()
                            .label("CH -")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.channel = this.channel.saturating_sub(1);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-ch-inc")
                            .small()
                            .label("CH +")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.channel = (this.channel + 1).min(39);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-ch0")
                            .xsmall()
                            .ghost()
                            .label("CH0")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.channel = 0;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-ch19")
                            .xsmall()
                            .ghost()
                            .label("CH19")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.channel = 19;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-ch39")
                            .xsmall()
                            .ghost()
                            .label("CH39")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.channel = 39;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-reset")
                            .small()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, _, cx| {
                                match this.protocol_mode {
                                    BleProtocolMode::HciH4 => {
                                        this.send_ble_frame(
                                            "HCI_Reset",
                                            vec![0x01, 0x03, 0x0C, 0x00],
                                            true,
                                        );
                                    }
                                    BleProtocolMode::TwoWireDtm => {
                                        match BleRfHciConsoleView::encode_two_wire_dtm(0, 0, 0, 0) {
                                            Ok(raw) => this.send_ble_frame("DTM_Reset", raw, false),
                                            Err(e) => this.backend.notify_error(e),
                                        }
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-tx")
                            .small()
                            .primary()
                            .disabled(dtm_param_invalid)
                            .label(loc_text("启动 DTM TX", "啟動 DTM TX", "Start DTM TX"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match this.protocol_mode {
                                    BleProtocolMode::HciH4 => {
                                        let h4 = vec![
                                            0x01,
                                            0x34,
                                            0x20,
                                            0x04,
                                            this.channel,
                                            pkt_len,
                                            payload_code,
                                            phy_code,
                                        ];
                                        let label = format!(
                                            "HCI_LE_Enhanced_TX ch={} ({} MHz) len={} payload={} phy={}",
                                            this.channel, freq_mhz, pkt_len, payload_name, phy_name
                                        );
                                        this.send_ble_frame(&label, h4, true);
                                    }
                                    BleProtocolMode::TwoWireDtm => {
                                        match BleRfHciConsoleView::encode_two_wire_dtm(
                                            2,
                                            this.channel,
                                            pkt_len,
                                            payload_code,
                                        ) {
                                            Ok(raw) => {
                                                let label = format!(
                                                    "2-Wire DTM TX ch={} ({} MHz) len={} payload={}",
                                                    this.channel, freq_mhz, pkt_len, payload_name
                                                );
                                                this.send_ble_frame(&label, raw, false);
                                            }
                                            Err(e) => this.backend.notify_error(e),
                                        }
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .when(dtm_param_invalid, |this| {
                        this.child(Tag::warning().xsmall().child(loc_text(
                            "2-Wire DTM 限 0..63B 且载荷 0..3（或切 HCI H4）",
                            "2-Wire DTM 限 0..63B 且載荷 0..3（或切 HCI H4）",
                            "2-Wire DTM max 63B & payload 0..3 (or use HCI H4)",
                        )))
                    })
                    .child(
                        Button::new("ble-rx")
                            .small()
                            .label(loc_text("启动 DTM RX", "啟動 DTM RX", "Start DTM RX"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.last_rx_packets = None;
                                if let Ok(mut st) = this.rx_shared.lock() {
                                    st.last_rx_packets = None;
                                }
                                match this.protocol_mode {
                                    BleProtocolMode::HciH4 => {
                                        let h4 = vec![
                                            0x01,
                                            0x33,
                                            0x20,
                                            0x03,
                                            this.channel,
                                            phy_code,
                                            0x00,
                                        ];
                                        let label = format!(
                                            "HCI_LE_Enhanced_RX ch={} ({} MHz) phy={}",
                                            this.channel, freq_mhz, phy_name
                                        );
                                        this.send_ble_frame(&label, h4, true);
                                    }
                                    BleProtocolMode::TwoWireDtm => {
                                        match BleRfHciConsoleView::encode_two_wire_dtm(
                                            1,
                                            this.channel,
                                            0,
                                            0,
                                        ) {
                                            Ok(raw) => {
                                                let label = format!(
                                                    "2-Wire DTM RX ch={} ({} MHz)",
                                                    this.channel, freq_mhz
                                                );
                                                this.send_ble_frame(&label, raw, false);
                                            }
                                            Err(e) => this.backend.notify_error(e),
                                        }
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-end")
                            .small()
                            .danger()
                            .label(loc_text("停止测试/读计数", "停止測試/讀計數", "Stop / Read Count"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                match this.protocol_mode {
                                    BleProtocolMode::HciH4 => {
                                        this.send_ble_frame(
                                            "HCI_LE_Test_End",
                                            vec![0x01, 0x1F, 0x20, 0x00],
                                            true,
                                        );
                                    }
                                    BleProtocolMode::TwoWireDtm => {
                                        match BleRfHciConsoleView::encode_two_wire_dtm(3, 0, 0, 0) {
                                            Ok(raw) => {
                                                this.send_ble_frame("2-Wire DTM Test End", raw, false)
                                            }
                                            Err(e) => this.backend.notify_error(e),
                                        }
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("ble-import-pcap")
                            .xsmall()
                            .ghost()
                            .label("导入 PCAP 回放")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.import_pcap_file(cx);
                            })),
                    )
                    .child(
                        Button::new("ble-hci-decode-toggle")
                            .xsmall()
                            .when(self.hci_decode_view, |b| b.primary())
                            .label(if self.hci_decode_view {
                                "协议解码视图"
                            } else {
                                "原始日志视图"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hci_decode_view = !this.hci_decode_view;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-copy")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .label(loc_text("复制日志", "複製日誌", "Copy Log"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.logs.join("\n"),
                                ));
                                this.backend
                                    .notify_success(loc_text("已复制 BLE 日志", "已複製 BLE 日誌", "Copied BLE log"));
                            })),
                    )
                    .child(
                        Button::new("ble-clr")
                            .xsmall()
                            .ghost()
                            .label(loc_text("清空", "清空", "Clear"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.logs.clear();
                                this.hci_frames.clear();
                                this.last_rx_packets = None;
                                this.last_status_label =
                                    loc_text("未测量", "未測量", "N/A").into();
                                if let Ok(mut st) = this.rx_shared.lock() {
                                    st.last_rx_packets = None;
                                    st.last_command_status = None;
                                    st.rx_acc.clear();
                                    st.pending_frames.clear();
                                    st.rx_logs.clear();
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(self.render_rf_sweep_and_vendor_bar(cx))
            .child(
                div()
                    .id("ble-log-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .overflow_y_scroll()
                    .child(if self.hci_decode_view && (!self.hci_frames.is_empty() || !self.imported_pcap_frames.is_empty()) {
                        v_flex()
                            .gap_1p5()
                            .children(self.render_hci_decoded_rows(cx))
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_1()
                            .children(self.logs.iter().map(|l| div().text_xs().child(l.clone())))
                            .into_any_element()
                    }),
            )
                )
            })
    }
}
