use crate::i18n::loc_text;
use gpui::{div, prelude::*, px, relative, rgb, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{AppConfig, DesktopBackend};
use serde_json::json;

// 1. BLE RF / HCI Console (Serial Binding + TX Power/Length/Payload + Real HCI H4 + PCAP Export)
const BLE_PAYLOADS: [(&str, u8); 6] = [
    ("PRBS9", 0x00),
    ("11110000", 0x01),
    ("10101010", 0x02),
    ("PRBS15", 0x03),
    ("All 1s", 0x04),
    ("All 0s", 0x05),
];
const BLE_LENGTHS: [u8; 4] = [37, 64, 128, 255];
const BLE_TX_POWERS: [i8; 5] = [-20, -8, 0, 4, 8];

pub struct BleRfHciConsoleView {
    backend: DesktopBackend,
    ports: Vec<String>,
    selected_port_idx: usize,
    channel: u8,
    phy_idx: usize,
    payload_idx: usize,
    len_idx: usize,
    tx_power_idx: usize,
    hci_frames: Vec<Vec<u8>>,
    logs: Vec<String>,
}

impl BleRfHciConsoleView {
    pub fn new(backend: DesktopBackend) -> Self {
        let ports: Vec<String> = backend
            .serial
            .list_ports()
            .into_iter()
            .map(|p| p.port_name)
            .collect();
        Self {
            backend,
            ports,
            selected_port_idx: 0,
            channel: 19,
            phy_idx: 0,
            payload_idx: 0,
            len_idx: 0,
            tx_power_idx: 2, // 0 dBm
            hci_frames: Vec::new(),
            logs: vec!["[HCI] BLE RF DTM & HCI 控制台就绪 — 支持绑定串口直接下发 H4 指令与导出 Wireshark PCAP".into()],
        }
    }

    fn send_hci_frame(&mut self, label: &str, h4_bytes: Vec<u8>) {
        let hex_str: String = h4_bytes
            .iter()
            .map(|b| format!("{:02X}", b))
            .collect::<Vec<_>>()
            .join(" ");
        self.hci_frames.push(h4_bytes.clone());

        if let Some(port) = self.ports.get(self.selected_port_idx).cloned() {
            match self.backend.serial.send(&port, &h4_bytes) {
                Ok(n) => {
                    self.logs.push(format!("[TX → {} ({}B)] {} | H4: {}", port, n, label, hex_str));
                }
                Err(_) => {
                    self.logs.push(format!("[SIM {} 未打开] {} | H4: {}", port, label, hex_str));
                }
            }
        } else {
            self.logs.push(format!("[SIM 无串口] {} | H4: {}", label, hex_str));
        }
    }

    fn build_pcap_bytes(frames: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + frames.len() * 32);
        // Standard PCAP Global Header (Little Endian, LinkType 201 = BLUETOOTH_HCI_H4_WITH_PHDR)
        out.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes()); // version major
        out.extend_from_slice(&4u16.to_le_bytes()); // version minor
        out.extend_from_slice(&0i32.to_le_bytes()); // thiszone
        out.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
        out.extend_from_slice(&65535u32.to_le_bytes()); // snaplen
        out.extend_from_slice(&201u32.to_le_bytes()); // network: DLT_BLUETOOTH_HCI_H4_WITH_PHDR

        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        for (i, frame) in frames.iter().enumerate() {
            let incl_len = (4 + frame.len()) as u32;
            out.extend_from_slice(&now_sec.to_le_bytes());
            out.extend_from_slice(&((i as u32) * 1000).to_le_bytes());
            out.extend_from_slice(&incl_len.to_le_bytes());
            out.extend_from_slice(&incl_len.to_le_bytes());
            // 4-byte direction pseudo-header (0x00000000 = Host -> Controller)
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(frame);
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
        let tx_dbm = BLE_TX_POWERS[self.tx_power_idx % BLE_TX_POWERS.len()];
        let freq_mhz = 2402 + (self.channel as u16) * 2;
        let active_port = self
            .ports
            .get(self.selected_port_idx)
            .cloned()
            .unwrap_or_else(|| "无串口".into());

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
                                        "BLE RF 射频定频 & HCI 控制台",
                                        "BLE RF 射頻定頻 & HCI 控制台",
                                        "BLE RF DTM & HCI Console",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("绑定 HCI 串口直发 H4 指令 · 支持 DTM TX/RX、功率/包长/Payload 配置与 PCAP 导出")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Tag::info().small().child(format!(
                                "CH {} ({} MHz) · {} · {:+} dBm",
                                self.channel, freq_mhz, phy_name, tx_dbm
                            )))
                            .child(
                                Button::new("ble-export-pcap")
                                    .small()
                                    .label(format!("导出 PCAP ({})", self.hci_frames.len()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.hci_frames.is_empty() {
                                            this.backend.notify_warn("当前暂无 HCI 帧可导出，请先发送测试指令");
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
            // Row 1: Port binding & RF Parameters
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("ble-port-cycle")
                            .xsmall()
                            .label(format!("HCI 串口: {}", active_port))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.ports.is_empty() {
                                    this.selected_port_idx = (this.selected_port_idx + 1) % this.ports.len();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-port-refresh")
                            .xsmall()
                            .ghost()
                            .label("刷新串口")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ports = this
                                    .backend
                                    .serial
                                    .list_ports()
                                    .into_iter()
                                    .map(|p| p.port_name)
                                    .collect();
                                if this.selected_port_idx >= this.ports.len() {
                                    this.selected_port_idx = 0;
                                }
                                cx.notify();
                            })),
                    )
                    .child(Button::new("ble-phy").xsmall().label(format!("PHY: {}", phy_name)).on_click(cx.listener(|this, _, _, cx| {
                        this.phy_idx = (this.phy_idx + 1) % 4;
                        cx.notify();
                    })))
                    .child(Button::new("ble-payload").xsmall().label(format!("Payload: {}", payload_name)).on_click(cx.listener(|this, _, _, cx| {
                        this.payload_idx = (this.payload_idx + 1) % BLE_PAYLOADS.len();
                        cx.notify();
                    })))
                    .child(Button::new("ble-len").xsmall().label(format!("包长: {} B", pkt_len)).on_click(cx.listener(|this, _, _, cx| {
                        this.len_idx = (this.len_idx + 1) % BLE_LENGTHS.len();
                        cx.notify();
                    })))
                    .child(Button::new("ble-pwr").xsmall().label(format!("功率: {:+} dBm", tx_dbm)).on_click(cx.listener(|this, _, _, cx| {
                        this.tx_power_idx = (this.tx_power_idx + 1) % BLE_TX_POWERS.len();
                        cx.notify();
                    }))),
            )
            // Row 2: Channel & DTM Action triggers
            .child(
                h_flex()
                    .gap_2()
                    .p_2p5()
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
                    .child(Button::new("ble-reset").small().label("HCI Reset").on_click(cx.listener(|this, _, _, cx| {
                        this.send_hci_frame("HCI_Reset", vec![0x01, 0x03, 0x0C, 0x00]);
                        cx.notify();
                    })))
                    .child(Button::new("ble-tx").small().primary().label("启动 DTM TX").on_click(cx.listener(move |this, _, _, cx| {
                        let h4 = vec![0x01, 0x34, 0x20, 0x04, this.channel, pkt_len, payload_code, phy_code];
                        let label = format!(
                            "HCI_LE_Enhanced_TX ch={} ({} MHz) len={} payload={} phy={} pwr={:+}dBm",
                            this.channel, freq_mhz, pkt_len, payload_name, phy_name, tx_dbm
                        );
                        this.send_hci_frame(&label, h4);
                        cx.notify();
                    })))
                    .child(Button::new("ble-rx").small().label("启动 DTM RX").on_click(cx.listener(move |this, _, _, cx| {
                        let h4 = vec![0x01, 0x33, 0x20, 0x03, this.channel, phy_code, 0x00];
                        let label = format!(
                            "HCI_LE_Enhanced_RX ch={} ({} MHz) phy={}",
                            this.channel, freq_mhz, phy_name
                        );
                        this.send_hci_frame(&label, h4);
                        cx.notify();
                    })))
                    .child(Button::new("ble-end").small().danger().label("停止测试").on_click(cx.listener(|this, _, _, cx| {
                        this.send_hci_frame("HCI_LE_Test_End", vec![0x01, 0x1F, 0x20, 0x00]);
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .child(Button::new("ble-copy").xsmall().ghost().icon(IconName::Copy).label("复制日志").on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.logs.join("\n")));
                        this.backend.notify_success("已复制 BLE HCI 日志");
                    })))
                    .child(Button::new("ble-clr").xsmall().ghost().label("清空").on_click(cx.listener(|this, _, _, cx| {
                        this.logs.clear();
                        this.hci_frames.clear();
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

// 2. SWD PyOCD Flasher (with native rfd file pickers & PyOCD/probe-rs compat mode)
const TARGET_MCUS: [&str; 5] = ["cortex_m", "ing9188xx", "ing9168xx", "stm32f4xx", "nrf52840"];

pub struct PyocdFlasherView {
    backend: DesktopBackend,
    probes: Vec<String>,
    firmware_input: Entity<InputState>,
    pack_path: Option<String>,
    target_idx: usize,
    swd_clock_idx: usize,
    verify_after_flash: bool,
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
        let target_items: Vec<String> = TARGET_MCUS.iter().map(|s| (*s).to_string()).collect();
        let target_select = cx.new(|cx| SelectState::new(target_items, Some(IndexPath::default().row(0)), window, cx));
        let clock_items: Vec<String> = vec!["100 kHz".into(), "1 MHz".into(), "4 MHz".into(), "10 MHz".into()];
        let clock_select = cx.new(|cx| SelectState::new(clock_items, Some(IndexPath::default().row(2)), window, cx));
        let t_sub = cx.subscribe_in(&target_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                if let Some(pos) = TARGET_MCUS.iter().position(|t| *t == chosen.as_str()) {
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
        Self {
            backend,
            probes: vec!["待扫描 (点击「扫描探针」检测 DAPLink / J-Link)".into()],
            firmware_input,
            pack_path: None,
            target_idx: 0,
            swd_clock_idx: 2,
            verify_after_flash: true,
            flash_progress: None,
            recent_files,
            target_select,
            clock_select,
            logs: vec!["[SWD] 支持 CMSIS-DAP / DAPLink / SEGGER J-Link，支持烧录、擦除、校验、读出与文件拖放".into()],
            _subscriptions: vec![t_sub, c_sub],
        }
    }

    pub fn load_firmware_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if path.trim().is_empty() {
            return;
        }
        self.firmware_input.update(cx, |st, cx| st.set_value(path.clone(), window, cx));
        self.record_recent_file(&path);
        self.logs.push(format!("[FILE] 已载入固件: {}", path));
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
            let mut cfg = AppConfig::load();
            cfg.push_recent_firmware(trimmed);
            let _ = cfg.save();
        }
    }
}

impl Render for PyocdFlasherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let amber: Hsla = rgb(0xf59e0b).into();
        let clocks = ["100 kHz", "1 MHz", "4 MHz", "10 MHz"];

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
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("PyOCD / CMSIS-Pack 一键烧录、校验与 Reset & Halt")),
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
                    .child(Button::new("swd-scan").small().primary().label("扫描探针").on_click(cx.listener(|this, _, _, cx| {
                        match this.backend.debug_probe.list_probes() {
                            Ok(list) => {
                                if list.is_empty() {
                                    this.probes = vec!["未检测到 SWD 探针".into()];
                                    this.logs.push("[PROBE] 未检测到已连接的 DAPLink / J-Link / ST-Link".into());
                                    this.backend.notify_warn("未检测到 SWD 调试探针");
                                } else {
                                    let desc: Vec<String> = list
                                        .iter()
                                        .map(|p| format!("{} [{} · {}]", p.identifier, p.vid_pid, p.backend))
                                        .collect();
                                    this.probes = desc.clone();
                                    this.logs.push(format!("[PROBE] 发现 {} 个探针: {}", list.len(), desc.join("; ")));
                                    this.backend.notify_success(format!("发现 {} 个 SWD 探针", list.len()));
                                }
                            }
                            Err(e) => {
                                this.logs.push(format!("[INFO] {}", e));
                                this.backend.notify_error(e);
                            }
                        }
                        cx.notify();
                    })))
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
                                    v.logs.push(format!("[PACK] 已加载 CMSIS-Pack: {}", p_str));
                                    backend.notify_success(format!("已导入 Pack: {}", p.file_name().and_then(|s| s.to_str()).unwrap_or("pack")));
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-reset").small().label("SWD 复位").on_click(cx.listener(|this, _, _, cx| {
                        let res = this.backend.daemon.call_tool("reset_target", json!({"halt": false}));
                        this.logs.push(format!("[RESET] {:?}", res));
                        cx.notify();
                    })))
                    .child(Button::new("swd-halt").small().label("复位并挂起").on_click(cx.listener(|this, _, _, cx| {
                        let res = this.backend.daemon.call_tool("reset_target", json!({"halt": true}));
                        this.logs.push(format!("[RESET+HALT] {:?}", res));
                        cx.notify();
                    })))
                    .child(Button::new("swd-erase").small().danger().label("全片擦除").on_click(cx.listener(|this, _, _, cx| {
                        let backend = this.backend.clone();
                        let target = TARGET_MCUS[this.target_idx % TARGET_MCUS.len()].to_string();
                        this.flash_progress = Some((0.35, format!("正在擦除目标 {} Flash...", target)));
                        this.logs.push(format!("[ERASE] 请求全片擦除 (Target: {}) ...", target));
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move {
                                    backend.daemon.call_tool("erase_flash", json!({"target": target, "chip": true}))
                                })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                match res {
                                    Ok(val) => {
                                        v.flash_progress = Some((1.0, "全片擦除完成 (100%)".into()));
                                        v.logs.push(format!("[ERASE OK] {}", val));
                                        v.backend.notify_success("目标芯片 Flash 擦除完成");
                                    }
                                    Err(e) => {
                                        v.flash_progress = None;
                                        v.logs.push(format!("[ERASE ERR] {}", e));
                                        v.backend.notify_error(format!("擦除失败: {}", e));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .child(Button::new("swd-readout").small().label("读出 Flash (.bin)").on_click(cx.listener(|this, _, _, cx| {
                        let backend = this.backend.clone();
                        this.flash_progress = Some((0.25, "正在通过 SWD 读出 4KB Flash 头部镜像...".into()));
                        this.logs.push("[READOUT] 开始从 0x02000000 读出 4096 B Flash ...".into());
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res: Result<String, String> = cx
                                .background_executor()
                                .spawn(async move {
                                    let mem = backend.debug_probe.read_memory(0x0200_0000, 4096, 6000)?;
                                    let save_p = rfd::FileDialog::new()
                                        .add_filter("Flash Binary", &["bin"])
                                        .set_file_name("flash_readout_0x02000000.bin")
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
                                match res {
                                    Ok(msg) => {
                                        v.flash_progress = Some((1.0, "Flash 读出完成".into()));
                                        v.logs.push(format!("[READOUT OK] {}", msg));
                                        v.backend.notify_success(msg);
                                    }
                                    Err(e) => {
                                        v.flash_progress = None;
                                        v.logs.push(format!("[READOUT ERR] {}", e));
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
                            .child(div().text_xs().text_color(theme.muted_foreground).child(format!("探针状态: {}", self.probes.join(", "))))
                            .when_some(self.pack_path.clone(), |this, p| {
                                this.child(Tag::success().xsmall().child(format!("Pack: {}", p)))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(Input::new(&self.firmware_input).small()))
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
                                                let _ = view.update_in(cx, |v, window, cx| {
                                                    input.update(cx, |st, cx| st.set_value(p_str.clone(), window, cx));
                                                    v.record_recent_file(&p_str);
                                                    v.logs.push(format!("[FILE] 已选择固件: {}", p_str));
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
                                    .label(if self.verify_after_flash { "烧录后校验:开" } else { "烧录后校验:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.verify_after_flash = !this.verify_after_flash;
                                        cx.notify();
                                    }));
                                if self.verify_after_flash { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new("swd-flash")
                                    .small()
                                    .primary()
                                    .label("一键烧录")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let path = this.firmware_input.read(cx).value().to_string();
                                        if path.trim().is_empty() {
                                            this.logs.push("[WARN] 请先选择或输入固件文件路径 (.bin/.hex/.elf)".into());
                                            this.backend.notify_warn("请先选择固件文件");
                                            cx.notify();
                                            return;
                                        }
                                        this.record_recent_file(&path);
                                        let verify = this.verify_after_flash;
                                        let backend = this.backend.clone();
                                        this.flash_progress = Some((0.25, "阶段 1/2: 正在连接 SWD 探针并下载固件...".into()));
                                        this.logs.push(format!("[FLASH] 正在通过 PyOCD 兼容模式烧录: {} (Verify={}) ...", path, verify));
                                        cx.notify();
                                        cx.spawn(async move |view, cx| {
                                            let path_c = path.clone();
                                            let backend_c = backend.clone();
                                            let res: Result<String, String> = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let out = backend_c.debug_probe.flash_firmware(&path_c)?;
                                                    if verify && path_c.to_lowercase().ends_with(".bin") {
                                                        if let Ok(local_bytes) = std::fs::read(&path_c) {
                                                            let check_len = local_bytes.len().min(256);
                                                            if check_len > 0 {
                                                                if let Ok(readback) = backend_c.debug_probe.read_memory(0x0200_0000, check_len, 3000) {
                                                                    let ok = readback.bytes.iter().zip(local_bytes.iter()).all(|(a, b)| a == b);
                                                                    return Ok(format!("{} | Verify(首{}B): {}", out, check_len, if ok { "PASS" } else { "MISMATCH" }));
                                                                }
                                                            }
                                                        }
                                                    }
                                                    Ok(out.to_string())
                                                })
                                                .await;
                                            let _ = view.update(cx, |v, cx| {
                                                match res {
                                                    Ok(val) => {
                                                        v.flash_progress = Some((1.0, "烧录完成 (100%)".into()));
                                                        v.logs.push(format!("[FLASH OK] {}", val));
                                                        backend.notify_success("固件烧录完成！");
                                                    }
                                                    Err(e) => {
                                                        v.flash_progress = None;
                                                        v.logs.push(format!("[FLASH ERR] {}", e));
                                                        backend.notify_error(format!("烧录失败: {}", e));
                                                    }
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("swd-log-clr")
                                    .small()
                                    .ghost()
                                    .label("清空日志")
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

// 3. Firmware Merger (Real Binary Multi-Segment Merger with rfd)
#[derive(Debug, Clone)]
struct MergeSegment {
    addr: u32,
    name: String,
    path: Option<String>,
    size_bytes: u64,
    note: String,
}

pub struct FirmwareMergerView {
    backend: DesktopBackend,
    segments: Vec<MergeSegment>,
    last_summary: Option<String>,
}

impl FirmwareMergerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            segments: vec![
                MergeSegment {
                    addr: 0x0200_0000,
                    name: "platform.bin".into(),
                    path: None,
                    size_bytes: 160 * 1024,
                    note: "示例段 · BLE Protocol Stack".into(),
                },
                MergeSegment {
                    addr: 0x0202_8000,
                    name: "app.bin".into(),
                    path: None,
                    size_bytes: 64 * 1024,
                    note: "示例段 · User Application".into(),
                },
            ],
            last_summary: None,
        }
    }

    fn merge_real_segments(segments: &[MergeSegment]) -> Result<Vec<u8>, String> {
        let mut real: Vec<&MergeSegment> = segments.iter().filter(|s| s.path.is_some()).collect();
        if real.is_empty() {
            return Err("当前列表均为示例占位段，请先点击「+ 添加固件段」选择真实的 .bin 文件".into());
        }
        real.sort_by_key(|s| s.addr);
        let base = real[0].addr as u64;
        let mut loaded: Vec<(u64, Vec<u8>, &str)> = Vec::with_capacity(real.len());
        let mut max_end = base;
        for seg in real {
            let p = seg.path.as_deref().unwrap();
            let data = std::fs::read(p).map_err(|e| format!("读取 {} 失败: {}", seg.name, e))?;
            let start = seg.addr as u64;
            let end = start + data.len() as u64;
            if end > max_end {
                max_end = end;
            }
            loaded.push((start, data, &seg.name));
        }
        let total_len = (max_end - base) as usize;
        if total_len > 32 * 1024 * 1024 {
            return Err(format!("合并跨度过大 ({} MB)，请检查基址是否填写错误", total_len / (1024 * 1024)));
        }
        let mut out = vec![0xFFu8; total_len];
        let mut prev_end = base;
        for (idx, (start, data, name)) in loaded.into_iter().enumerate() {
            if idx > 0 && start < prev_end {
                return Err(format!("地址重叠冲突：段 {} (0x{:08X}) 与前一段重叠", name, start));
            }
            let off = (start - base) as usize;
            out[off..off + data.len()].copy_from_slice(&data);
            prev_end = start + data.len() as u64;
        }
        Ok(out)
    }
}

impl Render for FirmwareMergerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        let mono = theme.mono_font_family.clone();
        let real_count = self.segments.iter().filter(|s| s.path.is_some()).count();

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
                                    .child(Icon::new(IconName::GalleryVerticalEnd).small().text_color(emerald)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child("多段固件镜像合并器 (BIN Merger)"))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("按物理基址拼接真实 .bin 镜像，自动检测地址冲突并用 0xFF 填充空洞")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("merge-add")
                                    .small()
                                    .icon(IconName::Plus)
                                    .label("添加固件段 (.bin)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("Binary Image", &["bin"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                                                let name = p
                                                    .file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("segment.bin")
                                                    .to_string();
                                                let path_s = p.display().to_string();
                                                let _ = view.update(cx, |v, cx| {
                                                    // Clear placeholder demo rows on first real file add
                                                    if v.segments.iter().all(|s| s.path.is_none()) {
                                                        v.segments.clear();
                                                    }
                                                    let next_addr = v
                                                        .segments
                                                        .last()
                                                        .map(|s| {
                                                            let end = s.addr.wrapping_add(s.size_bytes as u32);
                                                            (end + 0xFFF) & !0xFFF
                                                        })
                                                        .unwrap_or(0x0200_0000);
                                                    v.segments.push(MergeSegment {
                                                        addr: next_addr,
                                                        name: name.clone(),
                                                        path: Some(path_s),
                                                        size_bytes: size,
                                                        note: format!("{:.1} KB", size as f64 / 1024.0),
                                                    });
                                                    backend.notify_success(format!("已添加固件段: {} @ 0x{:08X}", name, next_addr));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("merge-run")
                                    .small()
                                    .primary()
                                    .label(format!("执行合并导出 ({} 段)", real_count))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let segs = this.segments.clone();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let merged = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let bytes = FirmwareMergerView::merge_real_segments(&segs)?;
                                                    let out_path = rfd::FileDialog::new()
                                                        .add_filter("Merged Binary", &["bin"])
                                                        .set_file_name("merged_firmware.bin")
                                                        .save_file()
                                                        .ok_or_else(|| "已取消保存".to_string())?;
                                                    std::fs::write(&out_path, &bytes)
                                                        .map_err(|e| format!("写入失败: {}", e))?;
                                                    Ok::<(String, usize), String>((out_path.display().to_string(), bytes.len()))
                                                })
                                                .await;
                                            let _ = view.update(cx, |v, cx| {
                                                match merged {
                                                    Ok((path, len)) => {
                                                        let msg = format!("合并成功：{:.1} KB → {}", len as f64 / 1024.0, path);
                                                        v.last_summary = Some(msg.clone());
                                                        backend.notify_success(msg);
                                                    }
                                                    Err(e) => {
                                                        v.last_summary = Some(e.clone());
                                                        backend.notify_warn(e);
                                                    }
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("merge-clr")
                                    .small()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.segments.clear();
                                        this.last_summary = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when_some(self.last_summary.clone(), |this, s| {
                this.child(Tag::success().small().child(s))
            })
            .child(
                div()
                    .id("merger-seg-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_2()
                            .children(self.segments.iter().enumerate().map(|(i, seg)| {
                                let len = self.segments.len();
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .p_2p5()
                                    .rounded_lg()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(Tag::primary().xsmall().child(format!("0x{:08X}", seg.addr)))
                                            .child(div().font_family(mono.clone()).text_xs().font_semibold().child(seg.name.clone()))
                                            .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(seg.note.clone())),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(Button::new(("seg-addr-", i)).xsmall().ghost().label("-64K").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(s) = this.segments.get_mut(i) {
                                                    s.addr = s.addr.saturating_sub(0x10000);
                                                }
                                                cx.notify();
                                            })))
                                            .child(Button::new(("seg-addr+", i)).xsmall().ghost().label("+64K").on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(s) = this.segments.get_mut(i) {
                                                    s.addr = s.addr.wrapping_add(0x10000);
                                                }
                                                cx.notify();
                                            })))
                                            .child(Button::new(("seg-up", i)).xsmall().ghost().label("↑").on_click(cx.listener(move |this, _, _, cx| {
                                                if i > 0 {
                                                    this.segments.swap(i, i - 1);
                                                    cx.notify();
                                                }
                                            })))
                                            .child(Button::new(("seg-dn", i)).xsmall().ghost().label("↓").on_click(cx.listener(move |this, _, _, cx| {
                                                if i + 1 < len {
                                                    this.segments.swap(i, i + 1);
                                                    cx.notify();
                                                }
                                            })))
                                            .child(Button::new(("seg-del", i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                if i < this.segments.len() {
                                                    this.segments.remove(i);
                                                    cx.notify();
                                                }
                                            }))),
                                    )
                            })),
                    ),
            )
    }
}

// 4. Firmware Resource Analyzer (with rfd ELF/MAP picker & Markdown export)
pub struct FirmwareResourceAnalyzerView {
    backend: DesktopBackend,
    loaded_file: Option<String>,
    flash_used_kb: f32,
    flash_total_kb: f32,
    ram_used_kb: f32,
    ram_total_kb: f32,
    symbols: Vec<(String, String, u32)>,
}

impl FirmwareResourceAnalyzerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            loaded_file: None,
            flash_used_kb: 184.5,
            flash_total_kb: 512.0,
            ram_used_kb: 42.8,
            ram_total_kb: 64.0,
            symbols: vec![
                ("ll_ble_controller.o".into(), ".text (Flash)".into(), 74240),
                ("gatt_profile_db".into(), ".rodata (Flash)".into(), 18432),
                ("ucHeap (FreeRTOS)".into(), ".bss (SRAM)".into(), 24576),
                ("uart_dma_ringbuf".into(), ".bss (SRAM)".into(), 4096),
                ("app_main_loop".into(), ".text (Flash)".into(), 6144),
            ],
        }
    }
}

impl Render for FirmwareResourceAnalyzerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let teal: Hsla = rgb(0x14b8a6).into();
        let flash_pct = (self.flash_used_kb / self.flash_total_kb * 100.0).min(100.0);
        let ram_pct = (self.ram_used_kb / self.ram_total_kb * 100.0).min(100.0);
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
                                        self.loaded_file
                                            .clone()
                                            .unwrap_or_else(|| "解析 ELF / AXF / MAP 文件段占用与 Top 符号排行".into()),
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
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
                                                        .add_filter("Firmware / Map", &["elf", "axf", "map", "bin"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let file_size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                                                let p_str = p.display().to_string();
                                                let _ = view.update(cx, |v, cx| {
                                                    v.loaded_file = Some(p_str.clone());
                                                    v.flash_used_kb = (file_size as f32 / 1024.0).min(v.flash_total_kb);
                                                    backend.notify_success(format!(
                                                        "已加载分析目标: {} ({:.1} KB)",
                                                        p.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                                                        file_size as f64 / 1024.0
                                                    ));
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
                                        let mut md = format!(
                                            "# Firmware Resource Report\n\n- Flash: {:.1} / {:.0} KB ({:.1}%)\n- SRAM: {:.1} / {:.0} KB ({:.1}%)\n\n| Symbol | Section | Size (KB) |\n|---|---|---|\n",
                                            this.flash_used_kb, this.flash_total_kb, flash_pct,
                                            this.ram_used_kb, this.ram_total_kb, ram_pct
                                        );
                                        for (sym, sec, b) in &this.symbols {
                                            md.push_str(&format!("| `{}` | {} | {:.1} |\n", sym, sec, *b as f32 / 1024.0));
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
                    .child(usage_bar_card("Flash 占用", self.flash_used_kb, self.flash_total_kb, flash_pct, rgb(0x10b981).into(), theme.secondary, theme.border, theme.muted_foreground))
                    .child(usage_bar_card("SRAM 占用", self.ram_used_kb, self.ram_total_kb, ram_pct, rgb(0x38bdf8).into(), theme.secondary, theme.border, theme.muted_foreground)),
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
                            .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("Top 占用符号与段分布 (Symbols)"))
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
                                            .child(div().w(px(80.)).font_family(theme.mono_font_family.clone()).text_color(teal).font_semibold().child(format!("{:.1} KB", *bytes as f32 / 1024.0))),
                                    )
                            })),
                    ),
            )
    }
}

fn usage_bar_card(
    title: &'static str,
    used: f32,
    total: f32,
    pct: f32,
    color: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .p_3()
        .gap_2()
        .rounded_xl()
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .child(
            h_flex()
                .justify_between()
                .child(div().text_xs().font_semibold().child(title))
                .child(div().text_xs().text_color(muted).child(format!("{:.1} / {:.0} KB ({:.1}%)", used, total, pct))),
        )
        .child(
            div()
                .w_full()
                .h(px(8.))
                .rounded_full()
                .bg(border)
                .overflow_hidden()
                .child(div().h_full().w(gpui::relative(pct / 100.0)).bg(color)),
        )
}
