use super::pane::SerialSessionPane;
use super::types::{format_proto_value, next_checksum_algo};
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex, ActiveTheme as _, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::{format_hex_bytes, parse_hex_bytes, ChecksumAlgo},
    encode_custom_protocol_frame_with_options,
    serial::{CustomProtoField, CustomProtoFieldKind},
    TxEol, TxFormat,
};

impl SerialSessionPane {
    pub(crate) fn send_protocol_frame(&mut self, cx: &mut Context<Self>) {
        match encode_custom_protocol_frame_with_options(
            &self.proto_header,
            &self.proto_fields,
            self.proto_checksum,
            &self.proto_tail,
            self.proto_include_header_crc,
        ) {
            Ok(frame) => {
                let hex = format_hex_bytes(&frame);
                self.send_payload_explicit(
                    &hex,
                    TxFormat::Hex,
                    TxEol::None,
                    ChecksumAlgo::None,
                    false,
                    cx,
                );
            }
            Err(e) => {
                self.backend
                    .notify_error(format!("自定义协议帧编码失败: {}", e));
            }
        }
    }

    pub(crate) fn render_protocol_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;

        let hdr_raw = self.proto_header_input.read(cx).value().trim().to_string();
        let tail_raw = self.proto_tail_input.read(cx).value().trim().to_string();
        let hdr_err = !hdr_raw.is_empty() && parse_hex_bytes(&hdr_raw).is_err();
        let tail_err = !tail_raw.is_empty() && parse_hex_bytes(&tail_raw).is_err();

        let preview = encode_custom_protocol_frame_with_options(
            &self.proto_header,
            &self.proto_fields,
            self.proto_checksum,
            &self.proto_tail,
            self.proto_include_header_crc,
        )
        .map(|b| format_hex_bytes(&b))
        .unwrap_or_else(|e| format!("ERR: {}", e));

        v_flex()
            .flex_shrink_0()
            .w_full()
            .h_full()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .text_color(sem.purple)
                            .child(loc_text(
                                "自定义二进制协议帧",
                                "自訂二進位協定幀",
                                "Custom Binary Protocol",
                            )),
                    )
                    .child({
                        let b = Button::new(("pr-auto", id_base))
                            .xsmall()
                            .label(if self.proto_auto_send {
                                "联动发:开"
                            } else {
                                "联动发:关"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proto_auto_send = !this.proto_auto_send;
                                cx.notify();
                            }));
                        if self.proto_auto_send { b.primary() } else { b.ghost() }
                    }),
            )
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(36.))
                                    .text_size(rem_px(10.5))
                                    .text_color(if hdr_err { sem.danger } else { muted_fg })
                                    .child("帧头:"),
                            )
                            .child(div().flex_1().child(Input::new(&self.proto_header_input).xsmall()))
                            .child(
                                div()
                                    .w(rem_px(36.))
                                    .text_size(rem_px(10.5))
                                    .text_color(if tail_err { sem.danger } else { muted_fg })
                                    .child("帧尾:"),
                            )
                            .child(div().flex_1().child(Input::new(&self.proto_tail_input).xsmall())),
                    )
                    .when(hdr_err || tail_err, |el| {
                        el.child(
                            div()
                                .text_size(rem_px(10.))
                                .text_color(sem.danger)
                                .child("HEX 格式无效（示例: AA 55 或留空）"),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Button::new(("pr-ck", id_base))
                                    .xsmall()
                                    .label(format!("校验: {}", self.proto_checksum.label()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.proto_checksum = next_checksum_algo(this.proto_checksum);
                                        this.sync_custom_protocol_rx_schema();
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child({
                                let b = Button::new(("pr-ck-scope", id_base))
                                    .xsmall()
                                    .label(if self.proto_include_header_crc {
                                        "范围:含帧头"
                                    } else {
                                        "范围:仅载荷"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.proto_include_header_crc =
                                            !this.proto_include_header_crc;
                                        this.sync_custom_protocol_rx_schema();
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    }));
                                if self.proto_include_header_crc {
                                    b.primary()
                                } else {
                                    b.ghost()
                                }
                            })
                            .child({
                                let b = Button::new(("pr-rx-dec", id_base))
                                    .xsmall()
                                    .label(if self.proto_rx_decode {
                                        "RX解包入波形:开"
                                    } else {
                                        "RX解包:关"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.proto_rx_decode = !this.proto_rx_decode;
                                        this.sync_custom_protocol_rx_schema();
                                        this.persist_serial_prefs(cx);
                                        this.backend.notify_info(if this.proto_rx_decode {
                                            "已对该串口开启自定义二进制协议 RX 实时解包入波形（按端口隔离）"
                                        } else {
                                            "已关闭当前串口自定义协议 RX 解包"
                                        });
                                        cx.notify();
                                    }));
                                if self.proto_rx_decode { b.primary() } else { b.ghost() }
                            }),
                    ),
            )
            .child(
                div()
                    .id(("pr-fields-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .children(self.proto_fields.iter().enumerate().map(|(i, f)| {
                                let inp_opt = self.proto_field_inputs.get(i).cloned();
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_1p5()
                                    .p_2()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(border)
                                    .bg(theme.background)
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .truncate()
                                                    .child(f.name.clone()),
                                            )
                                            .child(
                                                Button::new(("prf-kind", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(f.kind.label())
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            if let Some(fld) =
                                                                this.proto_fields.get_mut(i)
                                                            {
                                                                fld.kind = fld.kind.next();
                                                                let formatted = format_proto_value(
                                                                    fld.value, fld.kind,
                                                                );
                                                                if let Some(inp) =
                                                                    this.proto_field_inputs.get(i)
                                                                {
                                                                    inp.update(cx, |st, cx| {
                                                                        st.set_value(
                                                                            formatted, window, cx,
                                                                        );
                                                                    });
                                                                }
                                                            }
                                                            this.sync_custom_protocol_rx_schema();
                                                            this.persist_serial_prefs(cx);
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .when_some(inp_opt, |el, inp| {
                                                el.child(
                                                    div()
                                                        .w(rem_px(68.))
                                                        .child(Input::new(&inp).xsmall()),
                                                )
                                            })
                                            .child(
                                                Button::new(("prf-dec", id_base + i))
                                                    .xsmall()
                                                    .label("-")
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            if let Some(fld) =
                                                                this.proto_fields.get_mut(i)
                                                            {
                                                                let step = match fld.kind {
                                                                    CustomProtoFieldKind::Bool => 1.0,
                                                                    CustomProtoFieldKind::F32Le => 0.1,
                                                                    CustomProtoFieldKind::U8
                                                                    | CustomProtoFieldKind::I8 => 1.0,
                                                                    _ => 10.0,
                                                                };
                                                                fld.value = if fld.kind
                                                                    == CustomProtoFieldKind::Bool
                                                                {
                                                                    0.0
                                                                } else {
                                                                    fld.value - step
                                                                };
                                                                let txt = format_proto_value(
                                                                    fld.value, fld.kind,
                                                                );
                                                                if let Some(inp) =
                                                                    this.proto_field_inputs.get(i)
                                                                {
                                                                    inp.update(cx, |st, cx| {
                                                                        st.set_value(txt, window, cx);
                                                                    });
                                                                }
                                                            }
                                                            this.persist_serial_prefs(cx);
                                                            if this.proto_auto_send {
                                                                this.send_protocol_frame(cx);
                                                            } else {
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("prf-inc", id_base + i))
                                                    .xsmall()
                                                    .label("+")
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            if let Some(fld) =
                                                                this.proto_fields.get_mut(i)
                                                            {
                                                                let step = match fld.kind {
                                                                    CustomProtoFieldKind::Bool => 1.0,
                                                                    CustomProtoFieldKind::F32Le => 0.1,
                                                                    CustomProtoFieldKind::U8
                                                                    | CustomProtoFieldKind::I8 => 1.0,
                                                                    _ => 10.0,
                                                                };
                                                                fld.value = if fld.kind
                                                                    == CustomProtoFieldKind::Bool
                                                                {
                                                                    1.0
                                                                } else {
                                                                    fld.value + step
                                                                };
                                                                let txt = format_proto_value(
                                                                    fld.value, fld.kind,
                                                                );
                                                                if let Some(inp) =
                                                                    this.proto_field_inputs.get(i)
                                                                {
                                                                    inp.update(cx, |st, cx| {
                                                                        st.set_value(txt, window, cx);
                                                                    });
                                                                }
                                                            }
                                                            this.persist_serial_prefs(cx);
                                                            if this.proto_auto_send {
                                                                this.send_protocol_frame(cx);
                                                            } else {
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("prf-del", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("×")
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            if i < this.proto_fields.len() {
                                                                this.proto_fields.remove(i);
                                                                this.rebuild_proto_field_inputs(
                                                                    window, cx,
                                                                );
                                                                this.sync_custom_protocol_rx_schema();
                                                                this.persist_serial_prefs(cx);
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                            ),
                                    )
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.proto_new_field_input).xsmall()),
                    )
                    .child(
                        Button::new(("pr-add-fld", id_base))
                            .xsmall()
                            .primary()
                            .label("+字段")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let name = this
                                    .proto_new_field_input
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_string();
                                let fname = if name.is_empty() {
                                    format!("CH{}", this.proto_fields.len() + 1)
                                } else {
                                    name
                                };
                                this.proto_fields.push(CustomProtoField {
                                    name: fname,
                                    kind: CustomProtoFieldKind::U16Le,
                                    value: 0.0,
                                });
                                this.proto_new_field_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.rebuild_proto_field_inputs(window, cx);
                                this.sync_custom_protocol_rx_schema();
                                this.persist_serial_prefs(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .font_family(theme.mono_font_family.clone())
                    .text_size(rem_px(10.5))
                    .text_color(sem.success)
                    .child(format!("HEX: {}", preview)),
            )
            .child(
                Button::new(("pr-send", id_base))
                    .small()
                    .primary()
                    .label("发送自定义协议帧")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send_protocol_frame(cx);
                    })),
            )
            .into_any_element()
    }
}
