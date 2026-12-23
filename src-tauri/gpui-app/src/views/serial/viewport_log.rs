use super::pane::SerialSessionPane;
use super::store::{collect_selected_entries, is_seq_in_range, LogEntry};
use super::types::{
    format_hms_ms, match_compiled_highlight_color, match_log_filter, split_search_highlights,
};
use crate::theme::{serial_rx_color_label, SemanticColors, SERIAL_RX_COLOR_PRESETS};
use crate::typography::{mono_font_size, rem_px};
use crate::views::ansi::{parse_ansi_spans_themed, strip_ansi, TextEncoding};
use gpui::{
    anchored, deferred, div, list, prelude::*, px, rgb, uniform_list, ClipboardItem, Context,
    Hsla, KeyDownEvent, MouseButton, MouseDownEvent, ScrollStrategy,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::checksum::format_hex_bytes;
use regex::Regex;
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl SerialSessionPane {
    pub(crate) fn step_search_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let filter_raw = self.filter_input.read(cx).value().to_string();
        let logs_arc = self.get_cached_filtered_logs(&filter_raw);
        let total = logs_arc.len();
        if total == 0 {
            return;
        }
        self.search_match_idx = if forward {
            (self.search_match_idx + 1) % total
        } else {
            (self.search_match_idx + total - 1) % total
        };
        if self.word_wrap {
            self.sync_wrap_list_state(total, &filter_raw);
            self.wrap_list_state
                .scroll_to_reveal_item(self.search_match_idx);
        } else {
            self.log_scroll_handle
                .scroll_to_item(self.search_match_idx, ScrollStrategy::Center);
        }
        cx.notify();
    }

    pub(crate) fn sync_wrap_list_state(&self, visible_count: usize, filter_raw: &str) {
        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let use_regex = self.regex_filter;
        let paused = self.paused;
        let show_tx = self.show_tx_data;
        let mut guard = self.wrap_synced_state.lock().unwrap();
        let (prev_seq, ref prev_flt, prev_re, prev_paused, prev_show_tx, prev_len) = *guard;
        if prev_seq == cur_seq
            && prev_flt == filter_raw
            && prev_re == use_regex
            && prev_paused == paused
            && prev_show_tx == show_tx
            && prev_len == visible_count
        {
            return;
        }

        let filter_changed = prev_seq == usize::MAX
            || prev_flt != filter_raw
            || prev_re != use_regex
            || prev_paused != paused
            || prev_show_tx != show_tx;
        let cur_list_len = self.wrap_list_state.item_count();
        if filter_changed || visible_count < cur_list_len {
            self.wrap_list_state.reset(visible_count);
        } else if visible_count > cur_list_len {
            if cur_list_len > 0 {
                self.wrap_list_state
                    .splice((cur_list_len - 1)..cur_list_len, visible_count - cur_list_len + 1);
            } else {
                self.wrap_list_state.splice(0..0, visible_count);
            }
        } else if visible_count > 0 {
            self.wrap_list_state
                .splice((visible_count - 1)..visible_count, 1);
        }
        *guard = (
            cur_seq,
            filter_raw.to_string(),
            use_regex,
            paused,
            show_tx,
            visible_count,
        );
    }

    pub(crate) fn format_log_entries_for_copy<'a, I>(
        &self,
        entries: I,
        with_ts: bool,
        force_hex: bool,
    ) -> String
    where
        I: IntoIterator<Item = &'a Arc<LogEntry>>,
    {
        entries
            .into_iter()
            .map(|e| {
                let body = if (force_hex || self.hex_mode) && !e.raw.is_empty() {
                    format_hex_bytes(&e.raw)
                } else {
                    strip_ansi(e.text.trim_end())
                };
                if with_ts && e.timestamp_ms > 0 {
                    format!(
                        "[#{:04}] [{}] [{}] {}",
                        e.seq_id,
                        format_hms_ms(e.timestamp_ms),
                        e.direction,
                        body
                    )
                } else {
                    body
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn copy_selected_logs(
        &self,
        with_ts: bool,
        force_hex: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        let filter_raw = self.filter_input.read(cx).value().to_string();
        let rows = self.get_cached_filtered_logs(&filter_raw);
        let selected = collect_selected_entries(&rows, self.selected_seq_range);
        if selected.is_empty() {
            return 0;
        }
        let count = selected.len();
        let joined = self.format_log_entries_for_copy(selected.into_iter(), with_ts, force_hex);
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        self.backend
            .notify_info(format!("已复制 {} 行选中日志（基于唯一序号精准锁定）", count));
        count
    }

    pub(crate) fn copy_all_logs(
        &self,
        with_ts: bool,
        force_hex: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        if self.tty_mode {
            let lines: Vec<String> = self
                .tty_buffer
                .lock()
                .unwrap()
                .lines
                .iter()
                .map(|l| strip_ansi(l))
                .collect();
            let count = lines.len();
            if count == 0 {
                self.backend.notify_warn("当前 TTY 终端屏幕为空，无日志可复制");
                return 0;
            }
            cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
            self.backend
                .notify_success(format!("已复制 TTY 终端全部 {} 行纯文本到剪贴板", count));
            return count;
        }
        let filter_raw = self.filter_input.read(cx).value().to_string();
        let rows = self.get_cached_filtered_logs(&filter_raw);
        let count = rows.len();
        if count == 0 {
            self.backend.notify_warn("当前接收区无日志可复制");
            return 0;
        }
        let joined = self.format_log_entries_for_copy(rows.iter(), with_ts, force_hex);
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        let suffix = if force_hex {
            " (HEX)"
        } else if with_ts {
            " (含时间戳)"
        } else {
            ""
        };
        self.backend.notify_success(format!(
            "已复制全部 {} 行可见日志{}到剪贴板",
            count, suffix
        ));
        count
    }

    pub(crate) fn select_all_visible_logs(&mut self, cx: &mut Context<Self>) -> usize {
        let filter_raw = self.filter_input.read(cx).value().to_string();
        let rows = self.get_cached_filtered_logs(&filter_raw);
        let count = rows.len();
        if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
            self.selected_seq_range = Some((first.seq_id, last.seq_id));
            self.backend
                .notify_info(format!("已全选当前 {} 行日志，按 Ctrl+C 即可复制", count));
        } else {
            self.selected_seq_range = None;
        }
        cx.notify();
        count
    }

    pub(crate) fn set_text_encoding(&mut self, enc: TextEncoding, cx: &mut Context<Self>) {
        self.text_encoding.store(enc as u8, Ordering::Relaxed);
        self.backend
            .notify_info(format!("会话文本解码已切换为 {}", enc.label()));
        cx.notify();
    }

    pub(crate) fn set_rx_text_color(&mut self, color_hex: Option<u32>, cx: &mut Context<Self>) {
        let norm = color_hex.map(|h| h & 0x00FF_FFFF);
        self.rx_text_color_hex = norm;
        self.backend.config.update(|cfg| {
            cfg.serial_rx_color_hex = norm;
        });
        self.backend.notify_info(format!(
            "串口终端文本颜色已切换为: {}",
            serial_rx_color_label(norm)
        ));
        cx.notify();
    }

    pub(crate) fn get_cached_filtered_logs(&self, filter_raw: &str) -> Arc<Vec<Arc<LogEntry>>> {
        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let use_regex = self.regex_filter;
        let paused = self.paused;
        let show_tx = self.show_tx_data;
        let want_key = (cur_seq, filter_raw.to_string(), use_regex, paused, show_tx);
        {
            let key_guard = self.cached_filter_key.lock().unwrap();
            if *key_guard == want_key {
                return Arc::clone(&self.cached_filtered_logs.lock().unwrap());
            }
        }
        let compiled_re = if use_regex && !filter_raw.is_empty() {
            match Regex::new(&format!("(?i){}", filter_raw)) {
                Ok(re) => {
                    *self.last_regex_err.lock().unwrap() = None;
                    Some(re)
                }
                Err(e) => {
                    *self.last_regex_err.lock().unwrap() = Some(e.to_string());
                    None
                }
            }
        } else {
            *self.last_regex_err.lock().unwrap() = None;
            None
        };
        let filtered: Vec<Arc<LogEntry>> = if paused {
            self.frozen_logs
                .iter()
                .filter(|e| {
                    (show_tx || e.direction != "TX")
                        && match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref())
                })
                .cloned()
                .collect()
        } else {
            self.logs
                .lock()
                .unwrap()
                .iter()
                .filter(|e| {
                    (show_tx || e.direction != "TX")
                        && match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref())
                })
                .cloned()
                .collect()
        };
        let arc = Arc::new(filtered);
        *self.cached_filtered_logs.lock().unwrap() = Arc::clone(&arc);
        *self.cached_filter_key.lock().unwrap() = want_key;
        arc
    }

    /// Unified floating right-click context menu shared across Log view, Word-Wrap view, and TTY view.
    #[inline(never)]
    pub(crate) fn render_receive_context_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let id_base = self.tab_id * 100;
        let in_tty = self.tty_mode;
        let hex_mode = self.hex_mode;
        let show_ts = self.show_timestamp;
        let show_tx = self.show_tx_data;
        let word_wrap = self.word_wrap;
        let ansi_on = self.ansi_color_enabled;
        let cur_enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
        let filter_raw = self.filter_input.read(cx).value().to_string();
        let visible_logs = self.get_cached_filtered_logs(&filter_raw);
        let ctx_row = self
            .context_menu_seq
            .and_then(|seq| visible_logs.iter().find(|e| e.seq_id == seq).cloned());
        let has_selection = !in_tty && self.selected_seq_range.is_some();
        let selected_has_raw = if has_selection {
            collect_selected_entries(&visible_logs, self.selected_seq_range)
                .iter()
                .any(|e| !e.raw.is_empty())
        } else {
            false
        };
        let filter_seed: Option<(u64, String)> = ctx_row.as_ref().and_then(|entry| {
            let tok = strip_ansi(entry.text.trim_end())
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string();
            if tok.is_empty() {
                None
            } else {
                Some((entry.seq_id, tok))
            }
        });
        let header_title = match ctx_row.as_ref() {
            Some(entry) => format!("序号 #{:04} 快捷菜单", entry.seq_id),
            None if in_tty => "TTY 终端快捷菜单".to_string(),
            None => "串口接收区快捷菜单".to_string(),
        };
        let pos = self.context_menu_pos;
        let active_rx_hex = self.rx_text_color_hex;

        let menu_card = v_flex()
            .id(("ser-ctx-menu", id_base))
            .w(rem_px(268.))
            .p_2()
            .gap_1p5()
            .rounded_lg()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            // Header
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .pb_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Tag::info().xsmall().child(header_title))
                    .child(
                        Button::new(("ctx-close", id_base))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu_open = false;
                                this.context_menu_seq = None;
                                cx.notify();
                            })),
                    ),
            )
            // 1. Copy & Analysis section
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child("复制与分析"),
                    )
                    .when(has_selection, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .flex_wrap()
                                .child(
                                    Button::new(("ctx-cp-raw", id_base))
                                        .xsmall()
                                        .primary()
                                        .icon(IconName::Copy)
                                        .label("复制选中")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_selected_logs(false, false, cx);
                                            this.context_menu_open = false;
                                            this.context_menu_seq = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("ctx-cp-ts", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("选中含时间戳")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_selected_logs(true, false, cx);
                                            this.context_menu_open = false;
                                            this.context_menu_seq = None;
                                            cx.notify();
                                        })),
                                )
                                .when(selected_has_raw, |b| {
                                    b.child(
                                        Button::new(("ctx-cp-hex", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("选中 HEX")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_selected_logs(false, true, cx);
                                                this.context_menu_open = false;
                                                this.context_menu_seq = None;
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                Button::new(("ctx-cp-all", id_base))
                                    .xsmall()
                                    .primary()
                                    .icon(IconName::Copy)
                                    .label(if in_tty {
                                        "复制全部屏幕"
                                    } else {
                                        "复制全部日志"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_all_logs(false, false, cx);
                                        this.context_menu_open = false;
                                        this.context_menu_seq = None;
                                        cx.notify();
                                    })),
                            )
                            .when(!in_tty, |b| {
                                b.child(
                                    Button::new(("ctx-cp-all-ts", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("全部(含时间戳)")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_all_logs(true, false, cx);
                                            this.context_menu_open = false;
                                            this.context_menu_seq = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("ctx-cp-all-hex", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("全部 HEX")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_all_logs(false, true, cx);
                                            this.context_menu_open = false;
                                            this.context_menu_seq = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(("ctx-sel-all", id_base))
                                        .xsmall()
                                        .ghost()
                                        .label("全选 (Ctrl+A)")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.select_all_visible_logs(cx);
                                            this.context_menu_open = false;
                                            this.context_menu_seq = None;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(filter_seed, |el, (target_seq, seed)| {
                        el.child(
                            Button::new(("ctx-flt", id_base))
                                .xsmall()
                                .ghost()
                                .label(format!("按「{}」快速过滤", seed))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.filter_input.update(cx, |inp, cx| {
                                        inp.set_value(seed.clone(), window, cx);
                                    });
                                    this.context_menu_open = false;
                                    this.context_menu_seq = None;
                                    this.selected_seq_range = Some((target_seq, target_seq));
                                    cx.notify();
                                })),
                        )
                    }),
            )
            // 2. Display mode & toggles
            .child(
                v_flex()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child("显示模式与开关"),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child({
                                let b = Button::new(("ctx-mode-ascii", id_base))
                                    .xsmall()
                                    .label("ASCII")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.tty_mode = false;
                                        this.hex_mode = false;
                                        this.context_menu_open = false;
                                        window.focus(&this.log_focus);
                                        cx.notify();
                                    }));
                                if !in_tty && !hex_mode { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ctx-mode-hex", id_base))
                                    .xsmall()
                                    .label("HEX")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.tty_mode = false;
                                        this.hex_mode = true;
                                        this.context_menu_open = false;
                                        window.focus(&this.log_focus);
                                        cx.notify();
                                    }));
                                if !in_tty && hex_mode { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ctx-mode-tty", id_base))
                                    .xsmall()
                                    .label("TTY 终端")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.tty_mode = true;
                                        this.context_menu_open = false;
                                        window.focus(&this.tty_focus);
                                        cx.notify();
                                    }));
                                if in_tty { b.primary() } else { b.ghost() }
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child({
                                let b = Button::new(("ctx-ts-tog", id_base))
                                    .xsmall()
                                    .label(if show_ts { "时间戳:开" } else { "时间戳:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_timestamp = !this.show_timestamp;
                                        this.context_menu_open = false;
                                        cx.notify();
                                    }));
                                if show_ts { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ctx-tx-tog", id_base))
                                    .xsmall()
                                    .label(if show_tx {
                                        "显示TX:开"
                                    } else {
                                        "显示TX:关"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_tx_data = !this.show_tx_data;
                                        this.persist_serial_prefs(cx);
                                        this.context_menu_open = false;
                                        cx.notify();
                                    }));
                                if show_tx { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ctx-wrap-tog", id_base))
                                    .xsmall()
                                    .label(if word_wrap { "换行:开" } else { "换行:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.word_wrap = !this.word_wrap;
                                        this.context_menu_open = false;
                                        cx.notify();
                                    }));
                                if word_wrap { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("ctx-ansi-tog", id_base))
                                    .xsmall()
                                    .label(if ansi_on { "ANSI:开" } else { "ANSI:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ansi_color_enabled = !this.ansi_color_enabled;
                                        this.persist_serial_prefs(cx);
                                        this.context_menu_open = false;
                                        cx.notify();
                                    }));
                                if ansi_on { b.primary() } else { b.ghost() }
                            }),
                    ),
            )
            // 3. Encoding selector
            .child(
                v_flex()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child("文本编码配置"),
                    )
                    .child(h_flex().gap_1().children(
                        [
                            (TextEncoding::Utf8, "UTF-8"),
                            (TextEncoding::Gbk, "GBK"),
                            (TextEncoding::Latin1, "Latin1"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(ix, (enc, lbl))| {
                            let active = cur_enc == enc;
                            let b = Button::new(("ctx-enc", id_base + ix))
                                .xsmall()
                                .label(lbl)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_text_encoding(enc, cx);
                                    this.context_menu_open = false;
                                    cx.notify();
                                }));
                            if active { b.primary() } else { b.ghost() }
                        }),
                    )),
            )
            // 4. Quick RX Color swatches
            .child(
                v_flex()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(rem_px(10.))
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "终端颜色(统一): {}",
                                serial_rx_color_label(active_rx_hex)
                            )),
                    )
                    .child(h_flex().gap_1().flex_wrap().children(
                        SERIAL_RX_COLOR_PRESETS.iter().enumerate().map(|(ix, preset)| {
                            let selected = active_rx_hex == preset.hex;
                            let target_hex = preset.hex;
                            let swatch: Hsla =
                                preset.hex.map(|h| rgb(h).into()).unwrap_or(theme.foreground);
                            div()
                                .id(("ctx-rx-col", id_base + ix))
                                .w(rem_px(18.))
                                .h(rem_px(18.))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(swatch)
                                .border_2()
                                .border_color(if selected {
                                    sem.info
                                } else {
                                    theme.border
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_rx_text_color(target_hex, cx);
                                        this.context_menu_open = false;
                                        cx.notify();
                                    }),
                                )
                        }),
                    )),
            )
            // 5. Clear screen
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new(("ctx-clear", id_base))
                            .w_full()
                            .xsmall()
                            .danger()
                            .label("清空接收区 (清屏)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_session_logs();
                                this.backend.notify_info("已清空当前会话接收区");
                                cx.notify();
                            })),
                    ),
            );

        deferred(
            anchored()
                .position(pos)
                .snap_to_window_with_margin(px(8.))
                .child(menu_card),
        )
        .with_priority(2)
        .into_any_element()
    }

    #[inline(never)]
    pub(crate) fn render_log_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let term_is_dark = theme.mode.is_dark() || self.force_dark_terminal;
        let sem = SemanticColors::for_theme(term_is_dark);
        let (log_bg, card_bg, log_fg, muted_fg, border): (Hsla, Hsla, Hsla, Hsla, Hsla) =
            if self.force_dark_terminal && !theme.mode.is_dark() {
                (
                    rgb(0x0b1120).into(),
                    rgb(0x131c31).into(),
                    rgb(0xe2e8f0).into(),
                    rgb(0x94a3b8).into(),
                    rgb(0x1e293b).into(),
                )
            } else {
                (
                    theme.background,
                    theme.secondary,
                    theme.foreground,
                    theme.muted_foreground,
                    theme.border,
                )
            };

        let mono_font = theme.mono_font_family.clone();
        let mono_px = mono_font_size(cx);
        let mono_f = f32::from(mono_px);
        let seq_font_px = px((mono_f * 0.86).max(9.5));
        let row_min_h = px((mono_f * 1.45).max(17.0));

        let hex_mode = self.hex_mode;
        let show_timestamp = self.show_timestamp;
        let word_wrap = self.word_wrap;
        let tab_id = self.tab_id;
        let id_base = self.tab_id * 100;

        let filter_raw = self.filter_input.read(cx).value().to_string();
        let logs_arc = self.get_cached_filtered_logs(&filter_raw);
        let visible_count = logs_arc.len();
        let max_seq = logs_arc.last().map(|e| e.seq_id).unwrap_or(9999);
        let seq_digits = max_seq.max(9999).to_string().len();
        let seq_col_w = px(mono_f * (seq_digits as f32 * 0.66 + 1.0));

        if word_wrap {
            self.sync_wrap_list_state(visible_count, &filter_raw);
        }

        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let prev_scrolled = self.last_scrolled_seq.load(Ordering::Relaxed);
        if self.auto_scroll
            && !self.paused
            && visible_count > 0
            && filter_raw.is_empty()
            && cur_seq != prev_scrolled
        {
            self.last_scrolled_seq.store(cur_seq, Ordering::Relaxed);
            if word_wrap {
                self.wrap_list_state
                    .scroll_to_reveal_item(visible_count - 1);
            } else {
                self.log_scroll_handle
                    .scroll_to_item(visible_count - 1, ScrollStrategy::Bottom);
            }
        }

        let hl_rules = self.compiled_highlights.clone();
        let search_query = filter_raw.clone();
        let search_regex_arc: Option<Arc<Regex>> = if self.regex_filter && !filter_raw.is_empty() {
            Regex::new(&format!("(?i){}", filter_raw)).ok().map(Arc::new)
        } else {
            None
        };
        let selected_seq_range = self.selected_seq_range;
        let pane_entity = cx.entity().downgrade();
        let active_match_idx = if !filter_raw.is_empty() && visible_count > 0 {
            Some(self.search_match_idx % visible_count)
        } else {
            None
        };
        let list_logs = Arc::clone(&logs_arc);
        let ansi_color_enabled = self.ansi_color_enabled;
        let term_fg: Hsla = self
            .rx_text_color_hex
            .map(|h| rgb(h).into())
            .unwrap_or(log_fg);
        let term_meta_fg: Hsla = self
            .rx_text_color_hex
            .map(|h| Hsla::from(rgb(h)).opacity(0.68))
            .unwrap_or(muted_fg);

        let render_row = move |line_no: usize| {
            let entry = &list_logs[line_no];
            let entry_seq = entry.seq_id;
            // Unified CRT terminal monochrome text color across RX, TX, SYS (open/close port), and ERR
            let row_default_fg: Hsla = term_fg;
            let badge_color: Hsla = match entry.direction {
                "RX" => sem.success,
                "TX" => sem.info,
                "ERR" => sem.danger,
                _ => term_meta_fg,
            };
            let hl_color = match_compiled_highlight_color(&entry.text, &hl_rules);
            let is_search_focus = active_match_idx == Some(line_no);
            let is_selected = is_seq_in_range(entry_seq, selected_seq_range);
            let pane_row = pane_entity.clone();
            let pane_ctx = pane_entity.clone();

            let row = h_flex()
                .id(("ser-log-row", tab_id * 10_000_000 + (entry_seq as usize % 9_999_999)))
                .w_full()
                .min_h(row_min_h)
                .px_2p5()
                .py_0p5()
                .gap_2()
                .items_start()
                .cursor_pointer()
                .font_family(mono_font.clone())
                .text_size(mono_px)
                .text_color(row_default_fg)
                .when(is_search_focus, |this| this.bg(sem.warning.opacity(0.22)))
                .when(!is_search_focus && is_selected, |this| {
                    this.bg(sem.info.opacity(0.18))
                })
                .when(!is_search_focus && !is_selected, |this| {
                    if let Some(hc) = hl_color {
                        this.bg(hc.opacity(0.10)).border_l_2().border_color(hc)
                    } else {
                        this
                    }
                })
                .hover(|s| s.bg(card_bg))
                .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let pos = ev.position;
                    let _ = pane_ctx.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
                        if !is_seq_in_range(entry_seq, pane.selected_seq_range) {
                            pane.selected_seq_range = Some((entry_seq, entry_seq));
                        }
                        pane.context_menu_open = true;
                        pane.context_menu_pos = pos;
                        pane.context_menu_seq = Some(entry_seq);
                        cx.notify();
                    });
                })
                .on_click(move |ev, window, cx| {
                    let shift = ev.modifiers().shift;
                    let _ = pane_row.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
                        pane.context_menu_open = false;
                        pane.context_menu_seq = None;
                        if shift {
                            let anchor = pane
                                .selected_seq_range
                                .map(|(a, _)| a)
                                .unwrap_or(entry_seq);
                            pane.selected_seq_range = Some((anchor, entry_seq));
                        } else {
                            pane.selected_seq_range = Some((entry_seq, entry_seq));
                        }
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .w(seq_col_w)
                        .text_size(seq_font_px)
                        .text_color(term_meta_fg)
                        .child(format!("{:0width$}", entry_seq, width = seq_digits)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .rounded_sm()
                        .bg(badge_color.opacity(0.18))
                        .text_color(badge_color)
                        .font_semibold()
                        .child(entry.direction),
                )
                .when(show_timestamp && entry.timestamp_ms > 0, |this| {
                    let hms = format_hms_ms(entry.timestamp_ms);
                    let ts_label = match entry.delta_ms {
                        Some(dt) => format!("[{} +{}ms]", hms, dt),
                        None => format!("[{}]", hms),
                    };
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_color(term_meta_fg)
                            .child(ts_label),
                    )
                });

            if hex_mode && !entry.raw.is_empty() {
                let mut hex_div = div()
                    .flex_1()
                    .min_w_0()
                    .text_color(row_default_fg)
                    .child(format_hex_bytes(&entry.raw));
                if !word_wrap {
                    hex_div = hex_div.whitespace_nowrap().overflow_hidden();
                }
                row.child(hex_div)
            } else if !ansi_color_enabled {
                let plain = strip_ansi(&entry.text);
                let pieces = split_search_highlights(
                    &plain,
                    &search_query,
                    search_regex_arc.as_deref(),
                );
                let match_bg: Hsla = sem.warning.opacity(0.38);
                let mut line_box = h_flex().flex_1().min_w_0().children(pieces.into_iter().map(
                    move |(seg, is_hit)| {
                        let mut el = div().child(seg);
                        if let Some(hc) = hl_color {
                            el = el.text_color(hc);
                        } else {
                            el = el.text_color(row_default_fg);
                        }
                        if is_hit {
                            el = el.bg(match_bg).px_0p5().rounded_xs().font_bold();
                        }
                        el
                    },
                ));
                if word_wrap {
                    line_box = line_box.flex_wrap();
                } else {
                    line_box = line_box.whitespace_nowrap().overflow_hidden();
                }
                row.child(line_box)
            } else {
                let spans = parse_ansi_spans_themed(&entry.text, term_is_dark);
                let match_bg: Hsla = sem.warning.opacity(0.38);
                let mut line_box =
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .children(spans.into_iter().flat_map(|sp| {
                            let pieces = split_search_highlights(
                                &sp.text,
                                &search_query,
                                search_regex_arc.as_deref(),
                            );
                            let fg_opt = sp.fg;
                            let bg_opt = sp.bg;
                            let bold = sp.bold;
                            pieces.into_iter().map(move |(seg, is_hit)| {
                                let mut el = div().child(seg);
                                if let Some(fg) = fg_opt {
                                    el = el.text_color(fg);
                                } else if let Some(hc) = hl_color {
                                    el = el.text_color(hc);
                                } else {
                                    el = el.text_color(row_default_fg);
                                }
                                if is_hit {
                                    el = el.bg(match_bg).px_0p5().rounded_xs().font_bold();
                                } else if let Some(bg_c) = bg_opt {
                                    el = el.bg(bg_c).px_0p5().rounded_xs();
                                }
                                if bold {
                                    el = el.font_bold();
                                }
                                el
                            })
                        }));
                if word_wrap {
                    line_box = line_box.flex_wrap();
                } else {
                    line_box = line_box.whitespace_nowrap().overflow_hidden();
                }
                row.child(line_box)
            }
        };

        let show_jump_bottom = (!self.auto_scroll || self.paused) && visible_count > 0;
        let scroll_body: gpui::AnyElement = if word_wrap {
            let render_wrap_item = render_row.clone();
            list(self.wrap_list_state.clone(), move |ix, _window, _cx| {
                render_wrap_item(ix).into_any_element()
            })
            .flex_1()
            .size_full()
            .into_any_element()
        } else {
            uniform_list(
                ("ser-log-list", self.tab_id),
                visible_count,
                move |range, _window, _cx| range.map(&render_row).collect(),
            )
            .flex_1()
            .size_full()
            .track_scroll(self.log_scroll_handle.clone())
            .into_any_element()
        };

        let _ = border;
        v_flex()
            .relative()
            .flex_1()
            .size_full()
            .bg(log_bg)
            .track_focus(&self.log_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.log_focus);
                    if this.context_menu_open {
                        this.context_menu_open = false;
                        this.context_menu_seq = None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.log_focus);
                    this.context_menu_open = true;
                    this.context_menu_pos = ev.position;
                    this.context_menu_seq = None;
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.control && ev.keystroke.key.eq_ignore_ascii_case("c") {
                    if this.selected_seq_range.is_some() {
                        this.copy_selected_logs(false, false, cx);
                    } else {
                        this.copy_all_logs(false, false, cx);
                    }
                    cx.stop_propagation();
                } else if ev.keystroke.modifiers.control
                    && ev.keystroke.key.eq_ignore_ascii_case("a")
                {
                    this.select_all_visible_logs(cx);
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape"
                    && (this.context_menu_open
                        || this.context_menu_seq.is_some()
                        || this.selected_seq_range.is_some())
                {
                    this.context_menu_open = false;
                    this.context_menu_seq = None;
                    this.selected_seq_range = None;
                    cx.notify();
                }
            }))
            .child(scroll_body)
            .when(self.context_menu_open, |this| {
                this.child(self.render_receive_context_menu(cx))
            })
            .when(show_jump_bottom, |this| {
                this.child(
                    div()
                        .absolute()
                        .right_4()
                        .bottom_3()
                        .child(
                            Button::new(("jump-bot", id_base))
                                .xsmall()
                                .primary()
                                .label(if self.paused {
                                    "↓ 解除冻结并滚底"
                                } else {
                                    "↓ 回到底部"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.paused = false;
                                    this.frozen_logs.clear();
                                    this.auto_scroll = true;
                                    let flt = this.filter_input.read(cx).value().to_string();
                                    let len = this.get_cached_filtered_logs(&flt).len();
                                    if len > 0 {
                                        if this.word_wrap {
                                            this.sync_wrap_list_state(len, &flt);
                                            this.wrap_list_state.scroll_to_reveal_item(len - 1);
                                        } else {
                                            this.log_scroll_handle
                                                .scroll_to_item(len - 1, ScrollStrategy::Bottom);
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}
