use super::pane::SerialSessionPane;
use super::store::flush_expired_rx_line;
use super::types::{
    compile_highlight_rules, format_framing_label, now_ms_u64, parse_checksum_algo,
    parse_custom_baud, CommandPresetItem, ControlWidget, CustomTriggerRule, RightDrawer,
    RxFramingMode, SessionTransport, BAUD_PRESETS, REPEAT_INTERVALS_MS,
};
use crate::i18n::Locale;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use crate::views::ansi::TextEncoding;
use gpui::{
    div, prelude::*, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::parse_hex_bytes,
    serial::{
        normalize_port_key, CustomProtoField, CustomProtoFieldKind, CustomProtocolRxSchema,
    },
    AppConfig, PersistedCommandGroup, PersistedProtoField, PersistedTriggerRule,
    SerialOpenOptions,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl SerialSessionPane {
    pub(crate) fn spawn_background_tick_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
                let keep = this
                    .update(cx, |view, cx| {
                        let mut need_notify = view.rx_dirty.swap(false, Ordering::AcqRel);

                        let mode =
                            RxFramingMode::from_u8(view.rx_framing_mode.load(Ordering::Relaxed));
                        if mode == RxFramingMode::ByTimeout30ms {
                            let enc =
                                TextEncoding::from_u8(view.text_encoding.load(Ordering::Relaxed));
                            let now = now_ms_u64();
                            let sealed = {
                                let mut q = view.logs.lock().unwrap();
                                let mut st = view.rx_stream_state.lock().unwrap();
                                flush_expired_rx_line(&mut q, &mut st, mode, enc, now)
                            };
                            if let Some(done) = sealed {
                                view.log_seq.fetch_add(1, Ordering::Relaxed);
                                let replies = Self::record_completed_lines_and_triggers(
                                    &[done],
                                    &view.logs,
                                    &view.rx_stream_state,
                                    &view.auto_logger,
                                    &view.trigger_1_enabled,
                                    &view.trigger_2_enabled,
                                    &view.custom_triggers,
                                    &view.log_seq,
                                );
                                view.dispatch_trigger_replies_active_session(replies, cx);
                                need_notify = true;
                            }
                        }

                        let logger_err = view
                            .auto_logger
                            .lock()
                            .unwrap()
                            .last_error()
                            .map(|s| s.to_string());
                        if let Some(err_str) = logger_err {
                            if view.last_reported_log_err.as_deref() != Some(err_str.as_str()) {
                                view.last_reported_log_err = Some(err_str.clone());
                                view.status_msg = Some(err_str.clone());
                                view.backend.notify_error(err_str);
                                need_notify = true;
                            }
                        }

                        if let Ok(rg) = view.last_rate_check.lock() {
                            if rg.0.elapsed() >= Duration::from_millis(1000)
                                && (rg.3 > 0.0 || rg.4 > 0.0)
                            {
                                need_notify = true;
                            }
                        }

                        if view.file_transfer_cancel.is_some() {
                            let latest_prog = view.file_transfer_progress.lock().unwrap().clone();
                            if latest_prog.is_some() && latest_prog != view.file_transfer_status {
                                view.file_transfer_status = latest_prog;
                                need_notify = true;
                            }
                        }

                        if view.repeat_enabled {
                            if !view.is_connected.load(Ordering::Acquire) {
                                view.repeat_enabled = false;
                                view.push_sys_log("连接已断开，已自动停止定时循环发送");
                                need_notify = true;
                            } else {
                                let interval_ms = REPEAT_INTERVALS_MS
                                    [view.repeat_interval_idx % REPEAT_INTERVALS_MS.len()];
                                if view.last_repeat_instant.elapsed()
                                    >= Duration::from_millis(interval_ms)
                                {
                                    view.last_repeat_instant = Instant::now();
                                    let payload = view.cmd_input.read(cx).value().to_string();
                                    if !payload.trim().is_empty() {
                                        view.repeat_sent_count += 1;
                                        view.send_payload_explicit(
                                            &payload,
                                            view.tx_format,
                                            view.tx_eol,
                                            view.checksum_algo,
                                            false,
                                            cx,
                                        );
                                        need_notify = false;
                                    }
                                }
                            }
                        }

                        if view.auto_reconnect
                            && view.transport == SessionTransport::Serial
                            && !view.is_connected.load(Ordering::Acquire)
                            && view.reconnect_pending.load(Ordering::Acquire)
                            && !view.reconnecting_in_flight.load(Ordering::Acquire)
                        {
                            let due = view
                                .last_reconnect_attempt
                                .map(|t| t.elapsed() >= Duration::from_millis(1200))
                                .unwrap_or(true);
                            if due {
                                view.last_reconnect_attempt = Some(Instant::now());
                                view.attempt_serial_auto_reconnect(cx);
                            }
                        }

                        if need_notify && !view.paused {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn persist_serial_prefs(&self, cx: &Context<Self>) {
        if cfg!(test) {
            return;
        }
        let baud = self.effective_baud_rate(cx);
        let framing = format_framing_label(self.data_bits, self.framing);
        let data_bits = self.data_bits.as_u8();
        let flow = self.flow_control.label().to_string();
        let history = self.cmd_history.clone();
        let clear_on_open = self.clear_on_open;
        let force_dark = self.force_dark_terminal;
        let ansi_color = self.ansi_color_enabled;
        let rx_color_hex = self.rx_text_color_hex;
        let show_tx = self.show_tx_data;
        let shell_mode = !self.keep_input;
        let rx_decode = self.proto_rx_decode;
        let include_hdr_crc = self.proto_include_header_crc;
        let proto_hdr = self.proto_header.clone();
        let proto_tail = self.proto_tail.clone();
        let proto_ck = self.proto_checksum.label().to_string();
        let proto_fields: Vec<PersistedProtoField> = self
            .proto_fields
            .iter()
            .map(|f| PersistedProtoField {
                name: f.name.clone(),
                kind: f.kind.config_key().into(),
                value: f.value,
            })
            .collect();
        let show_mini_wave = self.show_mini_wave;
        let drawer_str = self.drawer.as_config_str().to_string();
        let drawer_width = self.drawer_width_px;
        let presets: Vec<PersistedCommandGroup> = vec![PersistedCommandGroup {
            name: "Default".into(),
            items: self.custom_presets.iter().map(|it| it.to_persisted()).collect(),
        }];
        let triggers_persisted: Vec<PersistedTriggerRule> = self
            .custom_triggers
            .lock()
            .unwrap()
            .iter()
            .map(|t| PersistedTriggerRule {
                keyword: t.keyword.clone(),
                reply: t.reply.clone(),
                sound_beep: false,
                enabled: t.enabled,
            })
            .collect();
        let widgets_persisted = self
            .control_widgets
            .iter()
            .enumerate()
            .map(|(i, w)| w.to_persisted((i + 1) as u64))
            .collect();

        self.backend.config.update(move |cfg| {
            cfg.serial_default_baud = baud;
            cfg.serial_default_framing = framing;
            cfg.serial_default_data_bits = data_bits;
            cfg.serial_default_flow_control = flow;
            cfg.serial_clear_on_open = clear_on_open;
            cfg.force_dark_terminal = force_dark;
            cfg.serial_ansi_color = ansi_color;
            cfg.serial_rx_color_hex = rx_color_hex;
            cfg.serial_show_tx = show_tx;
            cfg.serial_shell_send_mode = shell_mode;
            cfg.custom_protocol_rx_decode = rx_decode;
            cfg.custom_protocol_include_header_crc = include_hdr_crc;
            cfg.custom_protocol_header = proto_hdr;
            cfg.custom_protocol_tail = proto_tail;
            cfg.custom_protocol_checksum = proto_ck;
            cfg.custom_protocol_fields = proto_fields;
            cfg.serial_show_mini_wave = show_mini_wave;
            cfg.serial_drawer = drawer_str;
            cfg.serial_drawer_width = drawer_width;
            cfg.cmd_history = history;
            cfg.command_groups = presets;
            cfg.custom_triggers = triggers_persisted;
            cfg.custom_widgets = widgets_persisted;
        });
    }

    pub fn reload_from_config(&mut self, app_cfg: &AppConfig, cx: &mut Context<Self>) {
        self.clear_on_open = app_cfg.serial_clear_on_open;
        self.force_dark_terminal = app_cfg.force_dark_terminal;
        self.ansi_color_enabled = app_cfg.serial_ansi_color;
        self.rx_text_color_hex = app_cfg.serial_rx_color_hex;
        self.show_tx_data = app_cfg.serial_show_tx;
        self.keep_input = !app_cfg.serial_shell_send_mode;
        self.proto_rx_decode = app_cfg.custom_protocol_rx_decode;
        self.proto_include_header_crc = app_cfg.custom_protocol_include_header_crc;
        self.proto_header = app_cfg.custom_protocol_header.clone();
        self.proto_tail = app_cfg.custom_protocol_tail.clone();
        self.proto_checksum = parse_checksum_algo(&app_cfg.custom_protocol_checksum);
        if !app_cfg.custom_protocol_fields.is_empty() {
            self.proto_fields = app_cfg
                .custom_protocol_fields
                .iter()
                .map(|f| CustomProtoField {
                    name: f.name.clone(),
                    kind: CustomProtoFieldKind::from_config_key(&f.kind),
                    value: f.value,
                })
                .collect();
        }
        self.compiled_highlights = compile_highlight_rules(&app_cfg.highlight_rules);
        self.cmd_history = app_cfg.cmd_history.clone();
        if let Some(grp) = app_cfg.command_groups.first().filter(|g| !g.items.is_empty()) {
            self.custom_presets = grp.items.iter().map(CommandPresetItem::from_persisted).collect();
        }
        if !app_cfg.custom_widgets.is_empty() {
            self.control_widgets = app_cfg
                .custom_widgets
                .iter()
                .map(ControlWidget::from_persisted)
                .collect();
            *self.slider_bounds.lock().unwrap() = vec![None; self.control_widgets.len()];
        }
        if !app_cfg.custom_triggers.is_empty() {
            *self.custom_triggers.lock().unwrap() = app_cfg
                .custom_triggers
                .iter()
                .map(|t| CustomTriggerRule {
                    keyword: t.keyword.clone(),
                    reply: t.reply.clone(),
                    enabled: t.enabled,
                })
                .collect();
        }
        self.sync_custom_protocol_rx_schema();
        cx.notify();
    }

    pub fn sync_custom_protocol_rx_schema(&self) {
        let header = parse_hex_bytes(&self.proto_header).unwrap_or_default();
        let tail = parse_hex_bytes(&self.proto_tail).unwrap_or_default();
        let schema_opt = if header.is_empty() || self.proto_fields.is_empty() {
            None
        } else {
            Some(CustomProtocolRxSchema {
                // `enabled` controls whether `Auto` mode extracts frames automatically;
                // explicitly selecting `Custom Binary` in Waveform Plotter sets `force = true`
                // and can immediately unpack this schema across Serial, RTT, TCP, and UDP!
                enabled: self.proto_rx_decode,
                header,
                fields: self
                    .proto_fields
                    .iter()
                    .map(|f| (f.name.clone(), f.kind))
                    .collect(),
                checksum: self.proto_checksum,
                tail,
            })
        };

        // Sync global schema so Waveform Plotter `Custom Binary` works for Serial, RTT, TCP & UDP
        self.backend
            .telemetry
            .set_global_custom_schema(schema_opt.clone());
        self.backend
            .telemetry
            .set_global_include_header_crc(self.proto_include_header_crc);

        let source_opt = self
            .active_port_filter
            .lock()
            .unwrap()
            .clone()
            .or_else(|| self.leased_serial_port.lock().unwrap().clone())
            .or_else(|| self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone()));
        if let Some(source_name) = source_opt {
            self.backend.telemetry.set_source_custom_schema(
                &source_name,
                schema_opt,
                self.proto_include_header_crc,
            );
        }
    }

    pub fn focus_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn tab_label(&self, cx: &gpui::App) -> String {
        match self.transport {
            SessionTransport::Serial => {
                if let Some(p) = self.ports.get(self.selected_port_idx) {
                    let baud = if self.baud_custom_mode {
                        parse_custom_baud(&self.custom_baud_input.read(cx).value())
                            .unwrap_or(self.custom_baud_value)
                    } else {
                        BAUD_PRESETS[self.baud_idx % BAUD_PRESETS.len()].1
                    };
                    format!("{} @ {}", p.port_name, baud)
                } else {
                    format!("会话 #{} (未选串口)", self.tab_id)
                }
            }
            SessionTransport::TcpClient => format!("TCP #{}", self.tab_id),
            SessionTransport::TcpServer => format!("TCP-S #{}", self.tab_id),
            SessionTransport::Udp => format!("UDP #{}", self.tab_id),
            SessionTransport::Rtt => format!("RTT #{}", self.tab_id),
        }
    }

    fn attempt_serial_auto_reconnect(&mut self, cx: &mut Context<Self>) {
        let target_port = self.reconnect_target_port.lock().unwrap().clone();
        let Some(tp) = target_port else {
            return;
        };
        self.reconnecting_in_flight.store(true, Ordering::Release);
        let serial = self.backend.serial.clone();
        let inflight = Arc::clone(&self.reconnecting_in_flight);
        let baud = self.effective_baud_rate(cx);
        let data_bits = self.data_bits;
        let framing = self.framing;
        let flow_control = self.flow_control;
        let owner_tag = self.owner_tag.clone();

        cx.spawn(async move |pane, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let refreshed = serial.list_ports();
                    if let Some(pos) = refreshed
                        .iter()
                        .position(|p| normalize_port_key(&p.port_name) == normalize_port_key(&tp))
                    {
                        let opts = SerialOpenOptions {
                            baud_rate: baud,
                            data_bits,
                            framing,
                            flow_control,
                            is_daplink: refreshed[pos].is_daplink,
                        };
                        let open_res = serial.open_with_owner(&tp, opts, owner_tag);
                        Some((refreshed, pos, tp, open_res))
                    } else {
                        None
                    }
                })
                .await;
            inflight.store(false, Ordering::Release);
            if let Some((refreshed, pos, tp, open_res)) = res {
                let _ = pane.update(cx, |v, cx| {
                    if v.transport != SessionTransport::Serial {
                        if open_res.is_ok() {
                            let _ = v.backend.serial.close_for_owner(&tp, &v.owner_tag);
                        }
                        return;
                    }
                    v.ports = refreshed;
                    v.selected_port_idx = pos;
                    match open_res {
                        Ok(()) => {
                            let norm = normalize_port_key(&tp);
                            *v.leased_serial_port.lock().unwrap() = Some(norm.clone());
                            *v.active_port_filter.lock().unwrap() = Some(norm);
                            v.reconnect_pending.store(false, Ordering::Release);
                            v.is_connected.store(true, Ordering::Release);
                            if v.dtr {
                                let _ = v.backend.serial.set_dtr(&tp, true);
                            }
                            if v.rts {
                                let _ = v.backend.serial.set_rts(&tp, true);
                            }
                            v.sync_custom_protocol_rx_schema();
                            v.push_sys_log(format!("串口 {} 已自动重连", tp));
                            v.backend.notify_success(format!("串口 {} 已自动重连", tp));
                        }
                        Err(e) => {
                            if e.starts_with("PORT_BUSY") {
                                v.reconnect_pending.store(false, Ordering::Release);
                            }
                            v.status_msg = Some(e);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for SerialSessionPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.proto_field_inputs.len() != self.proto_fields.len() {
            self.rebuild_proto_field_inputs(window, cx);
        }

        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let id_base = self.tab_id * 100;

        v_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(bg)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.drawer_resizing {
                    let dx = this.drawer_resize_start_x - f32::from(ev.position.x);
                    this.drawer_width_px = (this.drawer_resize_start_w + dx).clamp(220.0, 520.0);
                    cx.notify();
                } else if let Some(s_idx) = this.active_slider_drag {
                    this.update_slider_from_mouse_x(s_idx, f32::from(ev.position.x), false, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    if this.drawer_resizing {
                        let moved = (this.drawer_resize_start_x - f32::from(ev.position.x)).abs();
                        this.drawer_resizing = false;
                        if moved < 4.0 {
                            this.toggle_drawer_collapse(cx);
                        } else {
                            this.persist_serial_prefs(cx);
                        }
                        cx.notify();
                    } else if let Some(s_idx) = this.active_slider_drag.take() {
                        this.update_slider_from_mouse_x(s_idx, f32::from(ev.position.x), true, cx);
                    }
                }),
            )
            .child(self.render_top_conn_toolbar(cx))
            .child(self.render_filter_display_toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .overflow_hidden()
                            .when_some(self.busy_takeover_prompt.clone(), |this, (busy_port, owner)| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .px_3()
                                        .py_1p5()
                                        .justify_between()
                                        .items_center()
                                        .bg(sem.warning.opacity(0.14))
                                        .border_b_1()
                                        .border_color(sem.warning.opacity(0.4))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(sem.warning)
                                                .font_semibold()
                                                .child(format!(
                                                    "端口占用保护：串口 {} 当前正由「{}」独占持有（未连接标签不会被动串流数据）",
                                                    busy_port, owner
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .child(
                                                    Button::new(("takeover-go", id_base))
                                                        .xsmall()
                                                        .danger()
                                                        .label("断开原持有者并接管连接")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.connect_serial_with_takeover(true, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new(("takeover-cancel", id_base))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("取消")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.busy_takeover_prompt = None;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                            })
                            .when_some(self.status_msg.clone(), |this, msg| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .px_3()
                                        .py_1()
                                        .justify_between()
                                        .items_center()
                                        .bg(sem.warning.opacity(0.12))
                                        .border_b_1()
                                        .border_color(sem.warning.opacity(0.35))
                                        .child(div().text_xs().text_color(sem.warning).child(msg))
                                        .child(
                                            Button::new(("dismiss", id_base))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.status_msg = None;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            })
                            .child(if self.tty_mode {
                                self.render_tty_view(cx)
                            } else {
                                self.render_log_view(cx)
                            })
                            .when(self.show_mini_wave, |this| {
                                this.child(self.render_mini_waveform_dock(cx))
                            })
                            .child(self.render_bottom_send_bar(cx)),
                    )
                    .child(
                        div()
                            .id(("drw-collapse-handle", id_base))
                            .w(rem_px(16.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_col_resize()
                            .border_l_1()
                            .border_color(border)
                            .bg(card_bg)
                            .hover(move |s| s.bg(primary.opacity(0.18)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    if this.drawer != RightDrawer::None {
                                        this.drawer_resizing = true;
                                        this.drawer_resize_start_x = f32::from(ev.position.x);
                                        this.drawer_resize_start_w = this.drawer_width_px;
                                    } else {
                                        this.toggle_drawer_collapse(cx);
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.))
                                    .font_bold()
                                    .text_color(if self.drawer == RightDrawer::None {
                                        primary
                                    } else {
                                        muted_fg
                                    })
                                    .child(if self.drawer == RightDrawer::None { "◀" } else { "▶" }),
                            ),
                    )
                    .when(self.drawer != RightDrawer::None, |this| {
                        this.child(
                            div()
                                .w(rem_px(self.drawer_width_px))
                                .flex_shrink_0()
                                .h_full()
                                .overflow_hidden()
                                .child(self.render_drawer(cx)),
                        )
                    }),
            )
    }
}
