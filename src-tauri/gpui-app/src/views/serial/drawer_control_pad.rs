use super::pane::SerialSessionPane;
use super::types::{ControlWidget, ControlWidgetKind};
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{canvas, div, prelude::*, relative, Context, MouseButton, MouseDownEvent};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{checksum::ChecksumAlgo, TxFormat};
use std::sync::Arc;

const WIDGET_STEP_PRESETS: [f64; 5] = [0.1, 0.5, 1.0, 10.0, 50.0];

impl SerialSessionPane {
    pub(crate) fn send_widget_command(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(w) = self.control_widgets.get(idx) else {
            return;
        };
        let cmd = w.render_command();
        let fmt = if w.send_hex {
            TxFormat::Hex
        } else {
            TxFormat::Ascii
        };
        self.send_payload_explicit(&cmd, fmt, self.tx_eol, ChecksumAlgo::None, false, cx);
    }

    pub(crate) fn update_slider_from_mouse_x(
        &mut self,
        idx: usize,
        mouse_x: f32,
        finished: bool,
        cx: &mut Context<Self>,
    ) {
        let bounds_opt = self
            .slider_bounds
            .lock()
            .unwrap()
            .get(idx)
            .cloned()
            .flatten();
        if let Some(b) = bounds_opt {
            let left = f32::from(b.origin.x);
            let width = f32::from(b.size.width).max(1.0);
            let ratio = ((mouse_x - left) / width).clamp(0.0, 1.0) as f64;
            if let Some(w) = self.control_widgets.get_mut(idx) {
                let raw = w.min + ratio * (w.max - w.min);
                w.value = w.snap_value(raw);
            }
        }
        if finished {
            self.persist_serial_prefs(cx);
            if self.widget_auto_send {
                self.send_widget_command(idx, cx);
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn render_control_pad_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;
        let auto_send = self.widget_auto_send;
        let cur_step = WIDGET_STEP_PRESETS[self.widget_step_idx % WIDGET_STEP_PRESETS.len()];

        {
            let mut sb = self.slider_bounds.lock().unwrap();
            if sb.len() != self.control_widgets.len() {
                sb.resize(self.control_widgets.len(), None);
            }
        }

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
                            .text_color(sem.success)
                            .child(loc_text(
                                "VOFA+ 控件发指令面板",
                                "VOFA+ 控件發指令面板",
                                "VOFA+ Control Widgets",
                            )),
                    )
                    .child({
                        let b = Button::new(("wgt-auto", id_base))
                            .xsmall()
                            .label(if auto_send { "修改即发:开" } else { "修改即发:关" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.widget_auto_send = !this.widget_auto_send;
                                cx.notify();
                            }));
                        if auto_send { b.primary() } else { b.ghost() }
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
                    .child(Input::new(&self.widget_tpl_input).xsmall())
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .child(
                                Button::new(("wgt-add-sw", id_base))
                                    .xsmall()
                                    .label("+开关")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let tpl =
                                            this.widget_tpl_input.read(cx).value().trim().to_string();
                                        let n = this.control_widgets.len() + 1;
                                        let tpl = if tpl.is_empty() {
                                            format!("SW{}={{{{val}}}}", n)
                                        } else {
                                            tpl
                                        };
                                        this.control_widgets.push(ControlWidget {
                                            name: format!("开关 #{}", n),
                                            kind: ControlWidgetKind::Switch,
                                            template: tpl,
                                            value: 0.0,
                                            min: 0.0,
                                            max: 1.0,
                                            step: 1.0,
                                            unit: String::new(),
                                            toggle_on: "1".into(),
                                            toggle_off: "0".into(),
                                            send_hex: false,
                                        });
                                        this.slider_bounds.lock().unwrap().push(None);
                                        this.widget_tpl_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("wgt-add-sl", id_base))
                                    .xsmall()
                                    .label("+滑块")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let tpl =
                                            this.widget_tpl_input.read(cx).value().trim().to_string();
                                        let n = this.control_widgets.len() + 1;
                                        let tpl = if tpl.is_empty() {
                                            format!("VAL{}={{{{val}}}}", n)
                                        } else {
                                            tpl
                                        };
                                        let step = WIDGET_STEP_PRESETS
                                            [this.widget_step_idx % WIDGET_STEP_PRESETS.len()];
                                        let max = if step < 1.0 { 10.0 } else { 100.0 };
                                        this.control_widgets.push(ControlWidget {
                                            name: format!("滑块 #{}", n),
                                            kind: ControlWidgetKind::Slider,
                                            template: tpl,
                                            value: max * 0.5,
                                            min: 0.0,
                                            max,
                                            step,
                                            unit: String::new(),
                                            toggle_on: "1".into(),
                                            toggle_off: "0".into(),
                                            send_hex: false,
                                        });
                                        this.slider_bounds.lock().unwrap().push(None);
                                        this.widget_tpl_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("wgt-add-num", id_base))
                                    .xsmall()
                                    .label("+数值")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let tpl =
                                            this.widget_tpl_input.read(cx).value().trim().to_string();
                                        let n = this.control_widgets.len() + 1;
                                        let tpl = if tpl.is_empty() {
                                            format!("PARAM{}={{{{val}}}}", n)
                                        } else {
                                            tpl
                                        };
                                        let step = WIDGET_STEP_PRESETS
                                            [this.widget_step_idx % WIDGET_STEP_PRESETS.len()];
                                        this.control_widgets.push(ControlWidget {
                                            name: format!("数值 #{}", n),
                                            kind: ControlWidgetKind::Number,
                                            template: tpl,
                                            value: 0.0,
                                            min: -1000.0,
                                            max: 1000.0,
                                            step,
                                            unit: String::new(),
                                            toggle_on: "1".into(),
                                            toggle_off: "0".into(),
                                            send_hex: false,
                                        });
                                        this.slider_bounds.lock().unwrap().push(None);
                                        this.widget_tpl_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("wgt-add-bt", id_base))
                                    .xsmall()
                                    .label("+按钮")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let tpl =
                                            this.widget_tpl_input.read(cx).value().trim().to_string();
                                        let n = this.control_widgets.len() + 1;
                                        let tpl = if tpl.is_empty() { "AT+PING".into() } else { tpl };
                                        this.control_widgets.push(ControlWidget {
                                            name: format!("按钮 #{}", n),
                                            kind: ControlWidgetKind::Button,
                                            template: tpl,
                                            value: 0.0,
                                            min: 0.0,
                                            max: 1.0,
                                            step: 1.0,
                                            unit: String::new(),
                                            toggle_on: "1".into(),
                                            toggle_off: "0".into(),
                                            send_hex: false,
                                        });
                                        this.slider_bounds.lock().unwrap().push(None);
                                        this.widget_tpl_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("wgt-step-cyc", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(format!("步进:{}", cur_step))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.widget_step_idx =
                                            (this.widget_step_idx + 1) % WIDGET_STEP_PRESETS.len();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id(("wgt-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_2()
                            .children(self.control_widgets.iter().enumerate().map(|(i, w)| {
                                let cmd_preview = w.render_command();
                                let val_display = format!("{}{}", w.format_value(), w.unit);
                                let pct = if (w.max - w.min).abs() > 1e-9 {
                                    ((w.value - w.min) / (w.max - w.min)).clamp(0.0, 1.0) as f32
                                } else {
                                    0.0
                                };
                                let send_hex = w.send_hex;
                                let sb_arc = Arc::clone(&self.slider_bounds);

                                v_flex()
                                    .p_2()
                                    .gap_1p5()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(border)
                                    .bg(theme.background)
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .truncate()
                                                    .child(w.name.clone()),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .font_family(theme.mono_font_family.clone())
                                                            .text_size(rem_px(10.))
                                                            .text_color(sem.info)
                                                            .child(cmd_preview.clone()),
                                                    )
                                                    .child({
                                                        let b = Button::new(("wgt-fmt", id_base + i))
                                                            .xsmall()
                                                            .label(if send_hex { "HEX" } else { "ASC" })
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if let Some(w) =
                                                                    this.control_widgets.get_mut(i)
                                                                {
                                                                    w.send_hex = !w.send_hex;
                                                                    this.persist_serial_prefs(cx);
                                                                    cx.notify();
                                                                }
                                                            }));
                                                        if send_hex { b.primary() } else { b.ghost() }
                                                    })
                                                    .child(
                                                        Button::new(("wgt-del", id_base + i))
                                                            .xsmall()
                                                            .ghost()
                                                            .icon(IconName::Close)
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if i < this.control_widgets.len() {
                                                                    this.control_widgets.remove(i);
                                                                    this.slider_bounds
                                                                        .lock()
                                                                        .unwrap()
                                                                        .resize(
                                                                            this.control_widgets.len(),
                                                                            None,
                                                                        );
                                                                    this.persist_serial_prefs(cx);
                                                                    cx.notify();
                                                                }
                                                            })),
                                                    ),
                                            ),
                                    )
                                    .child(match w.kind {
                                        ControlWidgetKind::Switch => {
                                            let is_on = w.value != 0.0;
                                            let b = Button::new(("wgt-sw", id_base + i))
                                                .xsmall()
                                                .label(if is_on {
                                                    format!("ON ({}) · 点击关闭", w.toggle_on)
                                                } else {
                                                    format!("OFF ({}) · 点击开启", w.toggle_off)
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(w) = this.control_widgets.get_mut(i)
                                                    {
                                                        w.value = if w.value != 0.0 { 0.0 } else { 1.0 };
                                                    }
                                                    this.persist_serial_prefs(cx);
                                                    if this.widget_auto_send {
                                                        this.send_widget_command(i, cx);
                                                    } else {
                                                        cx.notify();
                                                    }
                                                }));
                                            (if is_on { b.primary() } else { b }).into_any_element()
                                        }
                                        ControlWidgetKind::Button => {
                                            Button::new(("wgt-btn", id_base + i))
                                                .xsmall()
                                                .primary()
                                                .label(format!("立即发送: {}", cmd_preview))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.send_widget_command(i, cx);
                                                }))
                                                .into_any_element()
                                        }
                                        ControlWidgetKind::Slider | ControlWidgetKind::Number => {
                                            v_flex()
                                                .gap_1p5()
                                                .when(w.kind == ControlWidgetKind::Slider, |this| {
                                                    this.child(
                                                        div()
                                                            .id(("wgt-track", id_base + i))
                                                            .relative()
                                                            .w_full()
                                                            .h(rem_px(12.))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, ev: &MouseDownEvent, _, cx| {
                                                                        this.active_slider_drag = Some(i);
                                                                        this.update_slider_from_mouse_x(
                                                                            i,
                                                                            f32::from(ev.position.x),
                                                                            false,
                                                                            cx,
                                                                        );
                                                                    },
                                                                ),
                                                            )
                                                            .child(
                                                                canvas(
                                                                    move |bounds, _w, _cx| {
                                                                        if let Some(slot) = sb_arc
                                                                            .lock()
                                                                            .unwrap()
                                                                            .get_mut(i)
                                                                        {
                                                                            *slot = Some(bounds);
                                                                        }
                                                                    },
                                                                    move |_, _, _, _| {},
                                                                )
                                                                .absolute()
                                                                .inset_0()
                                                                .size_full(),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(rem_px(6.))
                                                                    .rounded_full()
                                                                    .bg(border)
                                                                    .overflow_hidden()
                                                                    .child(
                                                                        div()
                                                                            .h_full()
                                                                            .w(relative(pct))
                                                                            .bg(sem.success),
                                                                    ),
                                                            ),
                                                    )
                                                })
                                                .child(
                                                    h_flex()
                                                        .justify_between()
                                                        .items_center()
                                                        .child(
                                                            h_flex()
                                                                .gap_1()
                                                                .items_center()
                                                                .child(
                                                                    Button::new(("wgt-dec", id_base + i))
                                                                        .xsmall()
                                                                        .label("-")
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                if let Some(w) = this
                                                                                    .control_widgets
                                                                                    .get_mut(i)
                                                                                {
                                                                                    let next = w.value - w.step;
                                                                                    w.value = w.snap_value(next);
                                                                                }
                                                                                this.persist_serial_prefs(cx);
                                                                                if this.widget_auto_send {
                                                                                    this.send_widget_command(i, cx);
                                                                                } else {
                                                                                    cx.notify();
                                                                                }
                                                                            },
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new(("wgt-inc", id_base + i))
                                                                        .xsmall()
                                                                        .label("+")
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                if let Some(w) = this
                                                                                    .control_widgets
                                                                                    .get_mut(i)
                                                                                {
                                                                                    let next = w.value + w.step;
                                                                                    w.value = w.snap_value(next);
                                                                                }
                                                                                this.persist_serial_prefs(cx);
                                                                                if this.widget_auto_send {
                                                                                    this.send_widget_command(i, cx);
                                                                                } else {
                                                                                    cx.notify();
                                                                                }
                                                                            },
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new(("wgt-stp", id_base + i))
                                                                        .xsmall()
                                                                        .ghost()
                                                                        .label(format!("±{}", w.step))
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                if let Some(w) = this
                                                                                    .control_widgets
                                                                                    .get_mut(i)
                                                                                {
                                                                                    let pos = WIDGET_STEP_PRESETS
                                                                                        .iter()
                                                                                        .position(|&s| {
                                                                                            (s - w.step).abs() < 1e-6
                                                                                        })
                                                                                        .unwrap_or(2);
                                                                                    w.step = WIDGET_STEP_PRESETS
                                                                                        [(pos + 1)
                                                                                            % WIDGET_STEP_PRESETS.len()];
                                                                                }
                                                                                this.persist_serial_prefs(cx);
                                                                                cx.notify();
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .font_family(theme.mono_font_family.clone())
                                                                .text_xs()
                                                                .font_bold()
                                                                .child(val_display),
                                                        )
                                                        .child(
                                                            Button::new(("wgt-snd", id_base + i))
                                                                .xsmall()
                                                                .ghost()
                                                                .label("发")
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.send_widget_command(i, cx);
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(rem_px(9.5))
                                                        .text_color(muted_fg)
                                                        .child(format!(
                                                            "范围 [{:.1} .. {:.1}] · 拖拽轨道或 ± 微调",
                                                            w.min, w.max
                                                        )),
                                                )
                                                .into_any_element()
                                        }
                                    })
                            })),
                    ),
            )
            .into_any_element()
    }
}
