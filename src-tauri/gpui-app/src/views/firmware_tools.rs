use crate::i18n::loc_text;
use gpui::{div, prelude::*, px, relative, rgb, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{AppConfig, BackendEvent, DesktopBackend, ProbeSummary, SwdFlashOptions};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_VIEW_LOGS: usize = 500;

// ============================================================================
// 1. BLE RF / HCI & 2-Wire UART DTM Console (Closed-Loop RX + Bidirectional PCAP)
// ============================================================================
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BleProtocolMode {
    HciH4,
    TwoWireDtm,
}

#[derive(Debug, Clone)]
struct PcapRecord {
    timestamp_us: u64,
    direction_rx: bool, // false = Host->Controller (0), true = Controller->Host (1)
    bytes: Vec<u8>,
}

struct BleRxShared {
    active_port: Option<String>,
    protocol_mode: BleProtocolMode,
    rx_acc: Vec<u8>,
    rx_frames: Vec<PcapRecord>,
    rx_logs: Vec<String>,
    last_rx_packets: Option<u16>,
    last_command_status: Option<u8>,
    #[allow(dead_code)]
    tx_expected_packets: u32,
    dirty: bool,
}

pub struct BleRfHciConsoleView {
    backend: DesktopBackend,
    ports: Vec<String>,
    selected_port_idx: usize,
    baud_idx: usize,
    protocol_mode: BleProtocolMode,
    channel: u8,
    phy_idx: usize,
    payload_idx: usize,
    len_idx: usize,
    hci_frames: Vec<PcapRecord>,
    logs: Vec<String>,
    last_rx_packets: Option<u16>,
    last_status_label: String,
    rx_shared: Arc<Mutex<BleRxShared>>,
    _rx_sub_id: u64,
}

impl Drop for BleRfHciConsoleView {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._rx_sub_id);
    }
}

impl BleRfHciConsoleView {
    pub fn new(backend: DesktopBackend, cx: &mut Context<Self>) -> Self {
        let ports: Vec<String> = backend
            .serial
            .list_ports()
            .into_iter()
            .map(|p| p.port_name)
            .collect();
        // Do not silently hijack ports[0] on startup; bind explicitly when user selects/opens/sends
        let rx_shared = Arc::new(Mutex::new(BleRxShared {
            active_port: None,
            protocol_mode: BleProtocolMode::HciH4,
            rx_acc: Vec::new(),
            rx_frames: Vec::new(),
            rx_logs: Vec::new(),
            last_rx_packets: None,
            last_command_status: None,
            tx_expected_packets: 0,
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
            st.rx_acc.extend_from_slice(&rx.data);
            if st.rx_acc.len() > 8192 {
                st.rx_acc.clear();
                return;
            }
            let ts_us = rx.timestamp_ms.saturating_mul(1000);
            match st.protocol_mode {
                BleProtocolMode::HciH4 => {
                    // Proper H4 framing: consume ACL (0x02) & SCO (0x03) packets by header length so
                    // payload bytes equal to 0x04 never false-sync as HCI Events!
                    while !st.rx_acc.is_empty() {
                        match st.rx_acc[0] {
                            0x02 => {
                                if st.rx_acc.len() < 5 {
                                    break;
                                }
                                let acl_len = u16::from_le_bytes([st.rx_acc[3], st.rx_acc[4]]) as usize;
                                let total = 5 + acl_len;
                                if st.rx_acc.len() < total {
                                    break;
                                }
                                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                                st.rx_frames.push(PcapRecord {
                                    timestamp_us: ts_us,
                                    direction_rx: true,
                                    bytes: pkt,
                                });
                                st.dirty = true;
                            }
                            0x03 => {
                                if st.rx_acc.len() < 4 {
                                    break;
                                }
                                let total = 4 + st.rx_acc[3] as usize;
                                if st.rx_acc.len() < total {
                                    break;
                                }
                                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                                st.rx_frames.push(PcapRecord {
                                    timestamp_us: ts_us,
                                    direction_rx: true,
                                    bytes: pkt,
                                });
                                st.dirty = true;
                            }
                            0x04 => {
                                if st.rx_acc.len() < 3 {
                                    break;
                                }
                                let param_len = st.rx_acc[2] as usize;
                                let total = 3 + param_len;
                                if st.rx_acc.len() < total {
                                    break;
                                }
                                let pkt: Vec<u8> = st.rx_acc.drain(..total).collect();
                                let hex: String = pkt.iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(" ");
                                if pkt[1] == 0x0E && pkt.len() >= 7 {
                                    let opcode = u16::from_le_bytes([pkt[4], pkt[5]]);
                                    let status = pkt[6];
                                    st.last_command_status = Some(status);
                                    if opcode == 0x201F && pkt.len() >= 9 {
                                        let rx_cnt = u16::from_le_bytes([pkt[7], pkt[8]]);
                                        st.last_rx_packets = Some(rx_cnt);
                                        st.rx_logs.push(format!(
                                            "[RX ← HCI_LE_Test_End] status=0x{:02X} ({}), 实测收包数={} | {}",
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
                                    st.rx_logs.push(format!("[RX ← HCI_Evt 0x{:02X}] {}", pkt[1], hex));
                                }
                                st.rx_frames.push(PcapRecord {
                                    timestamp_us: ts_us,
                                    direction_rx: true,
                                    bytes: pkt,
                                });
                                st.dirty = true;
                            }
                            _ => {
                                st.rx_acc.remove(0);
                            }
                        }
                    }
                }
                BleProtocolMode::TwoWireDtm => {
                    // Bluetooth SIG Core Spec Vol 6 Part F: 2-byte big-endian DTM events
                    while st.rx_acc.len() >= 2 {
                        let b0 = st.rx_acc[0];
                        let b1 = st.rx_acc[1];
                        st.rx_acc.drain(..2);
                        let word = u16::from_be_bytes([b0, b1]);
                        if (word & 0x8000) != 0 {
                            let pkt_count = word & 0x7FFF;
                            st.last_rx_packets = Some(pkt_count);
                            st.rx_logs.push(format!(
                                "[RX ← 2-Wire DTM Packet Report] 实测收包数={} (0x{:04X})",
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
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(Duration::from_millis(80)).await;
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
                        std::mem::take(&mut st.rx_frames),
                        st.last_rx_packets,
                        st.last_command_status,
                    ))
                }
            };
            if let Some((new_logs, new_frames, rx_pkts, status)) = pending {
                let alive = view
                    .update(cx, |v, cx| {
                        v.logs.extend(new_logs);
                        if v.logs.len() > MAX_VIEW_LOGS {
                            let drop_n = v.logs.len() - MAX_VIEW_LOGS;
                            v.logs.drain(..drop_n);
                        }
                        v.hci_frames.extend(new_frames);
                        const MAX_HCI_FRAMES: usize = 20_000;
                        if v.hci_frames.len() > MAX_HCI_FRAMES {
                            let drop_f = v.hci_frames.len() - MAX_HCI_FRAMES;
                            v.hci_frames.drain(..drop_f);
                        }
                        if rx_pkts.is_some() {
                            v.last_rx_packets = rx_pkts;
                        }
                        if let Some(s) = status {
                            v.last_status_label = if s == 0 { "OK (0x00)".into() } else { format!("ERR (0x{:02X})", s) };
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
            ports,
            selected_port_idx: 0,
            baud_idx: 1, // 115200 default; 19200 available for standard 2-Wire DTM
            protocol_mode: BleProtocolMode::HciH4,
            channel: 19,
            phy_idx: 0,
            payload_idx: 0,
            len_idx: 2, // 37 bytes default
            hci_frames: Vec::new(),
            logs: vec![
                "[HCI/DTM] 就绪 — 支持标准 HCI H4 与蓝牙 2-Wire UART DTM 双向收发、实测收包计数与真实 TX+RX Wireshark PCAP 导出。".into(),
            ],
            last_rx_packets: None,
            last_status_label: "未测量".into(),
            rx_shared,
            _rx_sub_id: sub_id,
        }
    }

    fn sync_rx_binding(&self) {
        if let Ok(mut st) = self.rx_shared.lock() {
            st.active_port = self.ports.get(self.selected_port_idx).cloned();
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

    fn send_ble_frame(&mut self, label: &str, raw_bytes: Vec<u8>, is_hci_h4: bool) {
        let hex_str: String = raw_bytes
            .iter()
            .map(|b| format!("{:02X}", b))
            .collect::<Vec<_>>()
            .join(" ");
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_log(format!("[ERR] 未选择串口，已拒绝发送 {}（不污染 PCAP）", label));
            self.backend.notify_error("请先在串口终端打开或选择 HCI/DTM 串口");
            return;
        };
        if !self.backend.serial.is_open(&port) {
            self.push_log(format!(
                "[ERR] 串口 {} 未打开，已拒绝发送 {}（请先点击「打开串口」或前往串口终端连接）",
                port, label
            ));
            self.backend.notify_warn(format!("串口 {} 未打开，无法下发射频指令", port));
            return;
        }
        self.sync_rx_binding();
        match self.backend.serial.send(&port, &raw_bytes) {
            Ok(n) => {
                if is_hci_h4 {
                    let ts_us = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_micros() as u64)
                        .unwrap_or(0);
                    self.hci_frames.push(PcapRecord {
                        timestamp_us: ts_us,
                        direction_rx: false,
                        bytes: raw_bytes,
                    });
                    if self.hci_frames.len() > MAX_BLE_PCAP_FRAMES {
                        let excess = self.hci_frames.len() - MAX_BLE_PCAP_FRAMES;
                        self.hci_frames.drain(..excess);
                    }
                }
                self.push_log(format!("[TX → {} ({}B)] {} | {}", port, n, label, hex_str));
            }
            Err(e) => {
                self.push_log(format!("[TX ERR {}] {} -> {}", port, label, e));
                self.backend.notify_error(format!("发送射频指令失败: {}", e));
            }
        }
    }

    /// Encode standard Bluetooth SIG 2-Wire UART DTM 16-bit big-endian command (Vol 6, Part F).
    /// Strictly validates ranges instead of silently bit-masking invalid values.
    /// cmd: 0=Test Setup, 1=Receiver Test, 2=Transmitter Test, 3=Test End.
    fn encode_two_wire_dtm(cmd: u8, freq_ch: u8, len_bytes: u8, pkt_payload: u8) -> Result<Vec<u8>, String> {
        if cmd > 3 {
            return Err(format!("2-Wire DTM 命令码超范围: {} (有效 0..=3)", cmd));
        }
        if freq_ch > 39 {
            return Err(format!("BLE RF 信道超范围: {} (有效 0..=39)", freq_ch));
        }
        if len_bytes > 63 {
            return Err(format!("2-Wire DTM 长度超范围: {} B (协议上限 0..=63 B，扩展长度需切换 HCI H4)", len_bytes));
        }
        if pkt_payload > 3 {
            return Err(format!("2-Wire DTM 载荷码 0x{:02X} 不受支持 (仅支持 0x00..=0x03，All 1s/0s 需切换 HCI H4)", pkt_payload));
        }
        let word: u16 = ((cmd as u16) << 14)
            | ((freq_ch as u16) << 8)
            | ((len_bytes as u16) << 2)
            | (pkt_payload as u16);
        Ok(word.to_be_bytes().to_vec())
    }

    fn build_pcap_bytes(frames: &[PcapRecord]) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + frames.len() * 32);
        // Standard PCAP Global Header (Little Endian, LinkType 201 = DLT_BLUETOOTH_HCI_H4_WITH_PHDR)
        out.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&65535u32.to_le_bytes());
        out.extend_from_slice(&201u32.to_le_bytes());

        for rec in frames {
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
}

impl Render for BleRfHciConsoleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let blue: Hsla = rgb(0x3b82f6).into();
        let phys = [("LE 1M", 1u8), ("LE 2M", 2u8), ("LE Coded S=8", 3u8), ("LE Coded S=2", 4u8)];
        let (phy_name, phy_code) = phys[self.phy_idx % phys.len()];
        let (payload_name, payload_code) = BLE_PAYLOADS[self.payload_idx % BLE_PAYLOADS.len()];
        let pkt_len = BLE_LENGTHS[self.len_idx % BLE_LENGTHS.len()];
        let dtm_param_invalid = self.protocol_mode == BleProtocolMode::TwoWireDtm
            && (pkt_len > 63 || payload_code > 3);
        let freq_mhz = 2402 + (self.channel as u16) * 2;
        let active_port = self
            .ports
            .get(self.selected_port_idx)
            .cloned()
            .unwrap_or_else(|| "无串口".into());
        let port_open = self.backend.serial.is_open(&active_port);
        let rx_pkt_label = match self.last_rx_packets {
            Some(cnt) => format!("实测 RX: {} pkts", cnt),
            None => "实测 RX: 未测量".into(),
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
                                    .w(px(32.))
                                    .h(px(32.))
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
                                        "BLE RF 射频定频 & HCI / 2-Wire DTM 控制台",
                                        "BLE RF 射頻定頻 & HCI / 2-Wire DTM 控制台",
                                        "BLE RF DTM & HCI Console",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(
                                        "支持 HCI H4 与标准 2-Wire UART DTM 双向解析应答（TX 功率由芯片固件/厂商 HCI 命令控制）",
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(Tag::info().small().child(format!(
                                "CH {} ({} MHz) · {}",
                                self.channel, freq_mhz, phy_name
                            )))
                            .child(Tag::success().small().child(rx_pkt_label))
                            .child(Tag::secondary().small().child(format!("应答: {}", self.last_status_label)))
                            .child(
                                Button::new("ble-export-pcap")
                                    .small()
                                    .label(format!("导出 PCAP ({})", self.hci_frames.len()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.hci_frames.is_empty() {
                                            this.backend.notify_warn("当前暂无真实收发的 HCI 帧可导出");
                                            return;
                                        }
                                        let pcap = BleRfHciConsoleView::build_pcap_bytes(&this.hci_frames);
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("Wireshark PCAP", &["pcap"])
                                                        .set_file_name("ble_hci_capture.pcap")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, pcap)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("HCI PCAP 已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            ),
                    ),
            )
            // Row 1: Mode, Port binding & RF Parameters
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
                    .flex_wrap()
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
                                BleProtocolMode::TwoWireDtm => "协议: 2-Wire DTM (1M/0-63B)",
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
                        Button::new("ble-port-cycle")
                            .xsmall()
                            .label(format!("串口: {} ({})", active_port, if port_open { "已连" } else { "未开" }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.ports.is_empty() {
                                    this.selected_port_idx = (this.selected_port_idx + 1) % this.ports.len();
                                    this.sync_rx_binding();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-baud-cycle")
                            .xsmall()
                            .label(format!("波特率: {}", BLE_BAUD_PRESETS[self.baud_idx % BLE_BAUD_PRESETS.len()]))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.baud_idx = (this.baud_idx + 1) % BLE_BAUD_PRESETS.len();
                                cx.notify();
                            })),
                    )
                    .child({
                        let sel_baud = BLE_BAUD_PRESETS[self.baud_idx % BLE_BAUD_PRESETS.len()];
                        Button::new("ble-port-open")
                            .xsmall()
                            .label(if port_open { "断开串口".to_string() } else { format!("打开 {}", sel_baud) })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(port) = this.ports.get(this.selected_port_idx).cloned() else {
                                    return;
                                };
                                let backend = this.backend.clone();
                                let currently_open = backend.serial.is_open(&port);
                                let baud = BLE_BAUD_PRESETS[this.baud_idx % BLE_BAUD_PRESETS.len()];
                                cx.spawn(async move |view, cx| {
                                    let res: Result<String, String> = cx
                                        .background_executor()
                                        .spawn(async move {
                                            if currently_open {
                                                backend.serial.close(&port);
                                                Ok(format!("已断开 {}", port))
                                            } else {
                                                backend.serial.open(&port, baud, false)?;
                                                Ok(format!("已打开 {} @ {}", port, baud))
                                            }
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        match res {
                                            Ok(m) => {
                                                v.sync_rx_binding();
                                                v.push_log(format!("[PORT] {}", m));
                                            }
                                            Err(e) => {
                                                v.push_log(format!("[PORT ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }))
                    })
                    .child(
                        Button::new("ble-port-refresh")
                            .xsmall()
                            .ghost()
                            .label("刷新串口")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let backend = this.backend.clone();
                                cx.spawn(async move |view, cx| {
                                    let list: Vec<String> = cx
                                        .background_executor()
                                        .spawn(async move {
                                            backend.serial.list_ports().into_iter().map(|p| p.port_name).collect()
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
                    .when(self.protocol_mode == BleProtocolMode::HciH4, |this| {
                        this.child(Button::new("ble-phy").xsmall().label(format!("PHY: {}", phy_name)).on_click(cx.listener(|this, _, _, cx| {
                            this.phy_idx = (this.phy_idx + 1) % 4;
                            cx.notify();
                        })))
                    })
                    .child(Button::new("ble-payload").xsmall().label(format!("Payload: {}", payload_name)).on_click(cx.listener(|this, _, _, cx| {
                        this.payload_idx = (this.payload_idx + 1) % BLE_PAYLOADS.len();
                        cx.notify();
                    })))
                    .child(Button::new("ble-len").xsmall().label(format!("包长: {} B", pkt_len)).on_click(cx.listener(|this, _, _, cx| {
                        this.len_idx = (this.len_idx + 1) % BLE_LENGTHS.len();
                        cx.notify();
                    }))),
            )
            // Row 2: Channel & DTM Action triggers
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(Button::new("ble-ch-dec").small().label("CH -").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = this.channel.saturating_sub(1);
                        cx.notify();
                    })))
                    .child(Button::new("ble-ch-inc").small().label("CH +").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = (this.channel + 1).min(39);
                        cx.notify();
                    })))
                    .child(Button::new("ble-ch0").xsmall().ghost().label("CH0").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = 0;
                        cx.notify();
                    })))
                    .child(Button::new("ble-ch19").xsmall().ghost().label("CH19").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = 19;
                        cx.notify();
                    })))
                    .child(Button::new("ble-ch39").xsmall().ghost().label("CH39").on_click(cx.listener(|this, _, _, cx| {
                        this.channel = 39;
                        cx.notify();
                    })))
                    .child(Button::new("ble-reset").small().label("Reset").on_click(cx.listener(|this, _, _, cx| {
                        match this.protocol_mode {
                            BleProtocolMode::HciH4 => {
                                this.send_ble_frame("HCI_Reset", vec![0x01, 0x03, 0x0C, 0x00], true);
                            }
                            BleProtocolMode::TwoWireDtm => {
                                match BleRfHciConsoleView::encode_two_wire_dtm(0, 0, 0, 0) {
                                    Ok(raw) => this.send_ble_frame("DTM_Reset", raw, false),
                                    Err(e) => this.backend.notify_error(e),
                                }
                            }
                        }
                        cx.notify();
                    })))
                    .child(Button::new("ble-tx").small().primary().disabled(dtm_param_invalid).label("启动 DTM TX").on_click(cx.listener(move |this, _, _, cx| {
                        match this.protocol_mode {
                            BleProtocolMode::HciH4 => {
                                let h4 = vec![0x01, 0x34, 0x20, 0x04, this.channel, pkt_len, payload_code, phy_code];
                                let label = format!(
                                    "HCI_LE_Enhanced_TX ch={} ({} MHz) len={} payload={} phy={}",
                                    this.channel, freq_mhz, pkt_len, payload_name, phy_name
                                );
                                this.send_ble_frame(&label, h4, true);
                            }
                            BleProtocolMode::TwoWireDtm => {
                                match BleRfHciConsoleView::encode_two_wire_dtm(2, this.channel, pkt_len, payload_code) {
                                    Ok(raw) => {
                                        let label = format!(
                                            "2-Wire DTM TX ch={} ({} MHz) len={} payload={}",
                                            this.channel, freq_mhz, pkt_len, payload_name
                                        );
                                        this.send_ble_frame(&label, raw, false);
                                    }
                                    Err(e) => {
                                        this.backend.notify_error(e);
                                    }
                                }
                            }
                        }
                        cx.notify();
                    })))
                    .when(dtm_param_invalid, |this| {
                        this.child(Tag::warning().xsmall().child("2-Wire DTM 限 0..63B 且载荷 0..3（或切 HCI H4）"))
                    })
                    .child(Button::new("ble-rx").small().label("启动 DTM RX").on_click(cx.listener(move |this, _, _, cx| {
                        this.last_rx_packets = None;
                        if let Ok(mut st) = this.rx_shared.lock() {
                            st.last_rx_packets = None;
                        }
                        match this.protocol_mode {
                            BleProtocolMode::HciH4 => {
                                let h4 = vec![0x01, 0x33, 0x20, 0x03, this.channel, phy_code, 0x00];
                                let label = format!("HCI_LE_Enhanced_RX ch={} ({} MHz) phy={}", this.channel, freq_mhz, phy_name);
                                this.send_ble_frame(&label, h4, true);
                            }
                            BleProtocolMode::TwoWireDtm => {
                                match BleRfHciConsoleView::encode_two_wire_dtm(1, this.channel, 0, 0) {
                                    Ok(raw) => {
                                        let label = format!("2-Wire DTM RX ch={} ({} MHz)", this.channel, freq_mhz);
                                        this.send_ble_frame(&label, raw, false);
                                    }
                                    Err(e) => this.backend.notify_error(e),
                                }
                            }
                        }
                        cx.notify();
                    })))
                    .child(Button::new("ble-end").small().danger().label("停止测试/读计数").on_click(cx.listener(|this, _, _, cx| {
                        match this.protocol_mode {
                            BleProtocolMode::HciH4 => {
                                this.send_ble_frame("HCI_LE_Test_End", vec![0x01, 0x1F, 0x20, 0x00], true);
                            }
                            BleProtocolMode::TwoWireDtm => {
                                match BleRfHciConsoleView::encode_two_wire_dtm(3, 0, 0, 0) {
                                    Ok(raw) => this.send_ble_frame("2-Wire DTM Test End", raw, false),
                                    Err(e) => this.backend.notify_error(e),
                                }
                            }
                        }
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .child(Button::new("ble-copy").xsmall().ghost().icon(IconName::Copy).label("复制日志").on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.logs.join("\n")));
                        this.backend.notify_success("已复制 BLE HCI/DTM 日志");
                    })))
                    .child(Button::new("ble-clr").xsmall().ghost().label("清空").on_click(cx.listener(|this, _, _, cx| {
                        this.logs.clear();
                        this.hci_frames.clear();
                        this.last_rx_packets = None;
                        this.last_status_label = "未测量".into();
                        if let Ok(mut st) = this.rx_shared.lock() {
                            st.last_rx_packets = None;
                            st.last_command_status = None;
                            st.rx_acc.clear();
                            st.rx_frames.clear();
                            st.rx_logs.clear();
                        }
                        cx.notify();
                    }))),
            )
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
                    .child(
                        v_flex()
                            .gap_1()
                            .children(self.logs.iter().map(|l| div().text_xs().child(l.clone()))),
                    ),
            )
    }
}

// ============================================================================
// 2. SWD PyOCD Flasher (Multi-Probe Safe + Real RPC Options + Watch & Auto-Flash)
// ============================================================================
const TARGET_MCUS: [(&str, u32); 5] = [
    ("cortex_m", 0x0800_0000),
    ("ing9188xx", 0x0200_0000),
    ("ing9168xx", 0x0200_0000),
    ("stm32f4xx", 0x0800_0000),
    ("nrf52840", 0x0000_0000),
];
const SWD_CLOCK_KHZ: [u32; 4] = [100, 1000, 4000, 10000];

pub struct PyocdFlasherView {
    backend: DesktopBackend,
    probe_list: Vec<ProbeSummary>,
    selected_probe_idx: usize,
    firmware_input: Entity<InputState>,
    bin_base_input: Entity<InputState>,
    pack_path: Option<String>,
    target_idx: usize,
    swd_clock_idx: usize,
    after_flash_idx: usize, // 0=reset, 1=halt, 2=none
    verify_after_flash: bool,
    watch_auto_flash: bool,
    last_watched_mtime: Option<SystemTime>,
    is_busy: bool,
    confirm_erase_pending: bool,
    flash_progress: Option<(f32, String)>,
    recent_files: Vec<String>,
    target_select: Entity<SelectState<Vec<String>>>,
    clock_select: Entity<SelectState<Vec<String>>>,
    logs: Vec<String>,
    _subscriptions: Vec<Subscription>,
}

impl PyocdFlasherView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = AppConfig::load();
        let recent_files = cfg.recent_firmware_files.clone();
        let default_fw = recent_files.first().cloned().unwrap_or_default();
        let firmware_input = cx.new(|cx| {
            let inp = InputState::new(window, cx)
                .placeholder("点击「选择固件」、拖入窗口或粘贴路径 (.bin / .hex / .elf / .axf)...");
            if default_fw.is_empty() {
                inp
            } else {
                inp.default_value(default_fw)
            }
        });
        let bin_base_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("BIN 基址 (默认按芯片)")
        });
        let target_items: Vec<String> = TARGET_MCUS.iter().map(|(s, _)| (*s).to_string()).collect();
        let target_select = cx.new(|cx| SelectState::new(target_items, Some(IndexPath::default().row(0)), window, cx));
        let clock_items: Vec<String> = vec!["100 kHz".into(), "1 MHz".into(), "4 MHz".into(), "10 MHz".into()];
        let clock_select = cx.new(|cx| SelectState::new(clock_items, Some(IndexPath::default().row(2)), window, cx));
        let t_sub = cx.subscribe_in(&target_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                if let Some(pos) = TARGET_MCUS.iter().position(|(t, _)| *t == chosen.as_str()) {
                    this.target_idx = pos;
                }
                cx.notify();
            }
        });
        let c_sub = cx.subscribe_in(&clock_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.swd_clock_idx = match chosen.as_str() {
                    "100 kHz" => 0,
                    "1 MHz" => 1,
                    "4 MHz" => 2,
                    _ => 3,
                };
                cx.notify();
            }
        });

        // Background Watch & Auto-Flash mtime watcher (1s poll when enabled)
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let watch_info = view
                .update(cx, |v, cx| {
                    if !v.watch_auto_flash || v.is_busy {
                        return None;
                    }
                    let path = v.firmware_input.read(cx).value().trim().to_string();
                    if path.is_empty() {
                        return None;
                    }
                    Some((path, v.last_watched_mtime))
                })
                .ok()
                .flatten();
            let Some((path, prev_mtime)) = watch_info else {
                continue;
            };
            let current_mtime = cx
                .background_executor()
                .spawn(async move { std::fs::metadata(&path).and_then(|m| m.modified()).ok() })
                .await;
            if let Some(cur) = current_mtime {
                let changed = match prev_mtime {
                    None => false,
                    Some(prev) => cur > prev,
                };
                let _ = view.update(cx, |v, cx| {
                    v.last_watched_mtime = Some(cur);
                    if changed && v.watch_auto_flash && !v.is_busy {
                        v.push_log("[AUTO-FLASH] 检测到固件文件更新，自动触发 SWD 烧录...".into());
                        v.start_flash(cx);
                    }
                });
            }
        })
        .detach();

        Self {
            backend,
            probe_list: Vec::new(),
            selected_probe_idx: 0,
            firmware_input,
            bin_base_input,
            pack_path: None,
            target_idx: 0,
            swd_clock_idx: 2,
            after_flash_idx: 0,
            verify_after_flash: true,
            watch_auto_flash: false,
            last_watched_mtime: None,
            is_busy: false,
            confirm_erase_pending: false,
            flash_progress: None,
            recent_files,
            target_select,
            clock_select,
            logs: vec!["[SWD] 支持多探针选择、全片擦除、校验、读出、文件拖放与「编译自动烧录 (Watch & Flash)」".into()],
            _subscriptions: vec![t_sub, c_sub],
        }
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > MAX_VIEW_LOGS {
            let drop_n = self.logs.len() - MAX_VIEW_LOGS;
            self.logs.drain(..drop_n);
        }
    }

    fn current_flash_options(&self) -> SwdFlashOptions {
        let (target, _) = TARGET_MCUS[self.target_idx % TARGET_MCUS.len()];
        let swd_khz = SWD_CLOCK_KHZ[self.swd_clock_idx % SWD_CLOCK_KHZ.len()];
        let probe_id = self
            .probe_list
            .get(self.selected_probe_idx)
            .map(|p| p.probe_id())
            .or_else(|| self.backend.debug_probe.selected_probe_id());
        let after = match self.after_flash_idx % 3 {
            1 => "halt",
            2 => "none",
            _ => "reset",
        };
        SwdFlashOptions {
            probe_id,
            target_override: Some(target.to_string()),
            swd_khz: Some(swd_khz),
            pack_path: self.pack_path.clone(),
            after_flash: Some(after.into()),
            base_address: None,
        }
    }

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        if !cfg.recent_firmware_files.is_empty() {
            self.recent_files = cfg.recent_firmware_files.clone();
        }
        cx.notify();
    }

    pub fn load_firmware_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if path.trim().is_empty() {
            return;
        }
        self.firmware_input.update(cx, |st, cx| st.set_value(path.clone(), window, cx));
        self.last_watched_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        self.record_recent_file(&path);
        self.push_log(format!("[FILE] 已载入固件: {}", path));
        self.backend.notify_info(format!("已载入固件: {}", path));
        cx.notify();
    }

    fn record_recent_file(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != trimmed);
        self.recent_files.insert(0, trimmed.to_string());
        if self.recent_files.len() > 8 {
            self.recent_files.truncate(8);
        }
        if !cfg!(test) {
            let trimmed_owned = trimmed.to_string();
            std::thread::spawn(move || {
                let _ = AppConfig::update(|cfg| cfg.push_recent_firmware(&trimmed_owned));
            });
        }
    }

    fn start_flash(&mut self, cx: &mut Context<Self>) {
        let path = self.firmware_input.read(cx).value().trim().to_string();
        if path.is_empty() {
            self.push_log("[WARN] 请先选择或输入固件文件路径 (.bin/.hex/.elf)".into());
            self.backend.notify_warn("请先选择固件文件");
            cx.notify();
            return;
        }
        if self.is_busy {
            self.backend.notify_warn("当前已有 SWD 任务正在执行，请等待完成");
            return;
        }
        self.record_recent_file(&path);
        let opts = self.current_flash_options();
        let (_, default_base) = TARGET_MCUS[self.target_idx % TARGET_MCUS.len()];
        let verify = self.verify_after_flash;
        let base_raw = self.bin_base_input.read(cx).value().trim().to_string();
        let custom_base = if !base_raw.is_empty() {
            let clean = base_raw.trim_start_matches("0x").trim_start_matches("0X");
            match u32::from_str_radix(clean, 16) {
                Ok(a) => Some(a),
                Err(_) => {
                    self.backend.notify_error(format!("无效的 BIN 基地址: {}", base_raw));
                    return;
                }
            }
        } else {
            None
        };
        let eff_base = custom_base.unwrap_or(default_base);
        let mut opts = opts;
        if path.to_lowercase().ends_with(".bin") {
            opts.base_address = Some(eff_base);
        }
        let backend = self.backend.clone();
        self.is_busy = true;
        self.flash_progress = Some((0.25, format!("阶段 1/2: 正在连接 SWD ({:?}) 下载固件...", opts.target_override.as_deref().unwrap_or("cortex_m"))));
        self.push_log(format!(
            "[FLASH] 开始烧录: {} | target={} | base=0x{:08X} | clock={} kHz | after={:?} | probe={} | Verify={}",
            path,
            opts.target_override.as_deref().unwrap_or("auto"),
            eff_base,
            opts.swd_khz.unwrap_or(4000),
            opts.after_flash.as_deref().unwrap_or("reset"),
            opts.probe_id.as_deref().unwrap_or("auto"),
            verify
        ));
        cx.notify();

        cx.spawn(async move |view, cx| {
            let path_c = path.clone();
            let backend_c = backend.clone();
            let res: Result<(String, String), String> = cx
                .background_executor()
                .spawn(async move {
                    let out = backend_c.debug_probe.flash_firmware_with_options(&path_c, &opts)?;
                    let is_bin = path_c.to_lowercase().ends_with(".bin");
                    if verify && is_bin {
                        let local_bytes = std::fs::read(&path_c)
                            .map_err(|e| format!("读取本地固件进行校验失败: {}", e))?;
                        let total_len = local_bytes.len();
                        let check_total = total_len.min(64 * 1024);
                        let mut offset = 0usize;
                        while offset < check_total {
                            let chunk_len = (check_total - offset).min(4096);
                            let cur_addr = eff_base.checked_add(offset as u32).ok_or("校验地址溢出")?;
                            let readback = backend_c.debug_probe.read_memory_for_probe(
                                cur_addr,
                                chunk_len,
                                opts.swd_khz.unwrap_or(4000),
                                opts.probe_id.as_deref(),
                            )?;
                            if readback.bytes.len() != chunk_len
                                || readback.bytes.as_slice() != &local_bytes[offset..offset + chunk_len]
                            {
                                return Err(format!(
                                    "烧录后校验失败 (MISMATCH @ 0x{:08X}，已核对 {}/{} B)！请核对目标芯片基地址或供电稳定度。",
                                    cur_addr, offset, total_len
                                ));
                            }
                            offset += chunk_len;
                        }
                        let note = if check_total == total_len {
                            format!("烧录并全量校验完成 ({} B / 100%)", total_len)
                        } else {
                            format!("烧录并首部 64KB 校验通过 ({}/{} B)", check_total, total_len)
                        };
                        return Ok((
                            format!("{} | Verify(0x{:08X} {}/{} B): PASS", out, eff_base, check_total, total_len),
                            note,
                        ));
                    } else if verify && !is_bin {
                        return Ok((
                            format!("{} | [注意] HEX/ELF 未执行独立 SWD 字节回读校验（仅 .bin 支持按基址回读比对）", out),
                            "烧录完成（HEX/ELF 未做独立回读校验）".into(),
                        ));
                    }
                    Ok((out.to_string(), "烧录完成 (未开启回读校验)".into()))
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                match res {
                    Ok((val, progress_label)) => {
                        v.flash_progress = Some((1.0, progress_label.clone()));
                        v.push_log(format!("[FLASH OK] {}", val));
                        backend.notify_success(progress_label);
                    }
                    Err(e) => {
                        v.flash_progress = None;
                        v.push_log(format!("[FLASH ERR] {}", e));
                        backend.notify_error(format!("烧录失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for PyocdFlasherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let amber: Hsla = rgb(0xf59e0b).into();
        let clocks = ["100 kHz", "1 MHz", "4 MHz", "10 MHz"];
        let active_probe_label = self
            .probe_list
            .get(self.selected_probe_idx)
            .map(|p| format!("{} [{}]", p.identifier, p.probe_id()))
            .unwrap_or_else(|| "未扫描 / 自动单探针".into());

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(amber.opacity(0.14))
                                    .border_1()
                                    .border_color(amber.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::ArrowUp).small().text_color(amber)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "SWD 固件烧录器 (DAPLink & J-Link)",
                                        "SWD 韌體燒錄器 (DAPLink & J-Link)",
                                        "SWD Firmware Flasher (DAPLink & J-Link)",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(
                                        "多探针安全绑定 · 支持全片擦除、严格校验与编译自动烧录 (Watch & Flash)",
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Tag::info().small().child(self.backend.debug_probe.mode().short_badge()))
                            .child(Tag::warning().small().child(format!("SWD Clock: {}", clocks[self.swd_clock_idx]))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_3()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(Button::new("swd-scan").small().primary().disabled(self.is_busy).label("扫描探针").on_click(cx.listener(|this, _, _, cx| {
                        if this.is_busy {
                            return;
                        }
                        this.is_busy = true;
                        let backend = this.backend.clone();
                        this.push_log("[PROBE] 正在后台扫描 SWD 探针...".into());
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move { backend.debug_probe.list_probes() })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.is_busy = false;
                                match res {
                                    Ok(list) => {
                                        if list.is_empty() {
                                            v.probe_list.clear();
                                            v.selected_probe_idx = 0;
                                            v.backend.debug_probe.set_selected_probe_id(None);
                                            v.push_log("[PROBE] 未检测到已连接的 DAPLink / J-Link / ST-Link".into());
                                            v.backend.notify_warn("未检测到 SWD 调试探针");
                                        } else {
                                            let desc: Vec<String> = list
                                                .iter()
                                                .map(|p| format!("{} [{} · {}]", p.identifier, p.probe_id(), p.backend))
                                                .collect();
                                            v.probe_list = list;
                                            v.selected_probe_idx = 0;
                                            if v.probe_list.len() == 1 {
                                                v.backend.debug_probe.set_selected_probe_id(Some(v.probe_list[0].probe_id()));
                                                v.push_log(format!("[PROBE] 发现 1 个探针并已自动选中: {}", desc[0]));
                                                v.backend.notify_success("发现 1 个 SWD 探针并已选中");
                                            } else {
                                                v.backend.debug_probe.set_selected_probe_id(None);
                                                v.push_log(format!(
                                                    "[PROBE] 发现 {} 个探针（为防误操作未自动选中，请点击探针切换按钮显式指定目标）: {}",
                                                    v.probe_list.len(),
                                                    desc.join("; ")
                                                ));
                                                v.backend.notify_warn(format!("发现 {} 个 SWD 探针，请点击探针按钮显式指定目标", v.probe_list.len()));
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        v.push_log(format!("[PROBE ERR] {}", e));
                                        v.backend.notify_error(e);
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .when(!self.probe_list.is_empty(), |this| {
                        this.child(
                            Button::new("swd-probe-cycle")
                                .small()
                                .label(format!("探针({}/{}): {}", self.selected_probe_idx + 1, self.probe_list.len(), active_probe_label))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.probe_list.is_empty() {
                                        this.selected_probe_idx = (this.selected_probe_idx + 1) % this.probe_list.len();
                                        let id = this.probe_list[this.selected_probe_idx].probe_id();
                                        this.backend.debug_probe.set_selected_probe_id(Some(id));
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(div().w(px(135.)).child(Select::new(&self.target_select).small()))
                    .child(div().w(px(100.)).child(Select::new(&self.clock_select).small()))
                    .child(Button::new("swd-pack").small().label(if self.pack_path.is_some() { "已加载 .pack" } else { "导入 CMSIS-Pack" }).on_click(cx.listener(|this, _, _, cx| {
                        let backend = this.backend.clone();
                        cx.spawn(async move |view, cx| {
                            let picked = cx
                                .background_executor()
                                .spawn(async move {
                                    rfd::FileDialog::new()
                                        .add_filter("CMSIS-Pack", &["pack"])
                                        .pick_file()
                                })
                                .await;
                            if let Some(p) = picked {
                                let p_str = p.display().to_string();
                                let _ = view.update(cx, |v, cx| {
                                    v.pack_path = Some(p_str.clone());
                                    v.push_log(format!("[PACK] 已加载 CMSIS-Pack: {}", p_str));
                                    backend.notify_success(format!("已导入 Pack: {}", p.file_name().and_then(|s| s.to_str()).unwrap_or("pack")));
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-after").small().label(match self.after_flash_idx % 3 {
                        1 => "烧后:挂起",
                        2 => "烧后:保持",
                        _ => "烧后:复位",
                    }).on_click(cx.listener(|this, _, _, cx| {
                        this.after_flash_idx = (this.after_flash_idx + 1) % 3;
                        cx.notify();
                    })))
                    .child(Button::new("swd-reset").small().disabled(self.is_busy).label("SWD 复位").on_click(cx.listener(|this, _, _, cx| {
                        if this.is_busy {
                            return;
                        }
                        this.is_busy = true;
                        let backend = this.backend.clone();
                        let opts = this.current_flash_options();
                        this.push_log("[RESET] 正在后台执行 SWD 复位...".into());
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move { backend.debug_probe.reset_target(false, &opts) })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.is_busy = false;
                                match res {
                                    Ok(val) => {
                                        v.push_log(format!("[RESET OK] {}", val));
                                        v.backend.notify_success("SWD 复位完成");
                                    }
                                    Err(e) => {
                                        v.push_log(format!("[RESET ERR] {}", e));
                                        v.backend.notify_error(format!("SWD 复位失败: {}", e));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-halt").small().disabled(self.is_busy).label("复位并挂起").on_click(cx.listener(|this, _, _, cx| {
                        if this.is_busy {
                            return;
                        }
                        this.is_busy = true;
                        let backend = this.backend.clone();
                        let opts = this.current_flash_options();
                        this.push_log("[RESET+HALT] 正在后台执行复位并挂起...".into());
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move { backend.debug_probe.reset_target(true, &opts) })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.is_busy = false;
                                match res {
                                    Ok(val) => {
                                        v.push_log(format!("[RESET+HALT OK] {}", val));
                                        v.backend.notify_success("目标已复位并挂起");
                                    }
                                    Err(e) => {
                                        v.push_log(format!("[RESET+HALT ERR] {}", e));
                                        v.backend.notify_error(format!("复位挂起失败: {}", e));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-erase").small().danger().disabled(self.is_busy).label(if self.confirm_erase_pending { "再次点击确认擦除!" } else { "全片擦除" }).on_click(cx.listener(|this, _, _, cx| {
                        if this.is_busy {
                            return;
                        }
                        if !this.confirm_erase_pending {
                            this.confirm_erase_pending = true;
                            this.backend.notify_warn("破坏性操作：请再次点击「再次点击确认擦除!」以执行全片擦除");
                            cx.notify();
                            return;
                        }
                        this.confirm_erase_pending = false;
                        let backend = this.backend.clone();
                        let opts = this.current_flash_options();
                        let target = opts.target_override.clone().unwrap_or_else(|| "cortex_m".into());
                        this.is_busy = true;
                        this.flash_progress = Some((0.35, format!("正在擦除目标 {} Flash...", target)));
                        this.push_log(format!("[ERASE] 请求全片擦除 (Target: {}) ...", target));
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move { backend.debug_probe.erase_flash(&opts) })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.is_busy = false;
                                match res {
                                    Ok(val) => {
                                        v.flash_progress = Some((1.0, "全片擦除完成 (100%)".into()));
                                        v.push_log(format!("[ERASE OK] {}", val));
                                        v.backend.notify_success("目标芯片 Flash 擦除完成");
                                    }
                                    Err(e) => {
                                        v.flash_progress = None;
                                        v.push_log(format!("[ERASE ERR] {}", e));
                                        v.backend.notify_error(format!("擦除失败: {}", e));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-readout").small().disabled(self.is_busy).label("读出 Flash (4KB .bin)").on_click(cx.listener(|this, _, _, cx| {
                        if this.is_busy {
                            this.backend.notify_warn("当前已有 SWD 任务正在执行，请等待完成");
                            return;
                        }
                        this.is_busy = true;
                        this.confirm_erase_pending = false;
                        let backend = this.backend.clone();
                        let (target, default_base) = TARGET_MCUS[this.target_idx % TARGET_MCUS.len()];
                        let base_raw = this.bin_base_input.read(cx).value().trim().to_string();
                        let base_addr = if base_raw.is_empty() {
                            default_base
                        } else if let Some(h) = base_raw.strip_prefix("0x").or_else(|| base_raw.strip_prefix("0X")) {
                            u32::from_str_radix(h, 16).unwrap_or(default_base)
                        } else {
                            base_raw.parse::<u32>().unwrap_or(default_base)
                        };
                        let opts = this.current_flash_options();
                        this.flash_progress = Some((0.25, format!("正在从 0x{:08X} ({}) 读出 4KB Flash...", base_addr, target)));
                        this.push_log(format!("[READOUT] 开始从 0x{:08X} ({}) 读出 4096 B Flash ...", base_addr, target));
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res: Result<String, String> = cx
                                .background_executor()
                                .spawn(async move {
                                    let mem = backend.debug_probe.read_memory_for_probe(
                                        base_addr,
                                        4096,
                                        opts.swd_khz.unwrap_or(4000),
                                        opts.probe_id.as_deref(),
                                    )?;
                                    let save_p = rfd::FileDialog::new()
                                        .add_filter("Flash Binary", &["bin"])
                                        .set_file_name(format!("flash_readout_0x{:08X}.bin", base_addr))
                                        .save_file();
                                    if let Some(p) = save_p {
                                        std::fs::write(&p, &mem.bytes).map_err(|e| e.to_string())?;
                                        Ok(format!("已读出 {} B ({}) → {}", mem.bytes.len(), mem.backend_used, p.display()))
                                    } else {
                                        Ok(format!("已读出 {} B ({})，用户取消保存", mem.bytes.len(), mem.backend_used))
                                    }
                                })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.is_busy = false;
                                match res {
                                    Ok(msg) => {
                                        v.flash_progress = Some((1.0, "Flash 读出完成".into()));
                                        v.push_log(format!("[READOUT OK] {}", msg));
                                        v.backend.notify_success(msg);
                                    }
                                    Err(e) => {
                                        v.flash_progress = None;
                                        v.push_log(format!("[READOUT ERR] {}", e));
                                        v.backend.notify_error(format!("读出失败: {}", e));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }))),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().text_xs().text_color(theme.muted_foreground).truncate().child(format!("探针状态: {}", active_probe_label)))
                            .when_some(self.pack_path.clone(), |this, p| {
                                let short_pack = std::path::Path::new(&p)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(&p)
                                    .to_string();
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .min_w_0()
                                        .child(Tag::success().xsmall().child(format!("Pack: {}", short_pack)))
                                        .child(Button::new("swd-pack-clear").xsmall().ghost().label("×").on_click(cx.listener(|this, _, _, cx| {
                                            this.pack_path = None;
                                            cx.notify();
                                        }))),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().flex_1().min_w(px(220.)).child(Input::new(&self.firmware_input).small()))
                            .child(div().w(px(145.)).child(Input::new(&self.bin_base_input).small()))
                            .child(
                                Button::new("swd-pick-fw")
                                    .small()
                                    .label("选择固件...")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let backend = this.backend.clone();
                                        let input = this.firmware_input.clone();
                                        cx.spawn_in(window, async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("Firmware", &["bin", "hex", "elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let p_str = p.display().to_string();
                                                let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                                                let _ = view.update_in(cx, |v, window, cx| {
                                                    input.update(cx, |st, cx| st.set_value(p_str.clone(), window, cx));
                                                    v.last_watched_mtime = mtime;
                                                    v.record_recent_file(&p_str);
                                                    v.push_log(format!("[FILE] 已选择固件: {}", p_str));
                                                    backend.notify_info(format!("已选择固件: {}", p.file_name().and_then(|s| s.to_str()).unwrap_or("firmware")));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("swd-verify-tog")
                                    .small()
                                    .label(if self.verify_after_flash { "校验:开" } else { "校验:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.verify_after_flash = !this.verify_after_flash;
                                        cx.notify();
                                    }));
                                if self.verify_after_flash { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new("swd-watch-tog")
                                    .small()
                                    .label(if self.watch_auto_flash { "监听自动烧录:开" } else { "监听自动烧录:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.watch_auto_flash = !this.watch_auto_flash;
                                        if this.watch_auto_flash {
                                            let p = this.firmware_input.read(cx).value().trim().to_string();
                                            this.last_watched_mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                                            this.push_log("[WATCH] 已开启编译产物监听：文件更新后将自动烧录并复位".into());
                                        }
                                        cx.notify();
                                    }));
                                if self.watch_auto_flash { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new("swd-flash")
                                    .small()
                                    .primary()
                                    .disabled(self.is_busy)
                                    .label(if self.is_busy { "烧录中..." } else { "一键烧录" })
                                    .on_click(cx.listener(|this, _, _, cx| this.start_flash(cx))),
                            )
                            .child(
                                Button::new("swd-log-copy")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制日志")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(this.logs.join("\n")));
                                        this.backend.notify_success("已复制 SWD 烧录日志");
                                    })),
                            )
                            .child(
                                Button::new("swd-log-clr")
                                    .small()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.clear();
                                        this.flash_progress = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when_some(self.flash_progress.clone(), |this, (pct, stage)| {
                        let emerald: Hsla = rgb(0x10b981).into();
                        this.child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_size(px(11.))
                                        .child(div().text_color(emerald).font_semibold().child(stage))
                                        .child(div().text_color(theme.muted_foreground).child(format!("{:.0}%", pct * 100.0))),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(6.))
                                        .rounded_full()
                                        .bg(theme.background)
                                        .overflow_hidden()
                                        .child(div().h_full().w(relative(pct.clamp(0.05, 1.0))).bg(emerald).rounded_full()),
                                ),
                        )
                    })
                    .when(!self.recent_files.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .flex_wrap()
                                .items_center()
                                .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child("最近固件:"))
                                .children(self.recent_files.iter().take(5).enumerate().map(|(idx, f)| {
                                    let short = std::path::Path::new(f)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or(f)
                                        .to_string();
                                    let full = f.clone();
                                    Button::new(("swd-recent", idx))
                                        .xsmall()
                                        .ghost()
                                        .label(short)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.load_firmware_path(full.clone(), window, cx);
                                        }))
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("swd-log-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1()
                            .children(self.logs.iter().map(|l| div().text_xs().child(l.clone()))),
                    ),
            )
    }
}

// ============================================================================
// 3. Firmware Merger (Real BIN + Intel HEX Multi-Segment Merger)
// ============================================================================
#[derive(Debug, Clone)]
struct MergeSegment {
    name: String,
    path: String,
    base_addr: u32,
    size_bytes: usize,
}

pub struct FirmwareMergerView {
    backend: DesktopBackend,
    segments: Vec<MergeSegment>,
    selected_seg_idx: usize,
    addr_input: Entity<InputState>,
    pad_byte: u8,
    status_log: String,
}

impl FirmwareMergerView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let addr_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("选中分区十六进制基址 (如 0x08004000)")
        });
        Self {
            backend,
            segments: Vec::new(),
            selected_seg_idx: 0,
            addr_input,
            pad_byte: 0xFF,
            status_log: "点击「添加分区 (.bin / .hex)」添加固件，支持直接输入十六进制基址或 ±4K/±64K 微调，实时检测地址重叠并导出 BIN/HEX。".into(),
        }
    }

    fn execute_merge(&mut self, cx: &mut Context<Self>) {
        if self.segments.is_empty() {
            self.backend.notify_warn("请先添加至少 1 个固件文件 (.bin / .hex)");
            return;
        }
        let segs = self.segments.clone();
        let pad = self.pad_byte;
        let backend = self.backend.clone();
        let has_hex = segs.iter().any(|s| s.path.to_ascii_lowercase().ends_with(".hex"));

        cx.spawn(async move |view, cx| {
            let result: Result<String, String> = cx
                .background_executor()
                .spawn(async move {
                    let save_p = rfd::FileDialog::new()
                        .add_filter(
                            if has_hex { "Intel HEX / Binary" } else { "Merged Binary" },
                            if has_hex { &["hex", "bin"] } else { &["bin", "hex"] },
                        )
                        .set_file_name(if has_hex { "merged_firmware.hex" } else { "merged_firmware.bin" })
                        .save_file()
                        .ok_or_else(|| "用户取消保存".to_string())?;
                    let out_str = save_p.display().to_string();
                    let want_hex = out_str.to_ascii_lowercase().ends_with(".hex");

                    if has_hex || want_hex {
                        let files_json: Vec<serde_json::Value> = segs
                            .iter()
                            .map(|s| {
                                let is_hex_seg = s.path.to_ascii_lowercase().ends_with(".hex")
                                    || s.path.to_ascii_lowercase().ends_with(".ihex");
                                json!({
                                    "file_path": s.path,
                                    "offset": if is_hex_seg { 0 } else { s.base_addr }
                                })
                            })
                            .collect();
                        let method = if want_hex { "merge_hex_files" } else { "merge_bin_files" };
                        let out = hil_runtime::image::dispatch(
                            method,
                            &json!({
                                "files": files_json,
                                "output_path": out_str,
                                "output_format": if want_hex { "hex" } else { "bin" },
                                "pad_byte": pad,
                                "overlap_strategy": "error"
                            }),
                        )?;
                        Ok(format!("多段固件合并完成 → {} ({})", save_p.display(), out))
                    } else {
                        let mut loaded: Vec<(u32, Vec<u8>)> = Vec::new();
                        for s in &segs {
                            let bytes = std::fs::read(&s.path)
                                .map_err(|e| format!("读取 {} 失败: {}", s.name, e))?;
                            loaded.push((s.base_addr, bytes));
                        }
                        loaded.sort_by_key(|(addr, _)| *addr);
                        // Enforce strict overlap detection in pure-BIN merge mode
                        for pair in loaded.windows(2) {
                            let prev_end = (pair[0].0 as u64) + (pair[0].1.len() as u64);
                            let next_start = pair[1].0 as u64;
                            if next_start < prev_end {
                                return Err(format!(
                                    "检测到固件分区地址重叠: [0x{:08X}..0x{:08X}) 与 0x{:08X} 冲突，请调整分段基址",
                                    pair[0].0, prev_end, pair[1].0
                                ));
                            }
                        }
                        let min_addr = loaded.first().map(|(a, _)| *a).unwrap_or(0);
                        let max_end = loaded
                            .iter()
                            .map(|(a, b)| (*a as u64) + (b.len() as u64))
                            .max()
                            .unwrap_or(min_addr as u64);
                        let total_len = (max_end - min_addr as u64) as usize;
                        if total_len > 64 * 1024 * 1024 {
                            return Err("合并后镜像超过 64 MB 安全限制，请检查分段基地址".into());
                        }
                        let mut merged = vec![pad; total_len];
                        for (addr, data) in &loaded {
                            let offset = (*addr - min_addr) as usize;
                            merged[offset..offset + data.len()].copy_from_slice(data);
                        }
                        std::fs::write(&save_p, &merged).map_err(|e| format!("写入失败: {}", e))?;
                        Ok(format!(
                            "已合并 {} 个分区，总计 {} 字节 (基址 0x{:08X}, 填充 0x{:02X}) → {}",
                            loaded.len(),
                            merged.len(),
                            min_addr,
                            pad,
                            save_p.display()
                        ))
                    }
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                match result {
                    Ok(msg) => {
                        v.status_log = msg.clone();
                        backend.notify_success("固件合并成功！");
                    }
                    Err(e) if e != "用户取消保存" => {
                        v.status_log = format!("[ERR] {}", e);
                        backend.notify_error(e);
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FirmwareMergerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(emerald.opacity(0.14))
                                    .border_1()
                                    .border_color(emerald.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::FolderOpen).small().text_color(emerald)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "多段固件合并器 (BIN / Intel HEX)",
                                        "多段韌體合併器 (BIN / Intel HEX)",
                                        "Multi-Segment Firmware Merger (BIN / HEX)",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(
                                        "支持 Bootloader + Platform + App 多分区 BIN/HEX 地址对齐拼接与空洞填充",
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("mg-pad")
                                    .small()
                                    .label(format!("填充字节: 0x{:02X}", self.pad_byte))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pad_byte = if this.pad_byte == 0xFF { 0x00 } else { 0xFF };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("mg-add")
                                    .small()
                                    .label("+ 添加分区 (.bin/.hex)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next_base = this
                                            .segments
                                            .last()
                                            .map(|s| (s.base_addr + s.size_bytes as u32 + 0x0FFF) & !0x0FFF)
                                            .unwrap_or(0x0200_0000);
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("Firmware", &["bin", "hex", "ihex"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let sz = std::fs::metadata(&p).map(|m| m.len() as usize).unwrap_or(0);
                                                let name = p
                                                    .file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("segment.bin")
                                                    .to_string();
                                                let path = p.display().to_string();
                                                let (auto_base, auto_sz) = cx
                                                    .background_executor()
                                                    .spawn({
                                                        let path_c = path.clone();
                                                        async move {
                                                            let is_hex = path_c.to_ascii_lowercase().ends_with(".hex")
                                                                || path_c.to_ascii_lowercase().ends_with(".ihex");
                                                            if is_hex {
                                                                if let Ok(info) = hil_runtime::image::dispatch(
                                                                    "inspect_firmware_file",
                                                                    &json!({ "file_path": path_c }),
                                                                ) {
                                                                    let min_a = info["raw_min_addr"].as_u64().unwrap_or(next_base as u64) as u32;
                                                                    let dsz = info["data_size"].as_u64().unwrap_or(sz as u64) as usize;
                                                                    return (min_a, dsz);
                                                                }
                                                            }
                                                            (next_base, sz)
                                                        }
                                                    })
                                                    .await;
                                                let _ = view.update(cx, |v, cx| {
                                                    v.segments.push(MergeSegment {
                                                        name,
                                                        path,
                                                        base_addr: auto_base,
                                                        size_bytes: auto_sz,
                                                    });
                                                    v.selected_seg_idx = v.segments.len().saturating_sub(1);
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("mg-run")
                                    .small()
                                    .primary()
                                    .label("合并并导出")
                                    .on_click(cx.listener(|this, _, _, cx| this.execute_merge(cx))),
                            ),
                    ),
            )
            // Direct hex address input bar + Live Visual Memory Map / Overlap Bar
            .child(
                v_flex()
                    .p_2p5()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                if let Some(s) = self.segments.get(self.selected_seg_idx) {
                                    format!("当前选中 #{} ({}):", self.selected_seg_idx + 1, s.name)
                                } else {
                                    "直接设置基址:".into()
                                }
                            ))
                            .child(div().w(px(210.)).child(Input::new(&self.addr_input).xsmall()))
                            .child(
                                Button::new("mg-apply-addr")
                                    .xsmall()
                                    .primary()
                                    .label("应用十六进制基址")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.addr_input.read(cx).value().trim().to_string();
                                        let clean = raw.trim_start_matches("0x").trim_start_matches("0X");
                                        let Ok(addr) = u32::from_str_radix(clean, 16) else {
                                            this.backend.notify_error(format!("无效十六进制地址: {}", raw));
                                            return;
                                        };
                                        if let Some(s) = this.segments.get_mut(this.selected_seg_idx) {
                                            s.base_addr = addr;
                                            this.status_log = format!("已更新分区 `{}` 基址 → 0x{:08X}", s.name, addr);
                                            cx.notify();
                                        } else {
                                            this.backend.notify_warn("请先添加并选择一个分区");
                                        }
                                    })),
                            ),
                    )
                    .when(!self.segments.is_empty(), |this| {
                        let mut sorted: Vec<(usize, &MergeSegment)> = self.segments.iter().enumerate().collect();
                        sorted.sort_by_key(|(_, s)| s.base_addr);
                        let mut overlaps: Vec<String> = Vec::new();
                        for pair in sorted.windows(2) {
                            let end0 = (pair[0].1.base_addr as u64) + (pair[0].1.size_bytes as u64);
                            let start1 = pair[1].1.base_addr as u64;
                            if start1 < end0 {
                                overlaps.push(format!(
                                    "#{} [0x{:08X}..0x{:08X}) 与 #{} [0x{:08X}..) 重叠 {} B",
                                    pair[0].0 + 1, pair[0].1.base_addr, end0,
                                    pair[1].0 + 1, pair[1].1.base_addr, end0 - start1
                                ));
                            }
                        }
                        let palette = [0x10b981u32, 0x38bdf8, 0xf59e0b, 0xa855f7, 0x14b8a6];
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .w_full()
                                        .h(px(16.))
                                        .gap_1()
                                        .children(sorted.iter().map(|(orig_idx, seg)| {
                                            let c: Hsla = rgb(palette[orig_idx % palette.len()]).into();
                                            let end = (seg.base_addr as u64) + (seg.size_bytes as u64);
                                            div()
                                                .flex_1()
                                                .h_full()
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(c.opacity(0.22))
                                                .border_1()
                                                .border_color(c)
                                                .text_size(px(9.5))
                                                .font_family(theme.mono_font_family.clone())
                                                .truncate()
                                                .child(format!("#{} 0x{:08X}..0x{:08X}", orig_idx + 1, seg.base_addr, end))
                                        })),
                                )
                                .when(!overlaps.is_empty(), |box_el| {
                                    box_el.child(Tag::danger().xsmall().child(format!("⚠ 检测到地址重叠: {}", overlaps.join(" | "))))
                                }),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("mg-segments-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .when(self.segments.is_empty(), |this| {
                        this.child(
                            div()
                                .p_6()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("尚未添加固件分区。点击右上角「+ 添加分区 (.bin/.hex)」开始配置。"),
                        )
                    })
                    .children(self.segments.iter().enumerate().map(|(idx, seg)| {
                        let is_sel = idx == self.selected_seg_idx;
                        let seg_addr_hex = format!("0x{:08X}", seg.base_addr);
                        h_flex()
                            .id(("mg-seg-row", idx))
                            .p_2p5()
                            .justify_between()
                            .items_center()
                            .rounded_lg()
                            .cursor_pointer()
                            .bg(if is_sel { emerald.opacity(0.08) } else { theme.background })
                            .border_1()
                            .border_color(if is_sel { emerald } else { theme.border })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected_seg_idx = idx;
                                let h = seg_addr_hex.clone();
                                this.addr_input.update(cx, |st, cx| st.set_value(h, window, cx));
                                cx.notify();
                            }))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(div().text_xs().font_bold().child(format!("#{} · {}", idx + 1, seg.name)))
                                    .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).truncate().child(format!(
                                        "{} ({:.1} KB)",
                                        seg.path,
                                        seg.size_bytes as f64 / 1024.0
                                    ))),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(Tag::info().xsmall().child(format!("@ 0x{:08X}", seg.base_addr)))
                                    .child(Button::new(("mg-m64", idx)).xsmall().ghost().label("-64K").on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.segments.get_mut(idx) {
                                            s.base_addr = s.base_addr.saturating_sub(0x10000);
                                        }
                                        cx.notify();
                                    })))
                                    .child(Button::new(("mg-m4", idx)).xsmall().ghost().label("-4K").on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.segments.get_mut(idx) {
                                            s.base_addr = s.base_addr.saturating_sub(0x1000);
                                        }
                                        cx.notify();
                                    })))
                                    .child(Button::new(("mg-p4", idx)).xsmall().ghost().label("+4K").on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.segments.get_mut(idx) {
                                            s.base_addr = s.base_addr.saturating_add(0x1000);
                                        }
                                        cx.notify();
                                    })))
                                    .child(Button::new(("mg-p64", idx)).xsmall().ghost().label("+64K").on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.segments.get_mut(idx) {
                                            s.base_addr = s.base_addr.saturating_add(0x10000);
                                        }
                                        cx.notify();
                                    })))
                                    .child(Button::new(("mg-del", idx)).xsmall().danger().label("移除").on_click(cx.listener(move |this, _, _, cx| {
                                        if idx < this.segments.len() {
                                            this.segments.remove(idx);
                                        }
                                        cx.notify();
                                    }))),
                            )
                    })),
            )
            .child(
                div()
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(self.status_log.clone()),
            )
    }
}

// ============================================================================
// 4. Firmware Resource Analyzer (Real ELF/AXF/MAP Section & Symbol Parsing — Zero Fake Data)
// ============================================================================
pub struct FirmwareResourceAnalyzerView {
    backend: DesktopBackend,
    loaded_file: Option<String>,
    flash_used_kb: Option<f32>,
    flash_total_kb: f32,
    ram_used_kb: Option<f32>,
    ram_total_kb: f32,
    symbols: Vec<(String, String, u64)>,
    status_note: String,
}

impl FirmwareResourceAnalyzerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            loaded_file: None,
            flash_used_kb: None,
            flash_total_kb: 512.0,
            ram_used_kb: None,
            ram_total_kb: 64.0,
            symbols: Vec::new(),
            status_note: "尚未加载固件文件。点击「打开 ELF / AXF / MAP」执行真实段与符号静态占用解析。".into(),
        }
    }

    fn parse_real_firmware_file(
        backend: &DesktopBackend,
        path: &std::path::Path,
    ) -> Result<(f32, f32, Vec<(String, String, u64)>, String), String> {
        let p_str = path.display().to_string();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "elf" || ext == "axf" {
            // Native pure-Rust ELF section & symbol parsing via `hil_runtime::symbols`
            let sec_val = hil_runtime::symbols::dispatch("elf_sections", &json!({ "file_path": p_str }))?;
            let mut flash_bytes: u64 = 0;
            let mut ram_bytes: u64 = 0;
            if let Some(arr) = sec_val.get("sections").and_then(|v| v.as_array()) {
                for s in arr {
                    let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                    let sz = s.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                    let addr = s.get("address").and_then(|v| v.as_u64()).unwrap_or(0);
                    if sz == 0 || name.starts_with(".debug") || name == ".symtab" || name == ".strtab" || name == ".shstrtab" || name == ".comment" {
                        continue;
                    }
                    let is_ram = name.contains("bss")
                        || name.contains("ram")
                        || name.contains("noinit")
                        || name.starts_with("rw_")
                        || (0x2000_0000..0x4000_0000).contains(&addr);
                    let is_data = name == ".data" || name.starts_with(".data.");
                    if is_data {
                        flash_bytes = flash_bytes.saturating_add(sz);
                        ram_bytes = ram_bytes.saturating_add(sz);
                    } else if is_ram {
                        ram_bytes = ram_bytes.saturating_add(sz);
                    } else if name.contains("text")
                        || name.contains("rodata")
                        || name.contains("isr")
                        || name.contains("init")
                        || name.contains("fini")
                        || name.starts_with("er_")
                        || addr > 0
                    {
                        flash_bytes = flash_bytes.saturating_add(sz);
                    }
                }
            }
            let sym_val = hil_runtime::symbols::dispatch(
                "parse_axf_symbols",
                &json!({
                    "file_path": p_str,
                    "include_all_sections": true,
                    "sort_by": "size",
                    "max_results": 200
                }),
            )?;
            let mut top_syms: Vec<(String, String, u64)> = sym_val
                .get("symbols")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let name = item.get("name")?.as_str()?.to_string();
                            let sz = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                            let sec = item
                                .get("section")
                                .and_then(|v| v.as_str())
                                .unwrap_or("SYM")
                                .to_string();
                            if sz > 0 { Some((name, sec, sz)) } else { None }
                        })
                        .collect()
                })
                .unwrap_or_default();
            top_syms.sort_by(|a, b| b.2.cmp(&a.2));
            top_syms.truncate(40);
            return Ok((
                flash_bytes as f32 / 1024.0,
                ram_bytes as f32 / 1024.0,
                top_syms,
                format!("原生 ELF 段解析完成（已排除 .debug/.symtab 调试段）"),
            ));
        }

        // `.map` files -> use Python daemon `analyze_firmware_resources` (MapFileAnalyzer)
        let res = backend.daemon.call_tool("analyze_firmware_resources", json!({ "file_path": p_str }))?;
        let summary = res.get("summary");
        let flash_b = summary
            .and_then(|s| s.get("rom_total_bytes").or_else(|| s.get("flash_used_bytes")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let ram_b = summary
            .and_then(|s| s.get("ram_total_bytes").or_else(|| s.get("ram_used_bytes")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let mut syms = Vec::new();
        if let Some(mods) = res.get("modules").and_then(|v| v.as_array()) {
            for m in mods.iter().take(40) {
                let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("module").to_string();
                let fsz = m
                    .get("rom_total")
                    .or_else(|| m.get("flash_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let rsz = m
                    .get("ram_total")
                    .or_else(|| m.get("ram_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                syms.push((name, format!("Flash {}B / RAM {}B", fsz, rsz), fsz + rsz));
            }
        }
        let toolchain = res
            .get("toolchain")
            .and_then(|v| v.as_str())
            .unwrap_or("Linker MAP");
        Ok((
            flash_b as f32 / 1024.0,
            ram_b as f32 / 1024.0,
            syms,
            format!("{} 链接映射文件解析完成", toolchain),
        ))
    }

    pub fn load_file_path(&mut self, p: std::path::PathBuf, cx: &mut Context<Self>) {
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("firmware").to_string();
        let backend = self.backend.clone();
        self.status_note = format!("正在后台解析 {}...", fname);
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { Self::parse_real_firmware_file(&backend, &p) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok((f_kb, r_kb, syms, note)) => {
                        v.loaded_file = Some(fname.clone());
                        v.flash_used_kb = Some(f_kb);
                        v.ram_used_kb = Some(r_kb);
                        v.symbols = syms;
                        v.status_note = note;
                        v.backend.notify_success(format!("已分析 {}: Flash {:.1}KB / RAM {:.1}KB", fname, f_kb, r_kb));
                    }
                    Err(e) => {
                        v.status_note = format!("解析失败: {}", e);
                        v.backend.notify_error(format!("分析失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FirmwareResourceAnalyzerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let teal: Hsla = rgb(0x14b8a6).into();
        let flash_used = self.flash_used_kb.unwrap_or(0.0);
        let ram_used = self.ram_used_kb.unwrap_or(0.0);
        let flash_pct = (flash_used / self.flash_total_kb.max(1.0)) * 100.0;
        let ram_pct = (ram_used / self.ram_total_kb.max(1.0)) * 100.0;

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(teal.opacity(0.14))
                                    .border_1()
                                    .border_color(teal.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::ChartPie).small().text_color(teal)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "固件 Flash / RAM 静态资源分析器",
                                        "韌體 Flash / RAM 靜態資源分析器",
                                        "Firmware Flash / RAM Resource Analyzer",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(
                                        self.loaded_file.clone().unwrap_or_else(|| self.status_note.clone()),
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("an-flash-cap")
                                    .xsmall()
                                    .label(format!("Flash上限: {:.0} KB", self.flash_total_kb))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        const CAPS: &[f32] = &[64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0];
                                        let idx = CAPS.iter().position(|&c| (c - this.flash_total_kb).abs() < 1.0).unwrap_or(3);
                                        this.flash_total_kb = CAPS[(idx + 1) % CAPS.len()];
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("an-ram-cap")
                                    .xsmall()
                                    .label(format!("RAM上限: {:.0} KB", self.ram_total_kb))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        const CAPS: &[f32] = &[16.0, 32.0, 64.0, 128.0, 256.0, 512.0];
                                        let idx = CAPS.iter().position(|&c| (c - this.ram_total_kb).abs() < 1.0).unwrap_or(2);
                                        this.ram_total_kb = CAPS[(idx + 1) % CAPS.len()];
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("an-pick")
                                    .small()
                                    .primary()
                                    .label("打开 ELF / AXF / MAP")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("Firmware / Map", &["elf", "axf", "map"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let p_str = p.display().to_string();
                                                let backend_p = backend.clone();
                                                let parsed = cx
                                                    .background_executor()
                                                    .spawn(async move {
                                                        FirmwareResourceAnalyzerView::parse_real_firmware_file(&backend_p, &p)
                                                    })
                                                    .await;
                                                let _ = view.update(cx, |v, cx| {
                                                    match parsed {
                                                        Ok((fl_kb, rm_kb, syms, note)) => {
                                                            v.loaded_file = Some(p_str);
                                                            v.flash_used_kb = Some(fl_kb);
                                                            v.ram_used_kb = Some(rm_kb);
                                                            v.symbols = syms;
                                                            v.status_note = note;
                                                            backend.notify_success(format!(
                                                                "解析完成: Flash {:.1} KB / SRAM {:.1} KB",
                                                                fl_kb, rm_kb
                                                            ));
                                                        }
                                                        Err(e) => {
                                                            v.status_note = format!("解析失败: {}", e);
                                                            backend.notify_error(format!("固件解析失败: {}", e));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("an-export-md")
                                    .small()
                                    .label("导出 Markdown 报告")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.loaded_file.is_none() {
                                            this.backend.notify_warn("请先打开 ELF/AXF/MAP 文件后再导出报告");
                                            return;
                                        }
                                        let mut md = format!(
                                            "# Firmware Resource Report\n\n- Source: `{}`\n- Flash: {:.1} / {:.0} KB ({:.1}%)\n- SRAM: {:.1} / {:.0} KB ({:.1}%)\n\n| Symbol | Section | Size (KB) |\n|---|---|---|\n",
                                            this.loaded_file.as_deref().unwrap_or(""),
                                            flash_used, this.flash_total_kb, flash_pct,
                                            ram_used, this.ram_total_kb, ram_pct
                                        );
                                        for (sym, sec, b) in &this.symbols {
                                            md.push_str(&format!("| `{}` | {} | {:.2} |\n", sym, sec, *b as f64 / 1024.0));
                                        }
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("Markdown", &["md"])
                                                        .set_file_name("firmware_resource_report.md")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, md)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("报告已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(usage_bar_card(
                        "Flash 占用",
                        self.flash_used_kb,
                        self.flash_total_kb,
                        flash_pct,
                        rgb(0x10b981).into(),
                        theme.secondary,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(usage_bar_card(
                        "SRAM 占用",
                        self.ram_used_kb,
                        self.ram_total_kb,
                        ram_pct,
                        rgb(0x38bdf8).into(),
                        theme.secondary,
                        theme.border,
                        theme.muted_foreground,
                    )),
            )
            .child(
                div()
                    .id("analyzer-sym-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child(format!(
                                "Top 占用符号与段分布 (真实解析 {} 项)",
                                self.symbols.len()
                            )))
                            .when(self.symbols.is_empty(), |this| {
                                this.child(
                                    div()
                                        .p_4()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(self.status_note.clone()),
                                )
                            })
                            .children(self.symbols.iter().map(|(sym, sec, bytes)| {
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(div().font_family(theme.mono_font_family.clone()).font_semibold().child(sym.clone()))
                                    .child(
                                        h_flex()
                                            .gap_3()
                                            .child(Tag::secondary().xsmall().child(sec.clone()))
                                            .child(div().w(px(80.)).font_family(theme.mono_font_family.clone()).text_color(teal).font_semibold().child(format!("{:.2} KB", *bytes as f64 / 1024.0))),
                                    )
                            })),
                    ),
            )
    }
}

fn usage_bar_card(
    title: &'static str,
    used: Option<f32>,
    total: f32,
    pct: f32,
    color: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    let overflow = used.is_some() && pct > 100.0;
    let bar_color: Hsla = if overflow { rgb(0xf43f5e).into() } else { color };
    let summary = match used {
        Some(u) if overflow => format!("{:.1} / {:.0} KB ({:.1}% ⚠ 超限!)", u, total, pct),
        Some(u) => format!("{:.1} / {:.0} KB ({:.1}%)", u, total, pct),
        None => "未测量 (请加载 ELF/AXF/MAP)".into(),
    };
    v_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .p_3()
        .gap_2()
        .rounded_xl()
        .border_1()
        .border_color(if overflow { rgb(0xf43f5e).into() } else { border })
        .bg(card_bg)
        .child(
            h_flex()
                .justify_between()
                .child(div().text_xs().font_semibold().child(title))
                .child(div().text_xs().text_color(if overflow { rgb(0xf43f5e).into() } else { muted }).child(summary)),
        )
        .child(
            div()
                .w_full()
                .h(px(8.))
                .rounded_full()
                .bg(border)
                .overflow_hidden()
                .child(div().h_full().w(gpui::relative(if used.is_some() { (pct / 100.0).clamp(0.0, 1.0) } else { 0.0 })).bg(bar_color)),
        )
}
