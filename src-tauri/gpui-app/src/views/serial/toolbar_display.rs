use super::pane::SerialSessionPane;
use crate::i18n::tr;
use crate::typography::rem_px;
use crate::views::ansi::TextEncoding;
use gpui::{div, prelude::*, Context};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    select::Select,
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use std::sync::atomic::Ordering;

impl SerialSessionPane {
    /// Decision 7A: Decluttered high-frequency second toolbar + collapsible `⚙ 选项▾` & `导出/文件▾` strips.
    #[inline(never)]
    pub(crate) fn render_filter_display_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;
        let in_tty = self.tty_mode;

        v_flex()
            .w_full()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .w(rem_px(164.))
                                    .opacity(if in_tty { 0.45 } else { 1.0 })
                                    .child(Input::new(&self.filter_input).xsmall().disabled(in_tty)),
                            )
                            .child({
                                let b = Button::new(("re-flt", id_base))
                                    .xsmall()
                                    .disabled(in_tty)
                                    .label(if self.regex_filter { "正则:开" } else { "正则" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.regex_filter = !this.regex_filter;
                                        this.search_match_idx = 0;
                                        cx.notify();
                                    }));
                                if self.regex_filter && !in_tty { b.primary() } else { b.ghost() }
                            })
                            .when(!in_tty && !self.filter_input.read(cx).value().is_empty(), |this| {
                                let vis_len = self.cached_filtered_logs.lock().unwrap().len();
                                let regex_err = self.last_regex_err.lock().unwrap().clone();
                                this.when_some(regex_err, |el, _| {
                                    el.child(Tag::danger().xsmall().child("正则语法错误"))
                                })
                                .when(vis_len > 0, |el| {
                                    el.child(Tag::info().xsmall().child(format!(
                                        "{}/{}",
                                        (self.search_match_idx % vis_len) + 1,
                                        vis_len
                                    )))
                                })
                                .child(
                                    Button::new(("flt-prev", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("▲")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.step_search_match(false, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("flt-next", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("▼")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.step_search_match(true, cx);
                                        })),
                                )
                            })
                            .when(!in_tty && self.selected_seq_range.is_some(), |this| {
                                this.child(
                                    Button::new(("cp-sel", id_base))
                                        .xsmall()
                                        .primary()
                                        .icon(IconName::Copy)
                                        .label("复制选中")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_selected_logs(false, false, cx);
                                        })),
                                )
                            })
                            .child({
                                let b = Button::new(("tty-tog", id_base))
                                    .xsmall()
                                    .label(if in_tty { "TTY终端" } else { "日志视图" })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.tty_mode = !this.tty_mode;
                                        if this.tty_mode {
                                            window.focus(&this.tty_focus);
                                        }
                                        cx.notify();
                                    }));
                                if in_tty { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("hex", id_base))
                                    .xsmall()
                                    .disabled(in_tty)
                                    .label(if self.hex_mode { "收:HEX" } else { "收:ASCII" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.hex_mode = !this.hex_mode;
                                        cx.notify();
                                    }));
                                if self.hex_mode && !in_tty { b.primary() } else { b.ghost() }
                            })
                            .child(
                                div()
                                    .w(rem_px(124.))
                                    .opacity(if in_tty { 0.45 } else { 1.0 })
                                    .child(
                                        Select::new(&self.rx_framing_select)
                                            .xsmall()
                                            .disabled(in_tty),
                                    ),
                            )
                            .child({
                                let b = Button::new(("wrap-tog", id_base))
                                    .xsmall()
                                    .disabled(in_tty)
                                    .label(if self.word_wrap { "换行:开" } else { "换行" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.word_wrap = !this.word_wrap;
                                        cx.notify();
                                    }));
                                if self.word_wrap && !in_tty { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ts", id_base))
                                    .xsmall()
                                    .disabled(in_tty)
                                    .label("时间戳")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_timestamp = !this.show_timestamp;
                                        cx.notify();
                                    }));
                                if self.show_timestamp && !in_tty { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("pause", id_base))
                                    .xsmall()
                                    .disabled(in_tty)
                                    .label(if self.paused { "已冻结" } else { "冻结" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.paused = !this.paused;
                                        if this.paused {
                                            this.frozen_logs =
                                                this.logs.lock().unwrap().iter().cloned().collect();
                                        } else {
                                            this.frozen_logs.clear();
                                        }
                                        cx.notify();
                                    }));
                                if self.paused && !in_tty { b.danger() } else { b.ghost() }
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .flex_wrap()
                            .when_some(self.file_transfer_status.clone(), |this, st| {
                                this.child(Tag::info().xsmall().child(st))
                            })
                            .when(self.file_transfer_cancel.is_some(), |this| {
                                this.child(
                                    Button::new(("cancel-file", id_base))
                                        .xsmall()
                                        .danger()
                                        .label("取消传输")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ref c) = this.file_transfer_cancel {
                                                c.store(true, Ordering::Relaxed);
                                            }
                                            this.file_transfer_status = Some("正在取消...".into());
                                            cx.notify();
                                        })),
                                )
                            })
                            .child({
                                let b = Button::new(("miniwave", id_base))
                                    .xsmall()
                                    .label(if self.show_mini_wave { "曲线:开" } else { "曲线" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_mini_wave = !this.show_mini_wave;
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    }));
                                if self.show_mini_wave { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let logging = self.auto_logger.lock().unwrap().is_active();
                                let kb = self.auto_logger.lock().unwrap().bytes_written() / 1024;
                                let b = Button::new(("autolog", id_base))
                                    .xsmall()
                                    .label(if logging {
                                        format!("● 存盘({}KB)", kb)
                                    } else {
                                        "实时存盘".into()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_auto_log(cx);
                                    }));
                                if logging { b.danger() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("exp-menu-tog", id_base))
                                    .xsmall()
                                    .label("导出/文件 ▾")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_export_menu = !this.show_export_menu;
                                        if this.show_export_menu {
                                            this.show_options_menu = false;
                                        }
                                        cx.notify();
                                    }));
                                if self.show_export_menu { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let cur_enc =
                                    TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                                let opt_lbl =
                                    if cur_enc != TextEncoding::Utf8 || self.force_dark_terminal {
                                        format!("⚙ 选项({}) ▾", cur_enc.label())
                                    } else {
                                        "⚙ 选项 ▾".to_string()
                                    };
                                let b = Button::new(("opt-menu-tog", id_base))
                                    .xsmall()
                                    .label(opt_lbl)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_options_menu = !this.show_options_menu;
                                        if this.show_options_menu {
                                            this.show_export_menu = false;
                                        }
                                        cx.notify();
                                    }));
                                if self.show_options_menu { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new(("copy-all-quick", id_base))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制全部")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_all_logs(false, false, cx);
                                    })),
                            )
                            .child(
                                Button::new(("clr", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(tr(self.locale, "clear"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_session_logs();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(self.show_options_menu, |this| {
                let cur_enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .bg(card_bg)
                        .border_t_1()
                        .border_color(border.opacity(0.7))
                        .child(
                            div()
                                .text_size(rem_px(10.5))
                                .text_color(muted_fg)
                                .font_semibold()
                                .child("终端偏好:"),
                        )
                        .child({
                            let b = Button::new(("enc-tog", id_base))
                                .xsmall()
                                .label(format!("编码: {}", cur_enc.label()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let next = TextEncoding::from_u8(
                                        this.text_encoding.load(Ordering::Relaxed),
                                    )
                                    .next();
                                    this.text_encoding.store(next as u8, Ordering::Relaxed);
                                    this.backend.notify_info(format!(
                                        "会话文本解码已切换为 {}",
                                        next.label()
                                    ));
                                    cx.notify();
                                }));
                            if cur_enc != TextEncoding::Utf8 { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("show-tx-tog", id_base))
                                .xsmall()
                                .label(if self.show_tx_data {
                                    "显示TX:开"
                                } else {
                                    "显示TX:关"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_tx_data = !this.show_tx_data;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }));
                            if self.show_tx_data { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("ansi-color-tog", id_base))
                                .xsmall()
                                .label(if self.ansi_color_enabled {
                                    "ANSI颜色:开"
                                } else {
                                    "ANSI颜色:关"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ansi_color_enabled = !this.ansi_color_enabled;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }));
                            if self.ansi_color_enabled { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("force-dark-tog", id_base))
                                .xsmall()
                                .label(if self.force_dark_terminal {
                                    "终端保持深色底:开"
                                } else {
                                    "终端配色:跟随主题"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.force_dark_terminal = !this.force_dark_terminal;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }));
                            if self.force_dark_terminal { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("scr", id_base))
                                .xsmall()
                                .label(if self.auto_scroll {
                                    "自动滚底:开"
                                } else {
                                    "自动滚底:关"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auto_scroll = !this.auto_scroll;
                                    cx.notify();
                                }));
                            if self.auto_scroll { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("keep", id_base))
                                .xsmall()
                                .label(if self.keep_input {
                                    "发送后保留输入"
                                } else {
                                    "Shell模式(发送清空)"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.keep_input = !this.keep_input;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }));
                            if self.keep_input { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("clr-open", id_base))
                                .xsmall()
                                .label(if self.clear_on_open {
                                    "连接清屏:开"
                                } else {
                                    "连接清屏:关"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_on_open = !this.clear_on_open;
                                    this.persist_serial_prefs(cx);
                                    cx.notify();
                                }));
                            if self.clear_on_open { b.primary() } else { b.ghost() }
                        })
                        .child({
                            let b = Button::new(("reconn", id_base))
                                .xsmall()
                                .label(if self.auto_reconnect {
                                    "断线重连:开"
                                } else {
                                    "断线重连:关"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auto_reconnect = !this.auto_reconnect;
                                    cx.notify();
                                }));
                            if self.auto_reconnect { b.primary() } else { b.ghost() }
                        })
                        .child(
                            Button::new(("demo", id_base))
                                .xsmall()
                                .ghost()
                                .label("注入仿真日志")
                                .on_click(cx.listener(|this, _, _, cx| this.inject_demo_rx(cx))),
                        ),
                )
            })
            .when(self.show_export_menu, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .bg(card_bg)
                        .border_t_1()
                        .border_color(border.opacity(0.7))
                        .child(
                            div()
                                .text_size(rem_px(10.5))
                                .text_color(muted_fg)
                                .font_semibold()
                                .child("日志导出:"),
                        )
                        .child(
                            Button::new(("copy", id_base))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label("复制全部(含时间戳)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_all_logs(true, false, cx);
                                })),
                        )
                        .child(
                            Button::new(("export-txt", id_base))
                                .xsmall()
                                .ghost()
                                .label("导出 TXT")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_logs_with_format("txt", cx);
                                })),
                        )
                        .child(
                            Button::new(("export-csv", id_base))
                                .xsmall()
                                .ghost()
                                .label("导出 CSV")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_logs_with_format("csv", cx);
                                })),
                        )
                        .child(
                            Button::new(("export-bin", id_base))
                                .xsmall()
                                .ghost()
                                .label("导出 BIN")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_logs_with_format("bin", cx);
                                })),
                        )
                        .child(div().w(rem_px(1.)).h(rem_px(14.)).bg(border))
                        .child(
                            div()
                                .text_size(rem_px(10.5))
                                .text_color(muted_fg)
                                .font_semibold()
                                .child("文件发送:"),
                        )
                        .child(
                            div()
                                .w(rem_px(116.))
                                .child(Select::new(&self.file_send_select).xsmall()),
                        )
                        .child(
                            Button::new(("send-file", id_base))
                                .xsmall()
                                .primary()
                                .disabled(self.file_transfer_cancel.is_some())
                                .label("选择并发送文件...")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_file_transfer(cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}
