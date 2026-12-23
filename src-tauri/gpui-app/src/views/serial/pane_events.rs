use super::pane::SerialSessionPane;
use super::store::{
    close_open_rx_line, evaluate_triggers_on_lines, ingest_rx_bytes, push_discrete_log_entry,
    LogEntry, RxStreamState,
};
use super::types::{
    format_hms_ms, format_proto_value, framing_items_for_databits, now_ms_u64,
    parse_checksum_algo, parse_custom_baud, parse_dynamic_framing, CustomTriggerRule,
    FileSendMode, RxFramingMode, SessionTransport, BAUD_PRESETS, MINI_WAVE_COLORS,
    MINI_WAVE_POINTS, REPEAT_LABELS,
};
use crate::views::ansi::{TextEncoding, TtyScreenBuffer};
use gpui::{prelude::*, rgb, Context, Hsla, Window};
use gpui_component::{
    input::{InputEvent, InputState},
    select::SelectEvent,
    IndexPath,
};
use hil_desktop_core::{
    checksum::parse_hex_bytes,
    serial::{normalize_port_key, PortInfo, SerialFraming},
    AutoLogger, BackendEvent, DesktopBackend, SerialDataBits, SerialFlowControl, TxEol,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

impl SerialSessionPane {
    pub(crate) fn build_port_select_items(
        ports: &[PortInfo],
        backend: &DesktopBackend,
        my_owner: &str,
    ) -> Vec<String> {
        if ports.is_empty() {
            return vec!["无可用串口".into()];
        }
        ports
            .iter()
            .map(|p| {
                if let Some(owner) = backend.serial.port_owner(&p.port_name) {
                    if owner != my_owner {
                        return format!("[已由 {} 占用] {}", owner, p.display_label());
                    }
                }
                p.display_label()
            })
            .collect()
    }

    pub(crate) fn effective_baud_rate(&self, cx: &Context<Self>) -> u32 {
        if self.baud_custom_mode {
            parse_custom_baud(&self.custom_baud_input.read(cx).value())
                .unwrap_or(self.custom_baud_value.max(300))
        } else {
            BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subscribe_backend_events(
        tab_id: usize,
        backend: &DesktopBackend,
        is_connected: &Arc<AtomicBool>,
        transport_atomic: &Arc<AtomicU8>,
        active_port_filter: &Arc<Mutex<Option<String>>>,
        leased_serial_port: &Arc<Mutex<Option<String>>>,
        reconnect_target_port: &Arc<Mutex<Option<String>>>,
        reconnect_pending: &Arc<AtomicBool>,
        rx_bytes: &Arc<AtomicUsize>,
        tx_bytes: &Arc<AtomicUsize>,
        rx_dirty: &Arc<AtomicBool>,
        log_seq: &Arc<AtomicUsize>,
        last_rx_ts: &Arc<AtomicU64>,
        text_encoding: &Arc<AtomicU8>,
        rx_framing_mode: &Arc<AtomicU8>,
        rx_stream_state: &Arc<Mutex<RxStreamState>>,
        logs: &Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
        tty_buffer: &Arc<Mutex<TtyScreenBuffer>>,
        auto_logger: &Arc<Mutex<AutoLogger>>,
        trigger_1_enabled: &Arc<AtomicBool>,
        trigger_2_enabled: &Arc<AtomicBool>,
        custom_triggers: &Arc<Mutex<Vec<CustomTriggerRule>>>,
        mini_wave: &Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>>,
    ) -> u64 {
        let conn_ref = Arc::clone(is_connected);
        let trans_ref = Arc::clone(transport_atomic);
        let port_filter_ref = Arc::clone(active_port_filter);
        let leased_ref = Arc::clone(leased_serial_port);
        let reconn_port_ref = Arc::clone(reconnect_target_port);
        let reconn_ref = Arc::clone(reconnect_pending);
        let rx_bytes_ref = Arc::clone(rx_bytes);
        let tx_bytes_ref = Arc::clone(tx_bytes);
        let rx_dirty_ref = Arc::clone(rx_dirty);
        let log_seq_ref = Arc::clone(log_seq);
        let last_rx_ts_ref = Arc::clone(last_rx_ts);
        let text_enc_ref = Arc::clone(text_encoding);
        let rx_framing_ref = Arc::clone(rx_framing_mode);
        let rx_state_ref = Arc::clone(rx_stream_state);
        let logs_ref = Arc::clone(logs);
        let tty_ref = Arc::clone(tty_buffer);
        let auto_logger_ref = Arc::clone(auto_logger);
        let trig1_ref = Arc::clone(trigger_1_enabled);
        let trig2_ref = Arc::clone(trigger_2_enabled);
        let custom_trigs_ref = Arc::clone(custom_triggers);
        let mini_wave_ref = Arc::clone(mini_wave);
        let backend_trig = backend.clone();
        let sim_port_tag = format!("SIM{}", tab_id);

        backend.events.subscribe(move |ev| match ev {
            BackendEvent::WaveformPoints(wp) => {
                let target_port = port_filter_ref.lock().unwrap().clone();
                let is_conn = conn_ref.load(Ordering::Acquire);
                let matches_wave = wp.port == sim_port_tag
                    || (is_conn
                        && target_port
                            .as_deref()
                            .map(|tp| normalize_port_key(tp) == normalize_port_key(&wp.port))
                            .unwrap_or(false));
                if !matches_wave {
                    return;
                }
                let mut mw = mini_wave_ref.lock().unwrap();
                for pt in &wp.points {
                    if let Some((_, _, q)) = mw.iter_mut().find(|(n, _, _)| n == &pt.channel) {
                        if q.len() >= MINI_WAVE_POINTS {
                            q.pop_front();
                        }
                        q.push_back(pt.value);
                    } else if mw.len() < 4 {
                        let col: Hsla =
                            rgb(MINI_WAVE_COLORS[mw.len() % MINI_WAVE_COLORS.len()]).into();
                        let mut q = VecDeque::with_capacity(MINI_WAVE_POINTS);
                        q.push_back(pt.value);
                        mw.push((pt.channel.clone(), col, q));
                    }
                }
                rx_dirty_ref.store(true, Ordering::Release);
            }
            BackendEvent::SerialDisconnected { port, reason } => {
                if trans_ref.load(Ordering::Acquire) != SessionTransport::Serial as u8 {
                    return;
                }
                let target_port = port_filter_ref.lock().unwrap().clone();
                let matches = target_port
                    .as_deref()
                    .map(|tp| normalize_port_key(tp) == normalize_port_key(&port))
                    .unwrap_or(false);
                if matches {
                    conn_ref.store(false, Ordering::Release);
                    *leased_ref.lock().unwrap() = None;
                    let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                    let flushed = {
                        let mut q = logs_ref.lock().unwrap();
                        let mut st = rx_state_ref.lock().unwrap();
                        let done = close_open_rx_line(&mut q, &mut st, enc);
                        if reason.contains("被 ") && reason.contains(" 接管") {
                            push_discrete_log_entry(
                                &mut q,
                                &mut st,
                                "SYS",
                                format!("串口 {} {}", port, reason),
                                Arc::from(&[][..]),
                                now_ms_u64(),
                                None,
                            );
                        }
                        done
                    };
                    if let Some((line_text, line_ts)) = flushed {
                        let mut logger = auto_logger_ref.lock().unwrap();
                        if logger.is_active() {
                            logger.write_entry(&format_hms_ms(line_ts), "RX", line_text.trim_end());
                        }
                    }
                    let intentional = reason.contains("用户主动断开") || reason.contains("接管");
                    if intentional {
                        *port_filter_ref.lock().unwrap() = None;
                        reconn_ref.store(false, Ordering::Release);
                    } else {
                        *reconn_port_ref.lock().unwrap() = Some(port.clone());
                        reconn_ref.store(true, Ordering::Release);
                    }
                    log_seq_ref.fetch_add(1, Ordering::Relaxed);
                    rx_dirty_ref.store(true, Ordering::Release);
                }
            }
            BackendEvent::SerialTx(tx) => {
                if !conn_ref.load(Ordering::Acquire)
                    || trans_ref.load(Ordering::Acquire) != SessionTransport::Serial as u8
                {
                    return;
                }
                let target_port = port_filter_ref.lock().unwrap().clone();
                let matches_port = target_port
                    .as_deref()
                    .map(|tp| normalize_port_key(tp) == normalize_port_key(tx.port.as_ref()))
                    .unwrap_or(false);
                if !matches_port {
                    return;
                }
                let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                tx_bytes_ref.fetch_add(tx.data.len(), Ordering::Relaxed);
                let decoded = enc.decode_bytes(&tx.data);
                let label = if tx.source.eq_ignore_ascii_case("mcp") {
                    format!("[MCP] {}", decoded.trim_end_matches(&['\r', '\n'][..]))
                } else {
                    decoded.trim_end_matches(&['\r', '\n'][..]).to_string()
                };
                {
                    let mut q = logs_ref.lock().unwrap();
                    let mut st = rx_state_ref.lock().unwrap();
                    push_discrete_log_entry(
                        &mut q,
                        &mut st,
                        "TX",
                        label.clone(),
                        tx.data.clone(),
                        tx.timestamp_ms,
                        None,
                    );
                }
                {
                    let mut logger = auto_logger_ref.lock().unwrap();
                    if logger.is_active() {
                        logger.write_entry(&format_hms_ms(tx.timestamp_ms), "TX", &label);
                    }
                }
                log_seq_ref.fetch_add(1, Ordering::Relaxed);
                rx_dirty_ref.store(true, Ordering::Release);
            }
            BackendEvent::SerialRx(rx) => {
                if !conn_ref.load(Ordering::Acquire)
                    || trans_ref.load(Ordering::Acquire) != SessionTransport::Serial as u8
                {
                    return;
                }
                let target_port = port_filter_ref.lock().unwrap().clone();
                let matches_port = target_port
                    .as_deref()
                    .map(|tp| normalize_port_key(tp) == normalize_port_key(rx.port.as_ref()))
                    .unwrap_or(false);
                if !matches_port {
                    return;
                }

                let enc = TextEncoding::from_u8(text_enc_ref.load(Ordering::Relaxed));
                let mode = RxFramingMode::from_u8(rx_framing_ref.load(Ordering::Relaxed));
                rx_bytes_ref.fetch_add(rx.data.len(), Ordering::Relaxed);
                tty_ref
                    .lock()
                    .unwrap()
                    .feed_bytes_with_encoding(&rx.data, enc);

                let completed = {
                    let mut q = logs_ref.lock().unwrap();
                    let mut st = rx_state_ref.lock().unwrap();
                    ingest_rx_bytes(
                        &mut q,
                        &mut st,
                        mode,
                        enc,
                        &rx.data,
                        rx.timestamp_ms,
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
                    if !replies.is_empty() {
                        if let Some(port_to_send) = target_port {
                            let ser = backend_trig.serial.clone();
                            let logs_tx = Arc::clone(&logs_ref);
                            let st_tx = Arc::clone(&rx_state_ref);
                            let logger_tx = Arc::clone(&auto_logger_ref);
                            let tx_cnt = Arc::clone(&tx_bytes_ref);
                            let seq_tx = Arc::clone(&log_seq_ref);
                            let dirty_tx = Arc::clone(&rx_dirty_ref);
                            std::thread::spawn(move || {
                                for (lbl, bytes) in replies {
                                    if ser.send(&port_to_send, &bytes).is_ok() {
                                        let ts_now = now_ms_u64();
                                        tx_cnt.fetch_add(bytes.len(), Ordering::Relaxed);
                                        {
                                            let mut q = logs_tx.lock().unwrap();
                                            let mut st = st_tx.lock().unwrap();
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
                                        let mut lg = logger_tx.lock().unwrap();
                                        if lg.is_active() {
                                            lg.write_entry(&format_hms_ms(ts_now), "TX", &lbl);
                                        }
                                        seq_tx.fetch_add(1, Ordering::Relaxed);
                                        dirty_tx.store(true, Ordering::Release);
                                    }
                                }
                            });
                        }
                    }
                }
                rx_dirty_ref.store(true, Ordering::Release);
            }
            _ => {}
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_completed_lines_and_triggers(
        completed: &[(String, u64)],
        logs_ref: &Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
        rx_state_ref: &Arc<Mutex<RxStreamState>>,
        auto_logger_ref: &Arc<Mutex<AutoLogger>>,
        trig1_ref: &Arc<AtomicBool>,
        trig2_ref: &Arc<AtomicBool>,
        custom_trigs_ref: &Arc<Mutex<Vec<CustomTriggerRule>>>,
        log_seq_ref: &Arc<AtomicUsize>,
    ) -> Vec<(String, Vec<u8>)> {
        {
            let mut logger = auto_logger_ref.lock().unwrap();
            if logger.is_active() {
                for (line_text, line_ts) in completed {
                    logger.write_entry(&format_hms_ms(*line_ts), "RX", line_text.trim_end());
                }
            }
        }
        let rules_snap = custom_trigs_ref.lock().unwrap().clone();
        let (alerts, replies) = evaluate_triggers_on_lines(
            completed,
            trig1_ref.load(Ordering::Relaxed),
            trig2_ref.load(Ordering::Relaxed),
            &rules_snap,
        );
        if !alerts.is_empty() {
            let mut q = logs_ref.lock().unwrap();
            let mut st = rx_state_ref.lock().unwrap();
            for (dir, msg, ts) in alerts {
                push_discrete_log_entry(&mut q, &mut st, dir, msg, Arc::from(&[][..]), ts, None);
            }
            log_seq_ref.fetch_add(1, Ordering::Relaxed);
        }
        replies
    }

    pub(crate) fn rebuild_proto_field_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.proto_field_inputs.clear();
        self.proto_input_subs.clear();
        for (idx, fld) in self.proto_fields.iter().enumerate() {
            let initial_txt = format_proto_value(fld.value, fld.kind);
            let inp = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(&initial_txt)
                    .placeholder("数值")
            });
            let sub = cx.subscribe_in(
                &inp,
                window,
                move |this, input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let raw = input.read(cx).value().trim().to_string();
                        if let Ok(parsed) = raw.parse::<f64>() {
                            if parsed.is_finite() {
                                if let Some(f) = this.proto_fields.get_mut(idx) {
                                    f.value = parsed;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }
                            }
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        if this.proto_auto_send {
                            this.send_protocol_frame(cx);
                        }
                    }
                    _ => {}
                },
            );
            self.proto_field_inputs.push(inp);
            self.proto_input_subs.push(sub);
        }
    }

    pub(crate) fn install_ui_subscriptions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd_sub = cx.subscribe_in(
            &self.cmd_input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let val = input.read(cx).value().to_string();
                    if !val.trim().is_empty() {
                        this.send_payload(&val, cx);
                        if !this.keep_input {
                            input.update(cx, |st, cx| st.set_value("", window, cx));
                        }
                    }
                }
            },
        );
        let port_sub = cx.subscribe_in(
            &self.port_select,
            window,
            |this, sel, ev: &SelectEvent<Vec<String>>, _, cx| {
                let SelectEvent::Confirm(_) = ev;
                let idx_opt = sel.read(cx).selected_index(cx).map(|ip| ip.row);
                if let Some(pos) = idx_opt.filter(|&p| p < this.ports.len()) {
                    if pos != this.selected_port_idx {
                        this.disconnect_if_open();
                        this.selected_port_idx = pos;
                        this.busy_takeover_prompt = None;
                        cx.notify();
                    }
                }
            },
        );
        let baud_sub = cx.subscribe_in(
            &self.baud_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if chosen == "自定义..." {
                        this.baud_custom_mode = true;
                        this.custom_baud_input
                            .update(cx, |inp, cx| inp.focus(window, cx));
                    } else if let Some(pos) =
                        BAUD_PRESETS.iter().position(|(lbl, _)| *lbl == chosen.as_str())
                    {
                        this.baud_custom_mode = false;
                        this.baud_idx = pos;
                        this.persist_serial_prefs(cx);
                        this.apply_live_reconfigure_if_connected(cx);
                    }
                    cx.notify();
                }
            },
        );
        let custom_baud_sub = cx.subscribe_in(
            &self.custom_baud_input,
            window,
            |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let val_str = inp.read(cx).value().to_string();
                    if let Some(b) = parse_custom_baud(&val_str) {
                        if this.custom_baud_value != b || matches!(ev, InputEvent::PressEnter { .. })
                        {
                            this.custom_baud_value = b;
                            this.persist_serial_prefs(cx);
                            if matches!(ev, InputEvent::PressEnter { .. }) {
                                this.backend
                                    .notify_info(format!("自定义波特率已设为 {} bps", b));
                            }
                            this.apply_live_reconfigure_if_connected(cx);
                        }
                    } else if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.backend
                            .notify_warn("无效波特率 (支持 300..12000000 或 1M/1.5M/2M/4M/8M)");
                    }
                    cx.notify();
                }
            },
        );
        let framing_sub = cx.subscribe_in(
            &self.framing_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.framing = parse_dynamic_framing(chosen);
                    this.persist_serial_prefs(cx);
                    this.apply_live_reconfigure_if_connected(cx);
                    cx.notify();
                }
            },
        );
        let data_bits_sub = cx.subscribe_in(
            &self.data_bits_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.data_bits = match chosen.as_str() {
                        "7 bit" => SerialDataBits::Seven,
                        "6 bit" => SerialDataBits::Six,
                        "5 bit" => SerialDataBits::Five,
                        _ => SerialDataBits::Eight,
                    };
                    let items = framing_items_for_databits(this.data_bits);
                    let f_row = match this.framing {
                        SerialFraming::N81 => 0,
                        SerialFraming::E81 => 1,
                        SerialFraming::O81 => 2,
                        SerialFraming::N82 => 3,
                    };
                    this.framing_select.update(cx, |s, cx| {
                        s.set_items(items, window, cx);
                        s.set_selected_index(Some(IndexPath::default().row(f_row)), window, cx);
                    });
                    this.persist_serial_prefs(cx);
                    this.apply_live_reconfigure_if_connected(cx);
                    cx.notify();
                }
            },
        );
        let flow_sub = cx.subscribe_in(
            &self.flow_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.flow_control = SerialFlowControl::from_label(chosen);
                    this.persist_serial_prefs(cx);
                    this.apply_live_reconfigure_if_connected(cx);
                    cx.notify();
                }
            },
        );
        let eol_sub = cx.subscribe_in(
            &self.eol_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.tx_eol = TxEol::from_label(chosen);
                    cx.notify();
                }
            },
        );
        let rx_framing_sub = cx.subscribe_in(
            &self.rx_framing_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    let mode = RxFramingMode::from_label(chosen);
                    this.rx_framing_mode.store(mode as u8, Ordering::Relaxed);
                    cx.notify();
                }
            },
        );
        let crc_sub = cx.subscribe_in(
            &self.crc_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.checksum_algo = parse_checksum_algo(chosen);
                    cx.notify();
                }
            },
        );
        let repeat_sub = cx.subscribe_in(
            &self.repeat_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = REPEAT_LABELS.iter().position(|l| *l == chosen.as_str()) {
                        this.repeat_interval_idx = pos;
                        this.last_repeat_instant = std::time::Instant::now();
                        cx.notify();
                    }
                }
            },
        );
        let file_send_sub = cx.subscribe_in(
            &self.file_send_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.file_send_mode = match chosen.as_str() {
                        s if s == FileSendMode::XmodemCrc.label() => FileSendMode::XmodemCrc,
                        s if s == FileSendMode::Ymodem1k.label() => FileSendMode::Ymodem1k,
                        _ => FileSendMode::RawPaced,
                    };
                    cx.notify();
                }
            },
        );
        let ing_chip_sub = cx.subscribe_in(
            &self.ing_chip_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.ing_chip_idx = match chosen.as_str() {
                        "ING916" => 1,
                        "ING20" => 2,
                        _ => 0,
                    };
                    cx.notify();
                }
            },
        );
        let hdr_sub = cx.subscribe_in(
            &self.proto_header_input,
            window,
            |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let raw = inp.read(cx).value().trim().to_string();
                    if raw.is_empty() || parse_hex_bytes(&raw).is_ok() {
                        this.proto_header = raw;
                        this.sync_custom_protocol_rx_schema();
                        this.persist_serial_prefs(cx);
                        cx.notify();
                    }
                }
            },
        );
        let tail_sub = cx.subscribe_in(
            &self.proto_tail_input,
            window,
            |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let raw = inp.read(cx).value().trim().to_string();
                    if raw.is_empty() || parse_hex_bytes(&raw).is_ok() {
                        this.proto_tail = raw;
                        this.sync_custom_protocol_rx_schema();
                        this.persist_serial_prefs(cx);
                        cx.notify();
                    }
                }
            },
        );
        self._subscriptions = vec![
            cmd_sub,
            port_sub,
            baud_sub,
            custom_baud_sub,
            framing_sub,
            data_bits_sub,
            flow_sub,
            rx_framing_sub,
            eol_sub,
            crc_sub,
            repeat_sub,
            file_send_sub,
            ing_chip_sub,
            hdr_sub,
            tail_sub,
        ];
    }
}
