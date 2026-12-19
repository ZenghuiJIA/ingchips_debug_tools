use super::pane::SerialSessionPane;
use super::store::{ingest_rx_bytes, push_discrete_log_entry};
use super::types::{format_hms_ms, now_ms_u64, RxFramingMode, SessionTransport};
use crate::views::ansi::TextEncoding;
use gpui::Context;
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    event_bus::WaveformPointsEvent,
    serial::parse_telemetry_line,
    BackendEvent, NetworkSessionConfig, NetworkSessionEvent, NetworkTransportKind, TxEol, TxFormat,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

impl SerialSessionPane {
    pub(crate) fn start_network_session(&mut self, addr: String, cx: &mut Context<Self>) {
        self.disconnect_if_open();
        if self.clear_on_open {
            self.clear_session_logs();
        }

        let transport = self.transport;
        let connected_flag = Arc::clone(&self.is_connected);
        let connecting_flag = Arc::clone(&self.connecting_in_flight);
        let peer_count_ref = Arc::clone(&self.net_peer_count);
        let logs_ref = Arc::clone(&self.logs);
        let rx_state_ref = Arc::clone(&self.rx_stream_state);
        let rx_framing_ref = Arc::clone(&self.rx_framing_mode);
        let tty_ref = Arc::clone(&self.tty_buffer);
        let auto_logger_ref = Arc::clone(&self.auto_logger);
        let rx_bytes_ref = Arc::clone(&self.rx_bytes);
        let tx_bytes_ref = Arc::clone(&self.tx_bytes);
        let rx_dirty_ref = Arc::clone(&self.rx_dirty);
        let log_seq_ref = Arc::clone(&self.log_seq);
        let last_rx_ts_ref = Arc::clone(&self.last_rx_ts);
        let text_enc_ref = Arc::clone(&self.text_encoding);
        let trig1_ref = Arc::clone(&self.trigger_1_enabled);
        let trig2_ref = Arc::clone(&self.trigger_2_enabled);
        let custom_trigs_ref = Arc::clone(&self.custom_triggers);
        let backend = self.backend.clone();
        let tab_tag = format!("{}#{}", transport.label(), self.tab_id);
        *self.active_port_filter.lock().unwrap() = Some(tab_tag.clone());

        let is_native_rtt = transport == SessionTransport::Rtt
            && (addr.eq_ignore_ascii_case("native")
                || addr.to_ascii_lowercase().starts_with("native:"));

        // Enter `Connecting` state first — never prematurely set `is_connected = true`
        connecting_flag.store(true, Ordering::Release);

        if is_native_rtt {
            let stop = Arc::new(AtomicBool::new(false));
            *self.rtt_stop_flag.lock().unwrap() = Some(Arc::clone(&stop));
            let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(256);
            let tx_auto = tx.clone();
            *self.net_tx_sender.lock().unwrap() = Some(tx);
            self.push_sys_log(format!("正在探测原生 SWD RTT 控制块 ({}) ...", addr));
            cx.notify();

            std::thread::spawn(move || {
                let push_sys = |dir: &'static str, text: String| {
                    let mut q = logs_ref.lock().unwrap();
                    let mut st = rx_state_ref.lock().unwrap();
                    push_discrete_log_entry(
                        &mut q,
                        &mut st,
                        dir,
                        text,
                        Arc::from(&[][..]),
                        now_ms_u64(),
                        None,
                    );
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                    rx_dirty_ref.store(true, Ordering::Release);
                };

                let mut ram_start = 0x2000_0000u32;
                let mut ram_size = 0x1_0000u32;
                let parts: Vec<&str> = addr.split(':').collect();
                if parts.len() >= 2 {
                    let s = parts[1].trim().trim_start_matches("0x").trim_start_matches("0X");
                    if let Ok(v) = u32::from_str_radix(s, 16) {
                        ram_start = v;
                    }
                }
                if parts.len() >= 3 {
                    if let Ok(v) = parts[2].trim().parse::<u32>() {
                        ram_size = v.clamp(1024, 1024 * 1024);
                    }
                }

                let mut line_acc = String::new();
                match backend.debug_probe.discover_native_rtt(ram_start, ram_size, 4000, None) {
                    Ok(block) => {
                        if stop.load(Ordering::Acquire) {
                            connecting_flag.store(false, Ordering::Release);
                            backend.debug_probe.stop_native_rtt();
                            return;
                        }
                        connecting_flag.store(false, Ordering::Release);
                        connected_flag.store(true, Ordering::Release);
                        push_sys(
                            "SYS",
                            format!(
                                "原生 SWD SEGGER RTT 已连接 (CB=0x{:08X}, UpBuf=0x{:08X}/{}B)",
                                block.cb_address, block.up_buf_addr, block.up_buf_size
                            ),
                        );
                        while !stop.load(Ordering::Acquire) {
                            while let Ok(out) = rx.try_recv() {
                                if let Err(e) =
                                    backend.debug_probe.write_native_rtt(&out, 4000, None)
                                {
                                    if !hil_desktop_core::is_swd_paused_error(&e) {
                                        push_sys("ERR", format!("RTT 写入失败: {}", e));
                                    }
                                }
                            }
                            match backend.debug_probe.poll_native_rtt(4000, None) {
                                Ok(data) if !data.is_empty() => {
                                    let ts = now_ms_u64();
                                    rx_bytes_ref.fetch_add(data.len(), Ordering::Relaxed);
                                    let enc =
                                        TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                                    let mode = RxFramingMode::from_u8(
                                        rx_framing_ref.load(Ordering::Relaxed),
                                    );
                                    tty_ref
                                        .lock()
                                        .unwrap()
                                        .feed_bytes_with_encoding(&data, enc);
                                    let decoded = enc.decode_bytes(&data);
                                    line_acc.push_str(&decoded);
                                    while let Some(nl) = line_acc.find('\n') {
                                        let line: String = line_acc.drain(..=nl).collect();
                                        let pts = parse_telemetry_line(line.trim(), ts);
                                        if !pts.is_empty() {
                                            backend.events.emit(BackendEvent::WaveformPoints(
                                                WaveformPointsEvent {
                                                    port: tab_tag.clone(),
                                                    points: pts,
                                                },
                                            ));
                                        }
                                    }
                                    if line_acc.len() > 8192 {
                                        line_acc.clear();
                                    }

                                    let completed = {
                                        let mut q = logs_ref.lock().unwrap();
                                        let mut st = rx_state_ref.lock().unwrap();
                                        ingest_rx_bytes(
                                            &mut q,
                                            &mut st,
                                            mode,
                                            enc,
                                            &data,
                                            ts,
                                            &last_rx_ts_ref,
                                            None,
                                        )
                                    };
                                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                                    if !completed.is_empty() {
                                        let replies = Self::record_completed_lines_and_triggers(
                                            &completed,
                                            &logs_ref,
                                            &rx_state_ref,
                                            &auto_logger_ref,
                                            &trig1_ref,
                                            &trig2_ref,
                                            &custom_trigs_ref,
                                            &log_seq_ref,
                                        );
                                        for (lbl, bytes) in replies {
                                            if tx_auto.try_send(bytes.clone()).is_ok() {
                                                let ts_now = now_ms_u64();
                                                tx_bytes_ref
                                                    .fetch_add(bytes.len(), Ordering::Relaxed);
                                                {
                                                    let mut q = logs_ref.lock().unwrap();
                                                    let mut st = rx_state_ref.lock().unwrap();
                                                    push_discrete_log_entry(
                                                        &mut q,
                                                        &mut st,
                                                        "TX",
                                                        format!("{}  [触发自动回复]", lbl),
                                                        Arc::from(bytes.into_boxed_slice()),
                                                        ts_now,
                                                        None,
                                                    );
                                                }
                                                let mut lg = auto_logger_ref.lock().unwrap();
                                                if lg.is_active() {
                                                    lg.write_entry(
                                                        &format_hms_ms(ts_now),
                                                        "TX",
                                                        &lbl,
                                                    );
                                                }
                                                log_seq_ref.fetch_add(1, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                    rx_dirty_ref.store(true, Ordering::Release);
                                }
                                Ok(_) => std::thread::sleep(Duration::from_millis(15)),
                                Err(e) => {
                                    if hil_desktop_core::is_swd_paused_error(&e) {
                                        std::thread::sleep(Duration::from_millis(50));
                                        continue;
                                    }
                                    push_sys("ERR", format!("RTT 轮询异常: {}", e));
                                    break;
                                }
                            }
                        }
                        backend.debug_probe.stop_native_rtt();
                    }
                    Err(e) => {
                        connecting_flag.store(false, Ordering::Release);
                        push_sys(
                            "ERR",
                            format!(
                                "原生 SWD RTT 启动失败: {} (也可切换为 TCP RTT 连接 127.0.0.1:19021)",
                                e
                            ),
                        );
                    }
                }
                connecting_flag.store(false, Ordering::Release);
                connected_flag.store(false, Ordering::Release);
                rx_dirty_ref.store(true, Ordering::Release);
            });
            return;
        }

        let net_kind = match transport {
            SessionTransport::TcpServer => NetworkTransportKind::TcpServer,
            SessionTransport::Udp => NetworkTransportKind::Udp,
            _ => NetworkTransportKind::TcpClient,
        };
        let udp_target = if transport == SessionTransport::Udp {
            let t = self.udp_target_input.read(cx).value().trim().to_string();
            if t.is_empty() { None } else { Some(t) }
        } else {
            None
        };
        let cfg = NetworkSessionConfig {
            kind: net_kind,
            endpoint: addr.clone(),
            udp_target,
        };
        let net_sid_ref = Arc::clone(&self.net_session_id);
        let own_sid = Arc::new(AtomicU64::new(0));
        let own_sid_cb = Arc::clone(&own_sid);
        let connecting_flag_cb = Arc::clone(&connecting_flag);
        let is_udp_or_srv = matches!(transport, SessionTransport::Udp | SessionTransport::TcpServer);
        let net_svc_cb = self.backend.network.clone();

        self.push_sys_log(format!("正在连接 {} -> {} ...", transport.label(), addr));
        let res = self.backend.network.start_session(
            cfg,
            tab_tag,
            Arc::new(move |ev| {
                let push_sys = |dir: &'static str, text: String| {
                    let mut q = logs_ref.lock().unwrap();
                    let mut st = rx_state_ref.lock().unwrap();
                    push_discrete_log_entry(
                        &mut q,
                        &mut st,
                        dir,
                        text,
                        Arc::from(&[][..]),
                        now_ms_u64(),
                        None,
                    );
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                    rx_dirty_ref.store(true, Ordering::Release);
                };
                match ev {
                    NetworkSessionEvent::Status {
                        connected,
                        peer_count,
                        message,
                    } => {
                        let my_id = own_sid_cb.load(Ordering::Acquire);
                        let is_current = my_id == 0
                            || net_sid_ref
                                .lock()
                                .unwrap()
                                .map(|id| id == my_id)
                                .unwrap_or(false);
                        if is_current {
                            connecting_flag_cb.store(false, Ordering::Release);
                            connected_flag.store(connected, Ordering::Release);
                            peer_count_ref.store(peer_count, Ordering::Release);
                            if !connected {
                                *net_sid_ref.lock().unwrap() = None;
                            }
                        }
                        push_sys("SYS", message);
                    }
                    NetworkSessionEvent::Error(e) => {
                        push_sys("ERR", e);
                    }
                    NetworkSessionEvent::Rx {
                        peer,
                        raw,
                        timestamp_ms,
                        ..
                    } => {
                        rx_bytes_ref.fetch_add(raw.len(), Ordering::Relaxed);
                        let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                        let mode = RxFramingMode::from_u8(rx_framing_ref.load(Ordering::Relaxed));
                        tty_ref
                            .lock()
                            .unwrap()
                            .feed_bytes_with_encoding(&raw, enc);

                        let peer_label = if is_udp_or_srv { peer.as_deref() } else { None };
                        let completed = {
                            let mut q = logs_ref.lock().unwrap();
                            let mut st = rx_state_ref.lock().unwrap();
                            ingest_rx_bytes(
                                &mut q,
                                &mut st,
                                mode,
                                enc,
                                &raw,
                                timestamp_ms,
                                &last_rx_ts_ref,
                                peer_label,
                            )
                        };
                        log_seq_ref.fetch_add(1, Ordering::Relaxed);

                        if !completed.is_empty() {
                            let replies = Self::record_completed_lines_and_triggers(
                                &completed,
                                &logs_ref,
                                &rx_state_ref,
                                &auto_logger_ref,
                                &trig1_ref,
                                &trig2_ref,
                                &custom_trigs_ref,
                                &log_seq_ref,
                            );
                            if !replies.is_empty() {
                                let sid_opt = *net_sid_ref.lock().unwrap();
                                if let Some(sid) = sid_opt {
                                    for (lbl, bytes) in replies {
                                        let send_ok = if let Some(ref p) = peer {
                                            net_svc_cb
                                                .send_to_peer(sid, Some(p.clone()), bytes.clone())
                                                .is_ok()
                                        } else {
                                            net_svc_cb.send(sid, bytes.clone()).is_ok()
                                        };
                                        if send_ok {
                                            let ts_now = now_ms_u64();
                                            tx_bytes_ref
                                                .fetch_add(bytes.len(), Ordering::Relaxed);
                                            {
                                                let mut q = logs_ref.lock().unwrap();
                                                let mut st = rx_state_ref.lock().unwrap();
                                                push_discrete_log_entry(
                                                    &mut q,
                                                    &mut st,
                                                    "TX",
                                                    format!("{}  [触发自动回复]", lbl),
                                                    Arc::from(bytes.into_boxed_slice()),
                                                    ts_now,
                                                    None,
                                                );
                                            }
                                            let mut lg = auto_logger_ref.lock().unwrap();
                                            if lg.is_active() {
                                                lg.write_entry(
                                                    &format_hms_ms(ts_now),
                                                    "TX",
                                                    &lbl,
                                                );
                                            }
                                            log_seq_ref.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                        }
                        rx_dirty_ref.store(true, Ordering::Release);
                    }
                }
            }),
        );
        match res {
            Ok(sid) => {
                own_sid.store(sid, Ordering::Release);
                *self.net_session_id.lock().unwrap() = Some(sid);
            }
            Err(e) => {
                connecting_flag.store(false, Ordering::Release);
                self.status_msg = Some(e.clone());
                self.push_sys_log(format!("启动失败: {}", e));
                self.backend.notify_error(e);
            }
        }
        cx.notify();
    }

    pub(crate) fn dispatch_trigger_replies_active_session(
        &mut self,
        replies: Vec<(String, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        if replies.is_empty() || !self.is_connected.load(Ordering::Acquire) {
            return;
        }
        for (_, bytes) in replies {
            let hex = format_hex_bytes(&bytes);
            self.send_payload_explicit(
                &hex,
                TxFormat::Hex,
                TxEol::None,
                ChecksumAlgo::None,
                false,
                cx,
            );
        }
    }
}
