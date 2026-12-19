use super::pane::SerialSessionPane;
use super::types::{SessionTransport, REPEAT_LABELS};
use crate::i18n::tr;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context, KeyDownEvent};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    select::Select,
    tag::Tag,
    v_flex, ActiveTheme as _, Sizable as _,
};
use hil_desktop_core::{
    checksum::{parse_hex_bytes, ChecksumAlgo},
    serial::DeviceKind,
    TxFormat,
};
use std::sync::atomic::Ordering;
use std::time::Instant;

impl SerialSessionPane {
    /// Decision 8A: Decoupled `[ASCII | HEX]` TX format switch + independent `TxEol` dropdown
    /// (grayed out in HEX mode) + explicit ASCII quick capsules immune to bottom HEX state.
    #[inline(never)]
    pub(crate) fn render_bottom_send_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let accent = theme.accent;
        let id_base = self.tab_id * 100;
        let quick_capsules = ["AT", "AT+VER", "AT+STAT?", "help", "ls", "ansi"];
        let ms = REPEAT_LABELS[self.repeat_interval_idx % REPEAT_LABELS.len()];
        let is_tx_hex = self.tx_format == TxFormat::Hex;

        v_flex()
            .w_full()
            .border_t_1()
            .border_color(border)
            .bg(card_bg)
            .p_2()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .text_color(muted_fg)
                            .child("快捷(ASCII):"),
                    )
                    .children(quick_capsules.into_iter().enumerate().map(|(i, cap)| {
                        let cap_s = cap.to_string();
                        div()
                            .id(("qcap", id_base + i))
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(bg)
                            .border_1()
                            .border_color(border)
                            .hover(move |s| s.border_color(primary).bg(accent))
                            .text_size(rem_px(10.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send_payload_explicit(
                                    &cap_s,
                                    TxFormat::Ascii,
                                    this.tx_eol,
                                    ChecksumAlgo::None,
                                    true,
                                    cx,
                                );
                            }))
                            .child(cap)
                    }))
                    .when(!self.cmd_history.is_empty(), |this| {
                        let last = self.cmd_history.first().cloned().unwrap_or_default();
                        this.child(
                            div()
                                .id(("hist", id_base))
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(accent)
                                .border_1()
                                .border_color(border)
                                .text_size(rem_px(10.))
                                .text_color(primary)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let s = last.clone();
                                    this.cmd_input.update(cx, |st, cx| {
                                        st.set_value(s, window, cx);
                                        st.focus(window, cx);
                                    });
                                }))
                                .child("↺ 最近"),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(120.))
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "up" {
                                    this.step_cmd_history(true, window, cx);
                                } else if ev.keystroke.key == "down" {
                                    this.step_cmd_history(false, window, cx);
                                }
                            }))
                            .child(Input::new(&self.cmd_input).xsmall()),
                    )
                    .child({
                        let b = Button::new(("tx-fmt-tog", id_base))
                            .xsmall()
                            .label(if is_tx_hex { "发:HEX" } else { "发:ASCII" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tx_format = match this.tx_format {
                                    TxFormat::Ascii => TxFormat::Hex,
                                    TxFormat::Hex => TxFormat::Ascii,
                                };
                                cx.notify();
                            }));
                        if is_tx_hex { b.primary() } else { b.ghost() }
                    })
                    .child(
                        div()
                            .w(rem_px(92.))
                            .opacity(if is_tx_hex { 0.42 } else { 1.0 })
                            .child(Select::new(&self.eol_select).xsmall().disabled(is_tx_hex)),
                    )
                    .child(
                        div()
                            .w(rem_px(116.))
                            .child(Select::new(&self.crc_select).xsmall()),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child({
                                let b = Button::new(("rep-tog", id_base))
                                    .xsmall()
                                    .label(if self.repeat_enabled {
                                        format!("定时({})", self.repeat_sent_count)
                                    } else {
                                        "定时发".into()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.repeat_enabled = !this.repeat_enabled;
                                        this.last_repeat_instant = Instant::now();
                                        cx.notify();
                                    }));
                                if self.repeat_enabled { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new(("rep-ms", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(ms)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.repeat_interval_idx =
                                            (this.repeat_interval_idx + 1) % REPEAT_LABELS.len();
                                        this.last_repeat_instant = Instant::now();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        Button::new(("send", id_base))
                            .xsmall()
                            .primary()
                            .label(tr(self.locale, "send"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let val = this.cmd_input.read(cx).value().to_string();
                                if !val.trim().is_empty() {
                                    this.send_payload(&val, cx);
                                    if !this.keep_input {
                                        this.cmd_input
                                            .update(cx, |st, cx| st.set_value("", window, cx));
                                    }
                                }
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .child({
                        let rx_now = self.rx_bytes.load(Ordering::Relaxed);
                        let tx_now = self.tx_bytes.load(Ordering::Relaxed);
                        let (rx_rate, tx_rate) = {
                            let mut rg = self.last_rate_check.lock().unwrap();
                            let dt = rg.0.elapsed().as_secs_f32();
                            if dt >= 0.8 {
                                rg.3 = rx_now.saturating_sub(rg.1) as f32 / dt;
                                rg.4 = tx_now.saturating_sub(rg.2) as f32 / dt;
                                rg.0 = Instant::now();
                                rg.1 = rx_now;
                                rg.2 = tx_now;
                            }
                            (rg.3, rg.4)
                        };
                        let fmt_rate = |r: f32| -> String {
                            if r >= 1024.0 {
                                format!("{:.1} KB/s", r / 1024.0)
                            } else {
                                format!("{:.0} B/s", r)
                            }
                        };
                        let hex_status = if is_tx_hex {
                            let cur = self.cmd_input.read(cx).value().to_string();
                            if cur.trim().is_empty() {
                                None
                            } else {
                                Some(match parse_hex_bytes(&cur) {
                                    Ok(b) => Ok(format!("HEX 有效 ({} B · 不追加行尾)", b.len())),
                                    Err(e) => Err(format!("HEX 格式错误: {}", e)),
                                })
                            }
                        } else {
                            None
                        };
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Tag::secondary()
                                    .xsmall()
                                    .child(format!("RX: {} B ({})", rx_now, fmt_rate(rx_rate))),
                            )
                            .child(
                                Tag::secondary()
                                    .xsmall()
                                    .child(format!("TX: {} B ({})", tx_now, fmt_rate(tx_rate))),
                            )
                            .when_some(hex_status, |this, st| match st {
                                Ok(ok) => this.child(Tag::success().xsmall().child(ok)),
                                Err(err) => this.child(Tag::danger().xsmall().child(err)),
                            })
                            .when(
                                self.transport == SessionTransport::Serial,
                                |this| match self.ports.get(self.selected_port_idx) {
                                    Some(p) => {
                                        let kind_str = match p.device_kind {
                                            DeviceKind::Daplink => "DAPLink",
                                            DeviceKind::JLink => "J-Link",
                                            DeviceKind::Generic => "UART",
                                        };
                                        this.child(Tag::info().xsmall().child(kind_str))
                                    }
                                    None => this,
                                },
                            )
                    })
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .text_color(if self.paused { sem.warning } else { muted_fg })
                            .child(format!("{} 条日志", self.logs.lock().unwrap().len())),
                    ),
            )
            .into_any_element()
    }
}
