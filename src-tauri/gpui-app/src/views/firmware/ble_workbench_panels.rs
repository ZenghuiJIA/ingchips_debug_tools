//! Pure-Rust GPUI panels for the expanded BLE Workbench:
//! 1. Native PC Bluetooth LE Central (Scanner + GATT Explorer + Notify Waveform Bridge)
//! 2. Advertising (AD) Offline Decoder & Visual Builder (with C Array Export)
//! 3. BLE Connection Parameter Core Spec Validator & Throughput Calculator

use super::ble_rf_console::{BleRfHciConsoleView, BleSubTab};
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Hsla, SharedString};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    build_ad_payload, crc16_ccitt_false, decode_ad_structures, decode_hci_h4_packet,
    evaluate_ble_connection_params, format_hex_spaced, lookup_company_name,
    parse_hex_bytes_flexible, AdBuildInput, BleCalcInput, BleOtaProfile, BlePhyKind,
    INGCHIPS_FOTA_CTRL_UUID, INGCHIPS_FOTA_DATA_UUID, INGCHIPS_FOTA_SERVICE_UUID,
};
use std::sync::atomic::Ordering;

impl BleRfHciConsoleView {
    pub(super) fn render_subtab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let snap = self.backend.ble_central.snapshot();
        let dev_badge = if snap.devices.is_empty() {
            String::new()
        } else {
            format!(" ({})", snap.devices.len())
        };
        let items: [(BleSubTab, String); 5] = [
            (
                BleSubTab::Central,
                format!(
                    "{}{}",
                    loc_text("蓝牙 Central (扫描/GATT)", "藍牙 Central (掃描/GATT)", "BLE Central (Scan/GATT)"),
                    dev_badge
                ),
            ),
            (
                BleSubTab::RfHci,
                loc_text("RF / HCI / 扫频 / PCAP", "RF / HCI / 掃頻 / PCAP", "RF / HCI / Sweep / PCAP").into(),
            ),
            (
                BleSubTab::AdvTools,
                loc_text("广播包解析 & 构造", "廣播包解析 & 構造", "ADV Decoder & Builder").into(),
            ),
            (
                BleSubTab::ParamCalc,
                loc_text("连接参数 & 吞吐计算", "連接參數 & 吞吐計算", "Conn Param & Throughput").into(),
            ),
            (
                BleSubTab::Ota,
                loc_text("FOTA 无线升级", "FOTA 無線升級", "BLE FOTA / OTA").into(),
            ),
        ];

        h_flex()
            .gap_1p5()
            .p_1()
            .rounded_xl()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex_wrap()
            .children(items.into_iter().enumerate().map(|(i, (tab, label))| {
                let active = self.sub_tab == tab;
                div()
                    .id(("ble-subtab", i))
                    .px_3()
                    .py_1()
                    .rounded_lg()
                    .cursor_pointer()
                    .text_xs()
                    .font_semibold()
                    .bg(if active {
                        sem.info.opacity(0.18)
                    } else {
                        theme.secondary
                    })
                    .border_1()
                    .border_color(if active { sem.info } else { theme.border.opacity(0.0) })
                    .text_color(if active { sem.info } else { theme.muted_foreground })
                    .hover(|s| s.text_color(theme.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sub_tab = tab;
                        cx.notify();
                    }))
                    .child(label)
            }))
    }

    pub(super) fn render_central_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();
        let snap = self.backend.ble_central.snapshot();

        let filter_kw = self
            .central_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let min_rssi = self.central_min_rssi;

        let filtered_devices: Vec<_> = snap
            .devices
            .iter()
            .filter(|d| {
                if let Some(floor) = min_rssi {
                    if d.rssi.unwrap_or(-127) < floor {
                        return false;
                    }
                }
                if filter_kw.is_empty() {
                    return true;
                }
                d.name.to_ascii_lowercase().contains(&filter_kw)
                    || d.address.to_ascii_lowercase().contains(&filter_kw)
                    || d.vendor_label
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&filter_kw)
                    || d.service_uuids
                        .iter()
                        .any(|u| u.to_ascii_lowercase().contains(&filter_kw))
            })
            .cloned()
            .collect();

        let selected_dev = self
            .selected_ble_device_id
            .as_ref()
            .and_then(|id| snap.devices.iter().find(|d| &d.id == id))
            .cloned();

        let rate_label = if snap.rx_bytes_per_sec >= 1024.0 {
            format!("{:.2} KB/s", snap.rx_bytes_per_sec / 1024.0)
        } else {
            format!("{:.0} B/s", snap.rx_bytes_per_sec)
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2p5()
            // Top Central control bar
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("ble-scan-toggle")
                            .small()
                            .when(!snap.scanning, |b| b.primary())
                            .when(snap.scanning, |b| b.danger())
                            .icon(if snap.scanning { IconName::CircleX } else { IconName::Search })
                            .label(if snap.scanning {
                                loc_text("停止扫描", "停止掃描", "Stop Scan")
                            } else {
                                loc_text("开始扫描 BLE", "開始掃描 BLE", "Start BLE Scan")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.backend.ble_central.snapshot().scanning {
                                    this.backend.ble_central.stop_scan();
                                } else if let Err(e) = this.backend.ble_central.start_scan() {
                                    this.backend.notify_error(e);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(rem_px(210.))
                            .child(Input::new(&self.central_filter_input).small()),
                    )
                    .child(
                        Button::new("ble-rssi-floor")
                            .xsmall()
                            .ghost()
                            .label(match min_rssi {
                                None => "RSSI: 全部".to_string(),
                                Some(v) => format!("RSSI >= {} dBm", v),
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.central_min_rssi = match this.central_min_rssi {
                                    None => Some(-85),
                                    Some(-85) => Some(-70),
                                    Some(-70) => Some(-55),
                                    _ => None,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-clear-devs")
                            .xsmall()
                            .ghost()
                            .label(loc_text("清空列表", "清空列表", "Clear"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.backend.ble_central.clear_devices();
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when_some(snap.adapter_info.clone(), |row, info| {
                        row.child(Tag::info().small().child(info))
                    })
                    .when(snap.adapter_info.is_none(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("惰性纯 Rust 蓝牙引擎（点击扫描才启用，零启动内存开销）"),
                        )
                    }),
            )
            .when_some(snap.last_error.clone(), |col, err| {
                col.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .rounded_lg()
                        .border_1()
                        .border_color(sem.danger.opacity(0.6))
                        .bg(sem.danger.opacity(0.1))
                        .text_xs()
                        .text_color(sem.danger)
                        .child(format!("⚠ {}", err)),
                )
            })
            // 2-column stretch layout (explicit div().flex().flex_row() per AGENTS.md!)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    // Left column: Scanned Devices + Selected Device AD details
                    .child(
                        v_flex()
                            .w(rem_px(430.))
                            .h_full()
                            .min_h_0()
                            .gap_2()
                            .child(
                                div()
                                    .id("ble-dev-list")
                                    .flex_1()
                                    .min_h_0()
                                    .p_2()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .overflow_y_scroll()
                                    .child(if filtered_devices.is_empty() {
                                        v_flex()
                                            .py_8()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(theme.muted_foreground)
                                                    .child(if snap.scanning {
                                                        "正在扫描周围 BLE 广播设备..."
                                                    } else {
                                                        "点击「开始扫描 BLE」使用本机蓝牙发现周围设备"
                                                    }),
                                            )
                                            .into_any_element()
                                    } else {
                                        v_flex()
                                            .gap_1p5()
                                            .children(filtered_devices.iter().enumerate().map(
                                                |(idx, dev)| {
                                                    let is_sel = self
                                                        .selected_ble_device_id
                                                        .as_deref()
                                                        == Some(dev.id.as_str());
                                                    let is_conn = snap
                                                        .connected_device_id
                                                        .as_deref()
                                                        == Some(dev.id.as_str());
                                                    let rssi = dev.rssi.unwrap_or(-100);
                                                    let rssi_col = if rssi >= -60 {
                                                        sem.success
                                                    } else if rssi >= -80 {
                                                        sem.warning
                                                    } else {
                                                        sem.danger
                                                    };
                                                    let dev_id_click = dev.id.clone();
                                                    let dev_id_conn = dev.id.clone();
                                                    v_flex()
                                                        .id(("ble-dev-row", idx))
                                                        .p_2()
                                                        .gap_1()
                                                        .rounded_lg()
                                                        .cursor_pointer()
                                                        .border_1()
                                                        .border_color(if is_conn {
                                                            sem.success
                                                        } else if is_sel {
                                                            sem.info
                                                        } else {
                                                            theme.border
                                                        })
                                                        .bg(if is_sel {
                                                            sem.info.opacity(0.08)
                                                        } else {
                                                            theme.background
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.selected_ble_device_id =
                                                                Some(dev_id_click.clone());
                                                            cx.notify();
                                                        }))
                                                        .child(
                                                            h_flex()
                                                                .justify_between()
                                                                .items_center()
                                                                .gap_2()
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_bold()
                                                                        .truncate()
                                                                        .child(dev.name.clone()),
                                                                )
                                                                .child(
                                                                    h_flex()
                                                                        .gap_1()
                                                                        .items_center()
                                                                        .child(
                                                                            div()
                                                                                .text_xs()
                                                                                .font_family(mono.clone())
                                                                                .font_bold()
                                                                                .text_color(rssi_col)
                                                                                .child(format!(
                                                                                    "{} dBm",
                                                                                    rssi
                                                                                )),
                                                                        )
                                                                        .child(
                                                                            Button::new(("ble-conn-btn", idx))
                                                                                .xsmall()
                                                                                .when(is_conn, |b| b.danger())
                                                                                .when(!is_conn, |b| b.primary())
                                                                                .disabled(snap.busy)
                                                                                .label(if is_conn { "断开" } else { "连接" })
                                                                                .on_click(cx.listener(
                                                                                    move |this, _, _, cx| {
                                                                                        if is_conn {
                                                                                            this.backend.ble_central.disconnect();
                                                                                        } else if let Err(e) = this
                                                                                            .backend
                                                                                            .ble_central
                                                                                            .connect(dev_id_conn.clone())
                                                                                        {
                                                                                            this.backend.notify_error(e);
                                                                                        }
                                                                                        cx.notify();
                                                                                    },
                                                                                )),
                                                                        ),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .justify_between()
                                                                .text_size(rem_px(10.5))
                                                                .text_color(theme.muted_foreground)
                                                                .child(
                                                                    div()
                                                                        .font_family(mono.clone())
                                                                        .child(format!(
                                                                            "{}{}",
                                                                            dev.address,
                                                                            dev.vendor_label
                                                                                .as_deref()
                                                                                .map(|v| format!(" · {v}"))
                                                                                .unwrap_or_default()
                                                                        )),
                                                                )
                                                                .child(format!(
                                                                    "#{}{}",
                                                                    dev.seen_count,
                                                                    dev.est_adv_interval_ms
                                                                        .map(|ms| format!(" · ~{ms}ms"))
                                                                        .unwrap_or_default()
                                                                )),
                                                        )
                                                },
                                            ))
                                            .into_any_element()
                                    }),
                            )
                            // Selected device quick actions (Push RSSI to Waveform + AD info)
                            .when_some(selected_dev, |col, dev| {
                                let pushing_rssi = snap.push_rssi_device.as_deref()
                                    == Some(dev.id.as_str());
                                let dev_id_rssi = dev.id.clone();
                                let mfg_summary = if dev.manufacturer_data.is_empty() {
                                    "无厂商自定义广播数据".to_string()
                                } else {
                                    dev.manufacturer_data
                                        .iter()
                                        .map(|(cid, bytes)| {
                                            format!(
                                                "0x{:04X} ({}): {}",
                                                cid,
                                                lookup_company_name(*cid).unwrap_or("Vendor"),
                                                format_hex_spaced(bytes)
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join(" | ")
                                };
                                col.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_1p5()
                                        .rounded_xl()
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.secondary)
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_bold()
                                                        .child(format!("选中设备广播: {}", dev.name)),
                                                )
                                                .child(
                                                    Button::new("ble-push-rssi")
                                                        .xsmall()
                                                        .when(pushing_rssi, |b| b.primary())
                                                        .label(if pushing_rssi {
                                                            "RSSI 推波形中"
                                                        } else {
                                                            "推 RSSI 入波形"
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            let next = if pushing_rssi {
                                                                None
                                                            } else {
                                                                Some(dev_id_rssi.clone())
                                                            };
                                                            this.backend
                                                                .ble_central
                                                                .set_push_rssi_device(next);
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(rem_px(10.5))
                                                .font_family(mono.clone())
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "Services({}) | {}",
                                                    dev.service_uuids.len(),
                                                    mfg_summary
                                                )),
                                        ),
                                )
                            }),
                    )
                    // Right column: GATT Services Tree + Write Bar + Live Notify Logs
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .gap_2()
                            // Connected header + throughput stats
                            .child(
                                h_flex()
                                    .p_2()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .child(if let Some(ref nm) = snap.connected_device_name {
                                        Tag::success().small().child(format!("已连接: {}", nm))
                                    } else {
                                        Tag::secondary().small().child("GATT 未连接")
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .text_color(sem.info)
                                            .child(format!(
                                                "速率: {} · {} pkts / {} B",
                                                rate_label,
                                                snap.rx_packets_total,
                                                snap.rx_bytes_total
                                            )),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        Button::new("ble-push-ntf-wave")
                                            .xsmall()
                                            .when(snap.push_notify_to_waveform, |b| b.primary())
                                            .label(if snap.push_notify_to_waveform {
                                                "Notify→波形:开"
                                            } else {
                                                "Notify→波形:关"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let cur = this
                                                    .backend
                                                    .ble_central
                                                    .snapshot()
                                                    .push_notify_to_waveform;
                                                this.backend
                                                    .ble_central
                                                    .set_push_notify_to_waveform(!cur);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("ble-clr-gatt-log")
                                            .xsmall()
                                            .ghost()
                                            .label("清日志")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.backend.ble_central.clear_logs();
                                                cx.notify();
                                            })),
                                    ),
                            )
                            // GATT Tree
                            .child(
                                div()
                                    .id("ble-gatt-tree")
                                    .flex_1()
                                    .min_h_0()
                                    .p_2()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .overflow_y_scroll()
                                    .child(if snap.services.is_empty() {
                                        div()
                                            .py_6()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("在左侧点击任意设备的「连接」，将自动枚举 GATT Service / Characteristic 与权限（READ/WRITE/NOTIFY）。")
                                            .into_any_element()
                                    } else {
                                        v_flex()
                                            .gap_2()
                                            .children(snap.services.iter().enumerate().map(
                                                |(si, svc)| {
                                                    v_flex()
                                                        .p_2()
                                                        .gap_1p5()
                                                        .rounded_lg()
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .bg(theme.background)
                                                        .child(
                                                            h_flex()
                                                                .gap_2()
                                                                .items_center()
                                                                .child(Tag::info().small().child(svc.short_uuid.clone()))
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_bold()
                                                                        .child(svc.display_name.clone()),
                                                                ),
                                                        )
                                                        .children(svc.characteristics.iter().enumerate().map(|(ci, ch)| {
                                                            let key = (ch.service_uuid.clone(), ch.uuid.clone());
                                                            let is_wr_sel = self.selected_gatt_char.as_ref() == Some(&key);
                                                            let is_sub = snap.subscribed_chars.iter().any(|s| s == &ch.uuid);
                                                            let su_r = ch.service_uuid.clone();
                                                            let cu_r = ch.uuid.clone();
                                                            let su_n = ch.service_uuid.clone();
                                                            let cu_n = ch.uuid.clone();
                                                            let key_sel = key.clone();
                                                            let mut props = Vec::new();
                                                            if ch.can_read { props.push("RD"); }
                                                            if ch.can_write { props.push("WR"); }
                                                            if ch.can_write_no_rsp { props.push("WNR"); }
                                                            if ch.can_notify { props.push("NTF"); }
                                                            if ch.can_indicate { props.push("IND"); }

                                                            v_flex()
                                                                .p_1p5()
                                                                .gap_1()
                                                                .rounded_md()
                                                                .border_1()
                                                                .border_color(if is_wr_sel { sem.success } else { theme.border.opacity(0.6) })
                                                                .child(
                                                                    h_flex()
                                                                        .justify_between()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(
                                                                            h_flex()
                                                                                .gap_1p5()
                                                                                .items_center()
                                                                                .child(
                                                                                    div()
                                                                                        .text_xs()
                                                                                        .font_family(mono.clone())
                                                                                        .font_semibold()
                                                                                        .child(ch.short_uuid.clone()),
                                                                                )
                                                                                .child(
                                                                                    div()
                                                                                        .text_size(rem_px(10.5))
                                                                                        .text_color(theme.muted_foreground)
                                                                                        .child(format!("{} [{}]", ch.display_name, props.join("/"))),
                                                                                ),
                                                                        )
                                                                        .child(
                                                                            h_flex()
                                                                                .gap_1()
                                                                                .when(ch.can_read, |r| {
                                                                                    r.child(
                                                                                        Button::new(("gatt-rd", si * 100 + ci))
                                                                                            .xsmall()
                                                                                            .label("读")
                                                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                                                if let Err(e) = this.backend.ble_central.read_characteristic(&su_r, &cu_r) {
                                                                                                    this.backend.notify_error(e);
                                                                                                }
                                                                                                cx.notify();
                                                                                            })),
                                                                                    )
                                                                                })
                                                                                .when(ch.can_notify || ch.can_indicate, |r| {
                                                                                    r.child(
                                                                                        Button::new(("gatt-sub", si * 100 + ci))
                                                                                            .xsmall()
                                                                                            .when(is_sub, |b| b.primary())
                                                                                            .label(if is_sub { "已订阅" } else { "订阅" })
                                                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                                                if let Err(e) = this.backend.ble_central.set_notify(&su_n, &cu_n, !is_sub) {
                                                                                                    this.backend.notify_error(e);
                                                                                                }
                                                                                                cx.notify();
                                                                                            })),
                                                                                    )
                                                                                })
                                                                                .when(ch.can_write || ch.can_write_no_rsp, |r| {
                                                                                    r.child(
                                                                                        Button::new(("gatt-sel", si * 100 + ci))
                                                                                            .xsmall()
                                                                                            .when(is_wr_sel, |b| b.primary())
                                                                                            .label(if is_wr_sel { "写目标" } else { "选写" })
                                                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                                                this.selected_gatt_char = Some(key_sel.clone());
                                                                                                cx.notify();
                                                                                            })),
                                                                                    )
                                                                                }),
                                                                        ),
                                                                )
                                                                .when_some(ch.last_value_hex.clone(), |row, hex| {
                                                                    row.child(
                                                                        div()
                                                                            .text_size(rem_px(10.5))
                                                                            .font_family(mono.clone())
                                                                            .text_color(sem.success)
                                                                            .child(format!(
                                                                                "HEX: {}  |  UTF-8: {}",
                                                                                hex,
                                                                                ch.last_value_utf8.as_deref().unwrap_or("")
                                                                            )),
                                                                    )
                                                                })
                                                        }))
                                                },
                                            ))
                                            .into_any_element()
                                    }),
                            )
                            // GATT Write bar
                            .child(
                                h_flex()
                                    .p_2()
                                    .gap_2()
                                    .items_center()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .child(
                                        Button::new("gatt-wr-fmt")
                                            .xsmall()
                                            .label(if self.gatt_write_hex { "HEX" } else { "UTF-8" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.gatt_write_hex = !this.gatt_write_hex;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Input::new(&self.gatt_write_input).small()),
                                    )
                                    .child(
                                        Button::new("gatt-wr-req")
                                            .xsmall()
                                            .primary()
                                            .disabled(self.selected_gatt_char.is_none())
                                            .label("Write Req")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.submit_gatt_write(true, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("gatt-wr-cmd")
                                            .xsmall()
                                            .disabled(self.selected_gatt_char.is_none())
                                            .label("Write NoRsp")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.submit_gatt_write(false, cx);
                                            })),
                                    ),
                            )
                            // Compact GATT log tail
                            .child(
                                div()
                                    .id("ble-gatt-log-scroll")
                                    .h(rem_px(130.))
                                    .p_2()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .font_family(mono.clone())
                                    .overflow_y_scroll()
                                    .child(v_flex().gap_0p5().children(
                                        snap.logs.iter().rev().take(80).map(|l| {
                                            div().text_size(rem_px(10.5)).child(format!(
                                                "[{}] {} | {} {}",
                                                l.direction, l.char_label, l.hex, l.text
                                            ))
                                        }),
                                    )),
                            ),
                    ),
            )
    }

    fn submit_gatt_write(&mut self, with_response: bool, cx: &mut Context<Self>) {
        let Some((su, cu)) = self.selected_gatt_char.clone() else {
            self.backend.notify_warn("请先点击特征右侧的「选写」按钮选定写入目标");
            return;
        };
        let raw_txt = self.gatt_write_input.read(cx).value().to_string();
        let bytes = if self.gatt_write_hex {
            match parse_hex_bytes_flexible(&raw_txt) {
                Ok(b) => b,
                Err(e) => {
                    self.backend.notify_error(e);
                    return;
                }
            }
        } else {
            raw_txt.into_bytes()
        };
        if let Err(e) = self
            .backend
            .ble_central
            .write_characteristic(&su, &cu, bytes, with_response)
        {
            self.backend.notify_error(e);
        }
        cx.notify();
    }

    pub(super) fn render_adv_tools_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();

        // Decode left-side raw hex input
        let adv_raw_str = self.adv_decode_input.read(cx).value().to_string();
        let decoded_res = parse_hex_bytes_flexible(&adv_raw_str)
            .and_then(|bytes| decode_ad_structures(&bytes).map(|fields| (bytes.len(), fields)));

        // Build right-side AD payload live
        let uuid_list: Vec<u16> = self
            .adv_build_uuids_input
            .read(cx)
            .value()
            .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
            .filter_map(|tok| {
                let t = tok.trim().trim_start_matches("0x").trim_start_matches("0X");
                if t.is_empty() {
                    None
                } else {
                    u16::from_str_radix(t, 16).ok()
                }
            })
            .collect();
        let mfg_cid = {
            let s = self.adv_build_cid_input.read(cx).value();
            let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
            if t.is_empty() {
                None
            } else {
                u16::from_str_radix(t, 16).ok()
            }
        };
        let mfg_data = parse_hex_bytes_flexible(&self.adv_build_mfg_input.read(cx).value())
            .unwrap_or_default();
        let built = build_ad_payload(&AdBuildInput {
            flags: if self.adv_build_flags_on {
                Some(0x06)
            } else {
                None
            },
            local_name: self.adv_build_name_input.read(cx).value().trim().to_string(),
            short_name: false,
            uuid16_list: uuid_list,
            tx_power_dbm: self.adv_build_tx_power,
            mfg_company_id: mfg_cid,
            mfg_payload: mfg_data,
            extended_mode: self.adv_build_extended,
        });
        let built_hex = built.hex.clone();
        let built_c = built.c_array.clone();

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .gap_3()
            // Left: Offline AD Decoder
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .p_3()
                    .gap_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_bold()
                                    .child("AD 广播包离线解码器 (Flags / UUID / iBeacon / 厂商数据)"),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("adv-sample-ibeacon")
                                            .xsmall()
                                            .ghost()
                                            .label("填 iBeacon 示例")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.adv_decode_input.update(cx, |i, cx| {
                                                    i.set_value(
                                                        "02 01 06 1A FF 4C 00 02 15 E2 C5 6D B5 DF FB 48 D2 B0 60 D0 F5 A7 10 96 E0 00 01 00 02 C5",
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("adv-sample-ing")
                                            .xsmall()
                                            .ghost()
                                            .label("填 INGChips 示例")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.adv_decode_input.update(cx, |i, cx| {
                                                    i.set_value(
                                                        "02 01 06 05 03 0F 18 E0 FF 08 09 49 4E 47 5F 42 4C 45 05 FF AC 06 01 02",
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(Input::new(&self.adv_decode_input).small())
                    .child(
                        div()
                            .id("adv-decode-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(match decoded_res {
                                Ok((total_b, fields)) => v_flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(sem.success)
                                            .child(format!(
                                                "解析成功：共 {} B，{} 个 AD 结构",
                                                total_b,
                                                fields.len()
                                            )),
                                    )
                                    .children(fields.into_iter().map(|f| {
                                        v_flex()
                                            .p_2()
                                            .gap_0p5()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.background)
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        Tag::info()
                                                            .small()
                                                            .child(format!("0x{:02X}", f.ad_type)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_bold()
                                                            .child(f.type_name),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(sem.success)
                                                    .child(f.summary),
                                            )
                                            .child(
                                                div()
                                                    .text_size(rem_px(10.5))
                                                    .font_family(mono.clone())
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("RAW: {}", f.raw_hex)),
                                            )
                                    }))
                                    .into_any_element(),
                                Err(e) => div()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(sem.danger.opacity(0.1))
                                    .text_xs()
                                    .text_color(sem.danger)
                                    .child(format!("解析错误: {}", e))
                                    .into_any_element(),
                            }),
                    ),
            )
            // Right: AD Payload Builder + C Array Generator
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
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
                            .child(div().text_sm().font_bold().child("广播载荷构造器 & SDK C 数组生成"))
                            .child(if built.overflow {
                                Tag::danger()
                                    .small()
                                    .child(format!("超限 {}/{} B", built.bytes.len(), built.max_bytes))
                            } else {
                                Tag::success()
                                    .small()
                                    .child(format!("{}/{} B", built.bytes.len(), built.max_bytes))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("adv-b-flags")
                                    .xsmall()
                                    .when(self.adv_build_flags_on, |b| b.primary())
                                    .label(if self.adv_build_flags_on {
                                        "Flags 0x06:开"
                                    } else {
                                        "Flags 0x06:关"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adv_build_flags_on = !this.adv_build_flags_on;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("adv-b-ext")
                                    .xsmall()
                                    .when(self.adv_build_extended, |b| b.primary())
                                    .label(if self.adv_build_extended {
                                        "扩展广播 (255B)"
                                    } else {
                                        "传统广播 (31B)"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adv_build_extended = !this.adv_build_extended;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("adv-b-txp")
                                    .xsmall()
                                    .ghost()
                                    .label(match self.adv_build_tx_power {
                                        Some(p) => format!("TxPower: {} dBm", p),
                                        None => "TxPower: 省略".into(),
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adv_build_tx_power = match this.adv_build_tx_power {
                                            None => Some(0),
                                            Some(0) => Some(4),
                                            Some(4) => Some(-4),
                                            _ => None,
                                        };
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(rem_px(82.)).text_xs().child("设备名称:"))
                            .child(div().flex_1().child(Input::new(&self.adv_build_name_input).small())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(rem_px(82.)).text_xs().child("16-bit UUID:"))
                            .child(div().flex_1().child(Input::new(&self.adv_build_uuids_input).small())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(rem_px(82.)).text_xs().child("厂商ID/数据:"))
                            .child(div().w(rem_px(86.)).child(Input::new(&self.adv_build_cid_input).small()))
                            .child(div().flex_1().child(Input::new(&self.adv_build_mfg_input).small())),
                    )
                    .child(
                        div()
                            .id("adv-build-preview")
                            .flex_1()
                            .min_h_0()
                            .p_2p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.background)
                            .font_family(mono.clone())
                            .text_xs()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_color(sem.info)
                                            .child(format!("HEX: {}", built_hex)),
                                    )
                                    .child(div().child(built_c.clone())),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("adv-copy-hex")
                                    .small()
                                    .icon(IconName::Copy)
                                    .label("复制 HEX")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            built_hex.clone(),
                                        ));
                                        this.backend.notify_success("已复制广播包 HEX");
                                    })),
                            )
                            .child(
                                Button::new("adv-copy-c")
                                    .small()
                                    .primary()
                                    .icon(IconName::Copy)
                                    .label("复制 C 数组")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            built_c.clone(),
                                        ));
                                        this.backend.notify_success("已复制 C 语言 adv_data[] 数组");
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_param_calc_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();
        let report = evaluate_ble_connection_params(&self.calc_input);

        let kpi = |title: &'static str, value: String, color: Hsla| {
            v_flex()
                .flex_1()
                .p_3()
                .gap_1()
                .rounded_xl()
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_lg()
                        .font_bold()
                        .font_family(mono.clone())
                        .text_color(color)
                        .child(value),
                )
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            // Presets bar
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().font_bold().child("常用场景预设:"))
                    .child(
                        Button::new("calc-p-fast")
                            .xsmall()
                            .label("高速透传 (2M/15ms/DLE251)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calc_input = BleCalcInput {
                                    conn_interval_ms: 15.0,
                                    slave_latency: 0,
                                    supervision_timeout_ms: 4000,
                                    att_mtu: 247,
                                    dle_payload: 251,
                                    phy: BlePhyKind::Le2M,
                                    packets_per_ci: 6,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("calc-p-lp")
                            .xsmall()
                            .label("低功耗传感 (1M/100ms/Lat4)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calc_input = BleCalcInput {
                                    conn_interval_ms: 100.0,
                                    slave_latency: 4,
                                    supervision_timeout_ms: 4000,
                                    att_mtu: 64,
                                    dle_payload: 68,
                                    phy: BlePhyKind::Le1M,
                                    packets_per_ci: 1,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("calc-p-coded")
                            .xsmall()
                            .label("远距离 Coded S=8 (50ms)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calc_input = BleCalcInput {
                                    conn_interval_ms: 50.0,
                                    slave_latency: 0,
                                    supervision_timeout_ms: 6000,
                                    att_mtu: 247,
                                    dle_payload: 251,
                                    phy: BlePhyKind::LeCodedS8,
                                    packets_per_ci: 2,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("calc-p-ios")
                            .xsmall()
                            .label("iOS 兼容 (30ms/Lat2/MTU185)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calc_input = BleCalcInput {
                                    conn_interval_ms: 30.0,
                                    slave_latency: 2,
                                    supervision_timeout_ms: 4000,
                                    att_mtu: 185,
                                    dle_payload: 189,
                                    phy: BlePhyKind::Le2M,
                                    packets_per_ci: 4,
                                };
                                cx.notify();
                            })),
                    ),
            )
            // KPI Row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .child(kpi(
                        "Core Spec 合规判定",
                        if report.spec_valid { "PASS 合规".into() } else { "FAIL 违规".into() },
                        if report.spec_valid { sem.success } else { sem.danger },
                    ))
                    .child(kpi(
                        "理论最大应用吞吐量",
                        format!(
                            "{:.1} kbps ({:.1} KB/s)",
                            report.max_throughput_kbps, report.max_throughput_kbs
                        ),
                        sem.info,
                    ))
                    .child(kpi(
                        "单包空中耗时 / 单事件",
                        format!(
                            "{} µs / {} µs",
                            report.single_pkt_airtime_us, report.event_airtime_us
                        ),
                        sem.warning,
                    ))
                    .child(kpi(
                        "射频活跃占空比",
                        format!("{:.2} %", report.radio_duty_cycle_pct),
                        sem.purple,
                    )),
            )
            // Parameter adjustment controls
            .child(
                v_flex()
                    .p_3()
                    .gap_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().w(rem_px(110.)).text_xs().font_bold().child("物理层 PHY:"))
                            .children(BlePhyKind::ALL.into_iter().enumerate().map(|(i, phy)| {
                                let active = self.calc_input.phy == phy;
                                Button::new(("calc-phy", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(phy.label())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.phy = phy;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().w(rem_px(110.)).text_xs().font_bold().child("连接间隔 CI:"))
                            .children([7.5_f64, 15.0, 30.0, 50.0, 100.0, 500.0, 1000.0].into_iter().enumerate().map(|(i, v)| {
                                let active = (self.calc_input.conn_interval_ms - v).abs() < 0.01;
                                Button::new(("calc-ci", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("{v} ms"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.conn_interval_ms = v;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().w(rem_px(110.)).text_xs().font_bold().child("Latency / Timeout:"))
                            .children([0u16, 1, 2, 4, 10, 30].into_iter().enumerate().map(|(i, l)| {
                                let active = self.calc_input.slave_latency == l;
                                Button::new(("calc-lat", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("Lat={l}"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.slave_latency = l;
                                        cx.notify();
                                    }))
                            }))
                            .child(div().w(rem_px(16.)))
                            .children([500u32, 1000, 2000, 4000, 6000].into_iter().enumerate().map(|(i, to)| {
                                let active = self.calc_input.supervision_timeout_ms == to;
                                Button::new(("calc-to", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("TO={to}ms"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.supervision_timeout_ms = to;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().w(rem_px(110.)).text_xs().font_bold().child("MTU / DLE / 包数:"))
                            .children([23u16, 64, 185, 247, 512].into_iter().enumerate().map(|(i, m)| {
                                let active = self.calc_input.att_mtu == m;
                                Button::new(("calc-mtu", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("MTU={m}"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.att_mtu = m;
                                        cx.notify();
                                    }))
                            }))
                            .child(div().w(rem_px(12.)))
                            .children([27u16, 128, 251].into_iter().enumerate().map(|(i, d)| {
                                let active = self.calc_input.dle_payload == d;
                                Button::new(("calc-dle", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("DLE={d}"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.dle_payload = d;
                                        cx.notify();
                                    }))
                            }))
                            .child(div().w(rem_px(12.)))
                            .children([1u8, 2, 4, 6, 8].into_iter().enumerate().map(|(i, p)| {
                                let active = self.calc_input.packets_per_ci == p;
                                Button::new(("calc-pkts", i))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .label(format!("{p} pkt/CI"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calc_input.packets_per_ci = p;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            // Violations & Warnings diagnostics
            .child(
                div()
                    .id("calc-diag-scroll")
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(div().text_xs().font_bold().child("规范校验与工程建议"))
                            .children(report.violations.iter().map(|v| {
                                div()
                                    .text_xs()
                                    .text_color(sem.danger)
                                    .child(format!("✖ [违规] {}", v))
                            }))
                            .children(report.warnings.iter().map(|w| {
                                div()
                                    .text_xs()
                                    .text_color(sem.warning)
                                    .child(format!("⚠ [提示] {}", w))
                            }))
                            .when(report.violations.is_empty() && report.warnings.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(sem.success)
                                        .child("✔ 当前连接参数完全符合 Bluetooth Core Spec 与主流手机平台兼容性建议。"),
                                )
                            }),
                    ),
            )
    }

    pub(super) fn render_rf_sweep_and_vendor_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();
        let sweep_running = self.sweep_running.load(Ordering::Acquire);
        let sweep_pts = self.sweep_results.lock().map(|v| v.clone()).unwrap_or_default();
        let golden_lbl = self
            .golden_port_idx
            .and_then(|i| self.ports.get(i))
            .map(|p| format!("金机TX: {}", p))
            .unwrap_or_else(|| "金机TX: 无(单板)".into());

        v_flex()
            .p_2p5()
            .gap_2()
            .rounded_xl()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            // Row 1: 40-ch RF Sweep + Dual-Port Golden TX + CSV Export
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(div().text_xs().font_bold().child("产测扫频 / 双板对测:"))
                    .child(
                        Button::new("ble-sweep-preset")
                            .xsmall()
                            .label(self.sweep_preset.label())
                            .disabled(sweep_running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sweep_preset = this.sweep_preset.next();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-golden-port")
                            .xsmall()
                            .ghost()
                            .label(golden_lbl)
                            .disabled(sweep_running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.ports.is_empty() {
                                    this.golden_port_idx = None;
                                } else {
                                    this.golden_port_idx = match this.golden_port_idx {
                                        None => Some(0),
                                        Some(i) if i + 1 < this.ports.len() => Some(i + 1),
                                        _ => None,
                                    };
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-sweep-go")
                            .xsmall()
                            .when(!sweep_running, |b| b.primary())
                            .when(sweep_running, |b| b.danger())
                            .label(if sweep_running { "停止扫频" } else { "启动自动扫频" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_or_stop_rf_sweep(cx);
                            })),
                    )
                    .when(!sweep_pts.is_empty(), |r| {
                        let pts_csv = sweep_pts.clone();
                        r.child(
                            Button::new("ble-sweep-csv")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label(format!("复制扫频 CSV ({})", pts_csv.len()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut csv = String::from("channel,freq_mhz,rx_packets,ref_packets,per_pct\n");
                                    for p in &pts_csv {
                                        let per = if p.expected_pkts > 0 {
                                            100.0 * (1.0 - (p.rx_packets.min(p.expected_pkts) as f64 / p.expected_pkts as f64))
                                        } else {
                                            0.0
                                        };
                                        csv.push_str(&format!("{},{},{},{},{:.2}\n", p.channel, p.freq_mhz, p.rx_packets, p.expected_pkts, per));
                                    }
                                    cx.write_to_clipboard(ClipboardItem::new_string(csv));
                                    this.backend.notify_success("已复制扫频 PER CSV 报告");
                                })),
                        )
                    }),
            )
            // Row 2: Vendor HCI quick presets & custom HEX frame sender
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(div().text_xs().font_bold().child("Vendor / 自定义 HCI:"))
                    .child(
                        Button::new("ble-vhci-bdaddr")
                            .xsmall()
                            .ghost()
                            .label("读 BD_ADDR")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send_ble_frame("HCI_Read_BD_ADDR", vec![0x01, 0x09, 0x10, 0x00], true);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-vhci-cw")
                            .xsmall()
                            .ghost()
                            .label("CW 单载波模板")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let cmd = format!("01 01 FC 02 {:02X} 01", this.channel);
                                this.custom_hci_input.update(cx, |i, cx| i.set_value(cmd, window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ble-vhci-txp")
                            .xsmall()
                            .ghost()
                            .label("TX Power +4dBm")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.custom_hci_input.update(cx, |i, cx| i.set_value("01 02 FC 01 04", window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(180.))
                            .child(Input::new(&self.custom_hci_input).small()),
                    )
                    .child(
                        Button::new("ble-vhci-send")
                            .xsmall()
                            .primary()
                            .label("发送自定义 H4")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let raw = this.custom_hci_input.read(cx).value().to_string();
                                match parse_hex_bytes_flexible(&raw) {
                                    Ok(bytes) if !bytes.is_empty() => {
                                        this.send_ble_frame("Custom_HCI_H4", bytes, true);
                                    }
                                    Ok(_) => this.backend.notify_warn("请输入非空十六进制字节"),
                                    Err(e) => this.backend.notify_error(e),
                                }
                                cx.notify();
                            })),
                    ),
            )
            // Compact sweep results strip when present
            .when(!sweep_pts.is_empty(), |col| {
                col.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .font_family(mono)
                        .children(sweep_pts.iter().take(40).map(|p| {
                            let ok = p.rx_packets > 0;
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .text_size(rem_px(10.))
                                .bg(if ok { sem.success.opacity(0.16) } else { sem.warning.opacity(0.16) })
                                .text_color(if ok { sem.success } else { sem.warning })
                                .child(format!("CH{}:{}", p.channel, p.rx_packets))
                        })),
                )
            })
    }

    pub(super) fn render_ota_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();
        let snap = self.backend.ble_central.snapshot();
        let prog = self.ota_progress.lock().map(|p| p.clone()).unwrap_or_default();
        let pct = if prog.total_bytes > 0 {
            ((prog.sent_bytes as f32 / prog.total_bytes as f32) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let fw_crc = if self.ota_fw_bytes.is_empty() {
            "--".to_string()
        } else {
            format!("0x{:04X}", crc16_ccitt_false(&self.ota_fw_bytes))
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                v_flex()
                    .p_3()
                    .gap_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(div().text_sm().font_bold().child("BLE 无线固件升级 (INGChips FOTA / 通用 GATT OTA)"))
                            .child(if let Some(ref nm) = snap.connected_device_name {
                                Tag::success().small().child(format!("目标设备已连: {}", nm))
                            } else {
                                Tag::warning().small().child("未连接设备（请先在「蓝牙 Central」连接目标板）")
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().text_xs().font_bold().child("升级协议:"))
                            .child(
                                Button::new("ota-prof-ing")
                                    .xsmall()
                                    .when(self.ota_cfg.profile == BleOtaProfile::IngChipsFota, |b| b.primary())
                                    .label(BleOtaProfile::IngChipsFota.label())
                                    .disabled(prog.running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ota_cfg.profile = BleOtaProfile::IngChipsFota;
                                        this.ota_cfg.service_uuid = INGCHIPS_FOTA_SERVICE_UUID.into();
                                        this.ota_cfg.ctrl_uuid = INGCHIPS_FOTA_CTRL_UUID.into();
                                        this.ota_cfg.data_uuid = INGCHIPS_FOTA_DATA_UUID.into();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("ota-prof-gen")
                                    .xsmall()
                                    .when(self.ota_cfg.profile == BleOtaProfile::GenericGatt, |b| b.primary())
                                    .label(BleOtaProfile::GenericGatt.label())
                                    .disabled(prog.running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ota_cfg.profile = BleOtaProfile::GenericGatt;
                                        cx.notify();
                                    })),
                            )
                            .child(div().w(rem_px(12.)))
                            .child(div().text_xs().font_bold().child("分块:"))
                            .children([20usize, 64, 128, 180, 240].into_iter().enumerate().map(|(i, sz)| {
                                Button::new(("ota-chunk", i))
                                    .xsmall()
                                    .when(self.ota_cfg.chunk_size == sz, |b| b.primary())
                                    .disabled(prog.running)
                                    .label(format!("{}B", sz))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.ota_cfg.chunk_size = sz;
                                        cx.notify();
                                    }))
                            }))
                            .child(
                                Button::new("ota-wr-mode")
                                    .xsmall()
                                    .ghost()
                                    .disabled(prog.running)
                                    .label(if self.ota_cfg.with_response { "Write Req" } else { "Write NoRsp" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ota_cfg.with_response = !this.ota_cfg.with_response;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("ota-pace")
                                    .xsmall()
                                    .ghost()
                                    .disabled(prog.running)
                                    .label(format!("节流: {}ms", self.ota_cfg.pacing_ms))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ota_cfg.pacing_ms = match this.ota_cfg.pacing_ms {
                                            0 => 5,
                                            5 => 10,
                                            10 => 25,
                                            _ => 0,
                                        };
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Button::new("ota-pick-bin")
                                    .small()
                                    .disabled(prog.running)
                                    .label("选择固件 .bin")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_ota_firmware(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(match self.ota_file_path {
                                        Some(ref p) => format!(
                                            "{} ({} B · CRC16-CCITT={})",
                                            p,
                                            self.ota_fw_bytes.len(),
                                            fw_crc
                                        ),
                                        None => "尚未选择 .bin 固件文件".into(),
                                    }),
                            )
                            .child(
                                Button::new("ota-start-stop")
                                    .small()
                                    .when(!prog.running, |b| b.primary())
                                    .when(prog.running, |b| b.danger())
                                    .disabled(!prog.running && (self.ota_fw_bytes.is_empty() || snap.connected_device_id.is_none()))
                                    .label(if prog.running { "中止升级" } else { "开始 FOTA 无线升级" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_or_cancel_ota(cx);
                                    })),
                            ),
                    ),
            )
            // Progress card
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
                            .child(div().text_xs().font_bold().child("传输进度与校验状态"))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(sem.info)
                                    .child(format!(
                                        "{:.1}% · {}/{} 块 · {:.2} KB/s",
                                        pct, prog.sent_chunks, prog.total_chunks, prog.speed_kbs
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(rem_px(10.))
                            .rounded_full()
                            .bg(theme.background)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(pct / 100.0))
                                    .bg(if prog.failed {
                                        sem.danger
                                    } else if prog.done {
                                        sem.success
                                    } else {
                                        sem.info
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono)
                            .text_color(if prog.failed {
                                sem.danger
                            } else if prog.done {
                                sem.success
                            } else {
                                theme.muted_foreground
                            })
                            .child(if prog.status_text.is_empty() {
                                "就绪：选择 .bin 并在「蓝牙 Central」连接目标板后即可启动纯 Rust 分块无线升级。".into()
                            } else {
                                prog.status_text
                            }),
                    ),
            )
    }

    pub(super) fn render_hci_decoded_rows(&self, cx: &Context<Self>) -> Vec<gpui::AnyElement> {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let mono = theme.mono_font_family.clone();
        if !self.imported_pcap_frames.is_empty() {
            let mut rows = Vec::with_capacity(self.imported_pcap_frames.len().min(200) + 1);
            if let Some(ref lbl) = self.imported_pcap_label {
                rows.push(
                    div()
                        .text_xs()
                        .font_bold()
                        .text_color(sem.info)
                        .child(format!("📂 PCAP 回放模式: {}", lbl))
                        .into_any_element(),
                );
            }
            for f in self.imported_pcap_frames.iter().take(200) {
                let d = &f.decoded;
                let dir_str = if f.direction_rx { "RX" } else { "TX" };
                let badge_col = if d.is_error {
                    sem.danger
                } else if f.direction_rx {
                    sem.success
                } else {
                    sem.info
                };
                rows.push(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .font_family(mono.clone())
                        .child(
                            div()
                                .px_1p5()
                                .rounded_sm()
                                .bg(badge_col.opacity(0.16))
                                .text_color(badge_col)
                                .font_bold()
                                .child(format!("{} {}", dir_str, d.layer)),
                        )
                        .child(div().font_semibold().child(SharedString::from(d.title.clone())))
                        .child(
                            div()
                                .text_color(if d.is_error {
                                    sem.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(SharedString::from(d.detail.clone())),
                        )
                        .into_any_element(),
                );
            }
            return rows;
        }
        if self.hci_frames.is_empty() {
            return vec![div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("尚未捕获 HCI H4 帧（发送或接收 H4 帧后，将自动逐层解码 HCI/L2CAP/ATT/SMP 与中文错误码）。")
                .into_any_element()];
        }
        self.hci_frames
            .iter()
            .rev()
            .take(200)
            .map(|rec| {
                let d = decode_hci_h4_packet(&rec.bytes);
                let dir_str = if rec.direction_rx { "RX" } else { "TX" };
                let badge_col = if d.is_error {
                    sem.danger
                } else if rec.direction_rx {
                    sem.success
                } else {
                    sem.info
                };
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .font_family(mono.clone())
                    .child(
                        div()
                            .px_1p5()
                            .rounded_sm()
                            .bg(badge_col.opacity(0.16))
                            .text_color(badge_col)
                            .font_bold()
                            .child(format!("{} {}", dir_str, d.layer)),
                    )
                    .child(div().font_semibold().child(SharedString::from(d.title)))
                    .child(
                        div()
                            .text_color(if d.is_error {
                                sem.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(SharedString::from(d.detail)),
                    )
                    .into_any_element()
            })
            .collect()
    }
}
