use super::pane::SerialSessionPane;
use super::types::{CommandPresetItem, CustomTriggerRule};
use crate::i18n::{loc_text, tr};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{checksum::ChecksumAlgo, TxEol, TxFormat};
use std::sync::atomic::Ordering;
use std::time::Duration;

impl SerialSessionPane {
    fn run_command_group_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch_sending {
            return;
        }
        if !self.is_connected.load(Ordering::Acquire) {
            self.backend
                .notify_warn("请先连接会话后再执行顺序批量发送");
            return;
        }
        let items = self.custom_presets.clone();
        if items.is_empty() {
            return;
        }
        self.batch_sending = true;
        cx.notify();

        cx.spawn(async move |view, cx| {
            for item in items {
                let keep_going = view
                    .update(cx, |v, cx| {
                        if !v.is_connected.load(Ordering::Acquire) {
                            v.batch_sending = false;
                            return false;
                        }
                        v.send_payload_explicit(
                            &item.payload,
                            item.format,
                            item.eol,
                            ChecksumAlgo::None,
                            false,
                            cx,
                        );
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
                if item.delay_ms > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(item.delay_ms as u64))
                        .await;
                }
            }
            let _ = view.update(cx, |v, cx| {
                v.batch_sending = false;
                v.backend.notify_success("命令组顺序批量发送完成");
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_command_group_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;
        let preset_count = self.custom_presets.len();

        v_flex()
            .w_full()
            .h_full()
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
                            .text_color(theme.primary)
                            .child("命令组 (Command Groups)"),
                    )
                    .child(Tag::secondary().xsmall().child(format!("{} 条预设", preset_count))),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .w(rem_px(64.))
                            .child(Input::new(&self.preset_delay_input).xsmall()),
                    )
                    .child(
                        Button::new(("preset-add-cur", id_base))
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("保存底部输入")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let val = this.cmd_input.read(cx).value().trim().to_string();
                                if val.is_empty() {
                                    this.backend.notify_warn("请先在底部输入框输入指令内容");
                                } else {
                                    let delay_ms = this
                                        .preset_delay_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u32>()
                                        .unwrap_or(50)
                                        .min(30_000);
                                    let idx = this.custom_presets.len() + 1;
                                    this.custom_presets.push(CommandPresetItem {
                                        name: format!("自定义 #{}", idx),
                                        payload: val.clone(),
                                        format: this.tx_format,
                                        eol: this.tx_eol,
                                        delay_ms,
                                    });
                                    this.persist_serial_prefs(cx);
                                    this.backend
                                        .notify_success(format!("已添加到命令组: {}", val));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(("preset-batch-go", id_base))
                            .xsmall()
                            .primary()
                            .disabled(self.batch_sending || preset_count == 0)
                            .label(if self.batch_sending { "执行中..." } else { "▶ 顺序执行" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_command_group_batch(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id(("preset-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex().gap_1p5().children(
                            self.custom_presets.iter().enumerate().map(|(i, item)| {
                                let cmd_owned = item.payload.clone();
                                let cmd_fill = item.payload.clone();
                                let item_fmt = item.format;
                                let item_eol = item.eol;
                                let badge = item.badge_label();
                                let delay = item.delay_ms;

                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .p_2()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(border)
                                    .bg(theme.background)
                                    .hover(|s| s.border_color(theme.primary.opacity(0.6)))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_semibold()
                                                            .truncate()
                                                            .child(item.name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(("preset-fmt", id_base + i))
                                                            .px_1()
                                                            .rounded_xs()
                                                            .bg(card_bg)
                                                            .cursor_pointer()
                                                            .text_size(rem_px(9.5))
                                                            .text_color(sem.info)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(it) =
                                                                        this.custom_presets.get_mut(i)
                                                                    {
                                                                        match (it.format, it.eol) {
                                                                            (TxFormat::Ascii, TxEol::Crlf) => it.eol = TxEol::Lf,
                                                                            (TxFormat::Ascii, TxEol::Lf) => it.eol = TxEol::None,
                                                                            (TxFormat::Ascii, _) => it.format = TxFormat::Hex,
                                                                            (TxFormat::Hex, _) => {
                                                                                it.format = TxFormat::Ascii;
                                                                                it.eol = TxEol::Crlf;
                                                                            }
                                                                        }
                                                                        this.persist_serial_prefs(cx);
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            ))
                                                            .child(badge),
                                                    )
                                                    .when(delay > 0, |el| {
                                                        el.child(
                                                            div()
                                                                .text_size(rem_px(9.5))
                                                                .text_color(muted_fg)
                                                                .child(format!("+{}ms", delay)),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(muted_fg)
                                                    .truncate()
                                                    .child(item.payload.clone()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .child(
                                                Button::new(("preset-fill", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("填入")
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let s = cmd_fill.clone();
                                                            this.tx_format = item_fmt;
                                                            this.cmd_input.update(cx, |st, cx| {
                                                                st.set_value(s, window, cx);
                                                                st.focus(window, cx);
                                                            });
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new(("preset-send", id_base + i))
                                                    .xsmall()
                                                    .primary()
                                                    .label(tr(self.locale, "send"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.send_payload_explicit(
                                                            &cmd_owned,
                                                            item_fmt,
                                                            item_eol,
                                                            ChecksumAlgo::None,
                                                            true,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                Button::new(("preset-del", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Close)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if i < this.custom_presets.len() {
                                                            this.custom_presets.remove(i);
                                                            this.persist_serial_prefs(cx);
                                                            cx.notify();
                                                        }
                                                    })),
                                            ),
                                    )
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_triggers_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;
        let t1 = self.trigger_1_enabled.load(Ordering::Relaxed);
        let t2 = self.trigger_2_enabled.load(Ordering::Relaxed);
        let custom_list = self.custom_triggers.lock().unwrap().clone();

        v_flex()
            .w_full()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .text_color(sem.warning)
                    .child(loc_text(
                        "智能触发器 (串口 / TCP / UDP / RTT 全通道生效)",
                        "智慧觸發器 (全通道生效)",
                        "Smart Triggers (All Transports)",
                    )),
            )
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .child(Input::new(&self.trig_kw_input).xsmall())
                    .child(Input::new(&self.trig_reply_input).xsmall())
                    .child(
                        Button::new(("trig-add", id_base))
                            .xsmall()
                            .primary()
                            .label("+ 添加触发规则")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let kw = this.trig_kw_input.read(cx).value().trim().to_string();
                                let reply =
                                    this.trig_reply_input.read(cx).value().trim().to_string();
                                if kw.is_empty() {
                                    this.backend.notify_warn("请输入触发匹配关键词");
                                    return;
                                }
                                this.custom_triggers.lock().unwrap().push(CustomTriggerRule {
                                    keyword: kw.clone(),
                                    reply,
                                    enabled: true,
                                });
                                this.trig_kw_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                this.trig_reply_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                this.persist_serial_prefs(cx);
                                this.backend
                                    .notify_success(format!("已添加触发规则: {}", kw));
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id(("trig-scroll", id_base))
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                v_flex()
                                    .id(("trig-1", id_base))
                                    .p_2()
                                    .gap_1()
                                    .rounded_lg()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if t1 { sem.success.opacity(0.6) } else { border })
                                    .bg(theme.background)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let prev = this.trigger_1_enabled.load(Ordering::Relaxed);
                                        this.trigger_1_enabled.store(!prev, Ordering::Relaxed);
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child("规则 #1 · 启动握手"),
                                            )
                                            .child(if t1 {
                                                Tag::success().xsmall().child("ACTIVE")
                                            } else {
                                                Tag::secondary().xsmall().child("PAUSED")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(10.5))
                                            .text_color(muted_fg)
                                            .child("Contains(\"READY\") → 自动回复 AT+START"),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .id(("trig-2", id_base))
                                    .p_2()
                                    .gap_1()
                                    .rounded_lg()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if t2 { sem.warning.opacity(0.6) } else { border })
                                    .bg(theme.background)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let prev = this.trigger_2_enabled.load(Ordering::Relaxed);
                                        this.trigger_2_enabled.store(!prev, Ordering::Relaxed);
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child("规则 #2 · 异常捕获"),
                                            )
                                            .child(if t2 {
                                                Tag::warning().xsmall().child("ERR")
                                            } else {
                                                Tag::secondary().xsmall().child("PAUSED")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(10.5))
                                            .text_color(muted_fg)
                                            .child("Contains(\"ERR:\") → 高亮告警并标记"),
                                    ),
                            )
                            .children(custom_list.into_iter().enumerate().map(|(i, rule)| {
                                let enabled = rule.enabled;
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .p_2()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(if enabled {
                                        sem.info.opacity(0.6)
                                    } else {
                                        border
                                    })
                                    .bg(theme.background)
                                    .child(
                                        v_flex()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child(format!("匹配: {}", rule.keyword)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(rem_px(10.5))
                                                    .text_color(muted_fg)
                                                    .child(if rule.reply.is_empty() {
                                                        "仅日志标记".into()
                                                    } else {
                                                        format!("回复 → {}", rule.reply)
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new(("ctrig-tog", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(if enabled { "开" } else { "关" })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(r) = this
                                                            .custom_triggers
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(i)
                                                        {
                                                            r.enabled = !r.enabled;
                                                        }
                                                        this.persist_serial_prefs(cx);
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ctrig-del", id_base + i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Close)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        let mut list =
                                                            this.custom_triggers.lock().unwrap();
                                                        if i < list.len() {
                                                            list.remove(i);
                                                        }
                                                        drop(list);
                                                        this.persist_serial_prefs(cx);
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                            })),
                    ),
            )
            .child(
                Button::new(("trig-test", id_base))
                    .xsmall()
                    .label("模拟触发握手")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.push_sys_log("触发器模拟命中: Contains(\"READY\") → 发送 AT+START");
                        this.send_payload_explicit(
                            "AT+START",
                            TxFormat::Ascii,
                            TxEol::Crlf,
                            ChecksumAlgo::None,
                            false,
                            cx,
                        );
                    })),
            )
            .into_any_element()
    }
}
