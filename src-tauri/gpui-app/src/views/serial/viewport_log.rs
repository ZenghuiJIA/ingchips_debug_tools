use super::pane::SerialSessionPane;
use super::store::{collect_selected_entries, is_seq_in_range, LogEntry};
use super::types::{
    format_hms_ms, match_compiled_highlight_color, match_log_filter, split_search_highlights,
};
use crate::theme::SemanticColors;
use crate::typography::mono_font_size;
use crate::views::ansi::{parse_ansi_spans_themed, strip_ansi};
use gpui::{
    div, list, prelude::*, px, rgb, uniform_list, ClipboardItem, Context, Hsla, KeyDownEvent,
    MouseButton, ScrollStrategy,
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
        let mut guard = self.wrap_synced_state.lock().unwrap();
        let (prev_seq, ref prev_flt, prev_re, prev_paused, prev_len) = *guard;
        if prev_seq == cur_seq
            && prev_flt == filter_raw
            && prev_re == use_regex
            && prev_paused == paused
            && prev_len == visible_count
        {
            return;
        }

        let filter_changed = prev_seq == usize::MAX
            || prev_flt != filter_raw
            || prev_re != use_regex
            || prev_paused != paused;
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
            visible_count,
        );
    }

    pub(crate) fn copy_selected_logs(
        &self,
        with_ts: bool,
        force_hex: bool,
        cx: &mut Context<Self>,
    ) {
        let rows = self.cached_filtered_logs.lock().unwrap().clone();
        let selected = collect_selected_entries(&rows, self.selected_seq_range);
        if selected.is_empty() {
            return;
        }
        let count = selected.len();
        let joined = selected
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
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        self.backend
            .notify_info(format!("已复制 {} 行选中日志（基于唯一序号精准锁定）", count));
    }

    pub(crate) fn get_cached_filtered_logs(&self, filter_raw: &str) -> Arc<Vec<Arc<LogEntry>>> {
        let cur_seq = self.log_seq.load(Ordering::Relaxed);
        let use_regex = self.regex_filter;
        let paused = self.paused;
        let want_key = (cur_seq, filter_raw.to_string(), use_regex, paused);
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
                .filter(|e| match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        } else {
            self.logs
                .lock()
                .unwrap()
                .iter()
                .filter(|e| match_log_filter(&e.text, filter_raw, use_regex, compiled_re.as_ref()))
                .cloned()
                .collect()
        };
        let arc = Arc::new(filtered);
        *self.cached_filtered_logs.lock().unwrap() = Arc::clone(&arc);
        *self.cached_filter_key.lock().unwrap() = want_key;
        arc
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
        let ctx_row_entry = self
            .context_menu_seq
            .and_then(|target_seq| logs_arc.iter().find(|e| e.seq_id == target_seq).cloned());

        let render_row = move |line_no: usize| {
            let entry = &list_logs[line_no];
            let entry_seq = entry.seq_id;
            let badge_color: Hsla = match entry.direction {
                "RX" => sem.success,
                "TX" => sem.info,
                "ERR" => sem.danger,
                _ => muted_fg,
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
                .text_color(log_fg)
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
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    let _ = pane_ctx.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
                        if !is_seq_in_range(entry_seq, pane.selected_seq_range) {
                            pane.selected_seq_range = Some((entry_seq, entry_seq));
                        }
                        pane.context_menu_seq = Some(entry_seq);
                        cx.notify();
                    });
                })
                .on_click(move |ev, window, cx| {
                    let shift = ev.modifiers().shift;
                    let _ = pane_row.update(cx, |pane, cx| {
                        window.focus(&pane.log_focus);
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
                        .text_color(muted_fg)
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
                    this.child(div().flex_shrink_0().text_color(muted_fg).child(ts_label))
                });

            if hex_mode && !entry.raw.is_empty() {
                let mut hex_div = div().flex_1().min_w_0().child(format_hex_bytes(&entry.raw));
                if !word_wrap {
                    hex_div = hex_div.whitespace_nowrap().overflow_hidden();
                }
                row.child(hex_div)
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

        v_flex()
            .relative()
            .flex_1()
            .size_full()
            .bg(log_bg)
            .track_focus(&self.log_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.control && ev.keystroke.key.eq_ignore_ascii_case("c") {
                    if this.selected_seq_range.is_some() {
                        this.copy_selected_logs(false, false, cx);
                        cx.stop_propagation();
                    }
                } else if ev.keystroke.key == "escape"
                    && (this.context_menu_seq.is_some() || this.selected_seq_range.is_some())
                {
                    this.context_menu_seq = None;
                    this.selected_seq_range = None;
                    cx.notify();
                }
            }))
            .when_some(ctx_row_entry, |this, entry| {
                let raw_txt = strip_ansi(entry.text.trim_end());
                let filter_seed: String =
                    raw_txt.split_whitespace().next().unwrap_or("").to_string();
                let has_raw = !entry.raw.is_empty();
                let target_seq = entry.seq_id;
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .bg(card_bg)
                        .border_b_1()
                        .border_color(border)
                        .child(
                            Tag::info()
                                .xsmall()
                                .child(format!("序号 #{:04} 右键操作", target_seq)),
                        )
                        .child(
                            Button::new(("ctx-cp-raw", id_base))
                                .xsmall()
                                .primary()
                                .label("复制纯文本 (Ctrl+C)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selected_logs(false, false, cx);
                                    this.context_menu_seq = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("ctx-cp-ts", id_base))
                                .xsmall()
                                .label("复制带时间戳")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selected_logs(true, false, cx);
                                    this.context_menu_seq = None;
                                    cx.notify();
                                })),
                        )
                        .when(has_raw, |el| {
                            el.child(
                                Button::new(("ctx-cp-hex", id_base))
                                    .xsmall()
                                    .label("复制 HEX")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_selected_logs(false, true, cx);
                                        this.context_menu_seq = None;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(!filter_seed.is_empty(), |el| {
                            el.child(
                                Button::new(("ctx-flt", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label("按此词过滤")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.filter_input.update(cx, |inp, cx| {
                                            inp.set_value(filter_seed.clone(), window, cx);
                                        });
                                        this.context_menu_seq = None;
                                        this.selected_seq_range = Some((target_seq, target_seq));
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new(("ctx-close", id_base))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.context_menu_seq = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(scroll_body)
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
