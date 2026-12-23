use super::pane::SerialSessionPane;
use super::store::{close_open_rx_line, ingest_rx_bytes, push_discrete_log_entry};
use super::types::{
    format_framing_label, format_hms_ms, now_ms_u64, RxFramingMode, SessionTransport,
};
use crate::views::ansi::TextEncoding;
use gpui::{Context, Window};
use gpui_component::IndexPath;
use hil_desktop_core::{
    event_bus::WaveformPointsEvent,
    serial::{normalize_port_key, parse_telemetry_line},
    BackendEvent, SerialOpenOptions,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl SerialSessionPane {
    pub fn push_sys_log(&mut self, msg: impl Into<String>) {
        let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
        let flushed = {
            let mut q = self.logs.lock().unwrap();
            let mut st = self.rx_stream_state.lock().unwrap();
            let done = close_open_rx_line(&mut q, &mut st, enc);
            push_discrete_log_entry(
                &mut q,
                &mut st,
                "SYS",
                msg.into(),
                Arc::from(&[][..]),
                now_ms_u64(),
                None,
            );
            done
        };
        if let Some((line_text, line_ts)) = flushed {
            let mut lg = self.auto_logger.lock().unwrap();
            if lg.is_active() {
                lg.write_entry(&format_hms_ms(line_ts), "RX", line_text.trim_end());
            }
        }
        self.log_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn clear_session_logs(&mut self) {
        self.logs.lock().unwrap().clear();
        self.rx_stream_state.lock().unwrap().clear_open_buffer();
        self.frozen_logs.clear();
        self.tty_buffer.lock().unwrap().clear();
        self.selected_seq_range = None;
        self.context_menu_open = false;
        self.context_menu_seq = None;
        self.rx_bytes.store(0, Ordering::Relaxed);
        self.tx_bytes.store(0, Ordering::Relaxed);
        self.log_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub fn disconnect_if_open(&mut self) {
        let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
        let flushed = {
            let mut q = self.logs.lock().unwrap();
            let mut st = self.rx_stream_state.lock().unwrap();
            close_open_rx_line(&mut q, &mut st, enc)
        };
        if let Some((line_text, line_ts)) = flushed {
            let mut lg = self.auto_logger.lock().unwrap();
            if lg.is_active() {
                lg.write_entry(&format_hms_ms(line_ts), "RX", line_text.trim_end());
            }
        }

        if let Some(sid) = self.net_session_id.lock().unwrap().take() {
            self.backend.network.stop_session(sid);
        }
        if let Some(flag) = self.rtt_stop_flag.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
        self.net_peer_count.store(0, Ordering::Release);
        *self.net_tx_sender.lock().unwrap() = None;
        self.connecting_in_flight.store(false, Ordering::Release);
        self.reconnect_pending.store(false, Ordering::Release);
        *self.active_port_filter.lock().unwrap() = None;

        if let Some(leased) = self.leased_serial_port.lock().unwrap().take() {
            self.backend.serial.clear_port_telemetry_override(&leased);
            let _ = self.backend.serial.close_for_owner(&leased, &self.owner_tag);
        }
        self.is_connected.store(false, Ordering::Release);
    }

    /// Decision 8A / P1-SER-6: Lossless in-place parameter update without closing handle,
    /// glitching DTR/RTS, or triggering `clear_on_open` log wipe.
    pub(crate) fn apply_live_reconfigure_if_connected(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected.load(Ordering::Acquire) || self.transport != SessionTransport::Serial
        {
            return;
        }
        let Some(port_name) = self.leased_serial_port.lock().unwrap().clone() else {
            return;
        };
        let baud = self.effective_baud_rate(cx);
        let fmt_lbl = format_framing_label(self.data_bits, self.framing);
        let flow_lbl = self.flow_control.label();
        match self.backend.serial.reconfigure(
            &port_name,
            Some(baud),
            Some(self.data_bits),
            Some(self.framing),
            Some(self.flow_control),
        ) {
            Ok(_) => {
                self.status_msg = None;
                self.push_sys_log(format!(
                    "已在线无损热更新 {} 参数 → {} bps ({} / 流控:{})",
                    port_name, baud, fmt_lbl, flow_lbl
                ));
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(e.clone());
                self.backend.notify_error(e);
            }
        }
    }

    pub fn refresh_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.port_refreshing {
            return;
        }
        self.port_refreshing = true;
        let serial = self.backend.serial.clone();
        let prev_selected = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.port_name.clone());
        cx.spawn_in(window, async move |view, cx| {
            let ports = cx
                .background_executor()
                .spawn(async move { serial.list_ports() })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.port_refreshing = false;
                this.ports = ports;
                if let Some(prev) = prev_selected {
                    if let Some(pos) = this.ports.iter().position(|p| p.port_name == prev) {
                        this.selected_port_idx = pos;
                    } else if this.selected_port_idx >= this.ports.len() {
                        this.selected_port_idx = 0;
                    }
                } else if this.selected_port_idx >= this.ports.len() {
                    this.selected_port_idx = 0;
                }
                let items =
                    Self::build_port_select_items(&this.ports, &this.backend, &this.owner_tag);
                let sel = this.selected_port_idx;
                this.port_select.update(cx, |s, cx| {
                    s.set_items(items, window, cx);
                    s.set_selected_index(Some(IndexPath::default().row(sel)), window, cx);
                });
                this.push_sys_log(format!("串口扫描完成：发现 {} 个可用设备", this.ports.len()));
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_connection(&mut self, cx: &mut Context<Self>) {
        if self.is_connected.load(Ordering::Acquire)
            || self.connecting_in_flight.load(Ordering::Acquire)
        {
            let was_connecting = self.connecting_in_flight.load(Ordering::Acquire)
                && !self.is_connected.load(Ordering::Acquire);
            self.disconnect_if_open();
            self.push_sys_log(if was_connecting {
                format!("已取消 {} 连接请求", self.transport.label())
            } else {
                format!("{} 会话已断开", self.transport.label())
            });
            cx.notify();
            return;
        }
        if self.transport != SessionTransport::Serial {
            let addr = if self.transport == SessionTransport::Rtt && !self.rtt_use_tcp {
                let start = self.rtt_ram_start_input.read(cx).value().trim().to_string();
                let size = self.rtt_ram_size_input.read(cx).value().trim().to_string();
                let start_eff = if start.is_empty() { "0x20000000" } else { &start };
                let size_eff = if size.is_empty() { "65536" } else { &size };
                format!("native:{}:{}", start_eff, size_eff)
            } else {
                let raw = self.net_addr_input.read(cx).value().trim().to_string();
                if raw.is_empty() {
                    if self.transport == SessionTransport::Rtt {
                        "127.0.0.1:19021".to_string()
                    } else {
                        self.transport.default_endpoint().to_string()
                    }
                } else {
                    raw
                }
            };
            self.start_network_session(addr, cx);
            return;
        }
        self.connect_serial_with_takeover(false, cx);
    }

    pub(crate) fn connect_serial_with_takeover(
        &mut self,
        takeover: bool,
        cx: &mut Context<Self>,
    ) {
        if self.connecting_in_flight.load(Ordering::Acquire) {
            return;
        }
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("当前未检测到物理串口，可在「⚙ 选项」中触发仿真日志预览多标签与遥测波形");
            cx.notify();
            return;
        };
        let baud = self.effective_baud_rate(cx);
        let opts = SerialOpenOptions {
            baud_rate: baud,
            data_bits: self.data_bits,
            framing: self.framing,
            flow_control: self.flow_control,
            is_daplink: port.is_daplink,
        };
        self.busy_takeover_prompt = None;
        self.connecting_in_flight.store(true, Ordering::Release);
        let serial = self.backend.serial.clone();
        let port_name = port.port_name.clone();
        let owner_tag = self.owner_tag.clone();
        let fmt_lbl = format_framing_label(self.data_bits, self.framing);
        let flow_lbl = self.flow_control.label().to_string();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let open_res = cx
                .background_executor()
                .spawn(async move {
                    if takeover {
                        serial.takeover_with_owner(&port_name, opts, owner_tag)
                    } else {
                        serial.open_with_owner(&port_name, opts, owner_tag)
                    }
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.connecting_in_flight.store(false, Ordering::Release);
                match open_res {
                    Ok(()) => {
                        if this.clear_on_open {
                            this.clear_session_logs();
                        }
                        let norm = normalize_port_key(&port.port_name);
                        *this.leased_serial_port.lock().unwrap() = Some(norm.clone());
                        *this.active_port_filter.lock().unwrap() = Some(norm.clone());
                        *this.reconnect_target_port.lock().unwrap() = Some(norm);
                        this.is_connected.store(true, Ordering::Release);
                        this.status_msg = None;
                        if this.dtr {
                            let _ = this.backend.serial.set_dtr(&port.port_name, true);
                        }
                        if this.rts {
                            let _ = this.backend.serial.set_rts(&port.port_name, true);
                        }
                        this.sync_custom_protocol_rx_schema();
                        this.push_sys_log(format!(
                            "已连接 {} @ {} bps ({} / 流控:{} · 独占租约:{})",
                            port.port_name, baud, fmt_lbl, flow_lbl, this.owner_tag
                        ));
                    }
                    Err(e) => {
                        if e.starts_with("PORT_BUSY") {
                            let cur_owner = this
                                .backend
                                .serial
                                .port_owner(&port.port_name)
                                .unwrap_or_else(|| "其他会话".into());
                            this.busy_takeover_prompt = Some((port.port_name.clone(), cur_owner));
                        } else {
                            this.status_msg = Some(e.clone());
                        }
                        this.push_sys_log(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn inject_demo_rx(&mut self, cx: &mut Context<Self>) {
        let demo_str = format!(
            "\x1b[1;32m[INFO]\x1b[0m \x1b[36m[Tab#{}]\x1b[0m ING9188xx Boot OK | \x1b[33mVbat=3.31V\x1b[0m | roll:12.4, pitch:-3.2, yaw:0.8\r\n",
            self.tab_id
        );
        let demo_bytes = demo_str.as_bytes();
        let ts = now_ms_u64();
        let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
        let mode = RxFramingMode::from_u8(self.rx_framing_mode.load(Ordering::Relaxed));

        self.rx_bytes.fetch_add(demo_bytes.len(), Ordering::Relaxed);
        self.tty_buffer
            .lock()
            .unwrap()
            .feed_bytes_with_encoding(demo_bytes, enc);
        let completed = {
            let mut q = self.logs.lock().unwrap();
            let mut st = self.rx_stream_state.lock().unwrap();
            ingest_rx_bytes(
                &mut q,
                &mut st,
                mode,
                enc,
                demo_bytes,
                ts,
                &self.last_rx_ts,
                None,
            )
        };
        self.log_seq.fetch_add(1, Ordering::Relaxed);
        let _ = Self::record_completed_lines_and_triggers(
            &completed,
            &self.logs,
            &self.rx_stream_state,
            &self.auto_logger,
            &self.trigger_1_enabled,
            &self.trigger_2_enabled,
            &self.custom_triggers,
            &self.log_seq,
        );

        let pts = parse_telemetry_line("roll:12.4, pitch:-3.2, yaw:0.8", ts);
        if !pts.is_empty() {
            self.backend
                .events
                .emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                    port: format!("SIM{}", self.tab_id),
                    points: pts,
                }));
            self.backend.events.flush();
        }
        cx.notify();
    }

    pub(crate) fn trigger_reset(&mut self, bootloader: bool, cx: &mut Context<Self>) {
        if !self.is_connected.load(Ordering::Acquire) {
            self.backend
                .notify_warn("请先连接 DAPLink 串口后再执行硬件复位时序");
            return;
        }
        let Some(port) = self.ports.get(self.selected_port_idx).cloned() else {
            self.push_sys_log("未选择串口");
            cx.notify();
            return;
        };
        if !port.is_daplink {
            self.push_sys_log("安全拦截：仅 DAPLink 设备支持硬件 RTS/DTR 复位时序");
            cx.notify();
            return;
        }
        self.push_sys_log(format!("正在后台执行 {} 复位时序...", port.port_name));
        let serial = self.backend.serial.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { serial.execute_reset_sequence(&port.port_name, bootloader) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(()) => {
                        v.dtr = false;
                        v.rts = false;
                        v.push_sys_log(if bootloader {
                            "已执行 DAPLink ISP Bootloader 复位序列 (RTS=1 → 500ms → DTR 脉冲)"
                        } else {
                            "已执行 DAPLink 普通硬件复位序列 (RTS=0 → 50ms → DTR 脉冲)"
                        });
                    }
                    Err(e) => v.push_sys_log(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
