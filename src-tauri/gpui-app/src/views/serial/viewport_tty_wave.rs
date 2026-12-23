use super::pane::SerialSessionPane;
use crate::theme::SemanticColors;
use crate::typography::{mono_font_size, rem_px};
use crate::views::ansi::{parse_ansi_spans_themed, strip_ansi};
use gpui::{
    canvas, div, point, prelude::*, px, rgb, uniform_list, ClipboardItem, Context, Hsla,
    KeyDownEvent, MouseButton, MouseDownEvent, PathBuilder, ScrollStrategy,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl SerialSessionPane {
    fn handle_tty_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        let shift = ev.keystroke.modifiers.shift;
        if key == "escape" && self.context_menu_open {
            self.context_menu_open = false;
            self.context_menu_seq = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ctrl && shift && key.eq_ignore_ascii_case("c") {
            self.copy_all_logs(false, false, cx);
            cx.stop_propagation();
            return;
        }
        if ctrl
            && matches!(
                key,
                "k" | "K" | "," | "f" | "F" | "=" | "+" | "-" | "0" | "1" | "2" | "3" | "4"
                    | "5" | "6" | "7" | "8" | "9"
            )
        {
            return;
        }
        cx.stop_propagation();
        if ctrl {
            match key {
                "c" => self.send_raw_bytes(&[0x03], cx),
                "d" => self.send_raw_bytes(&[0x04], cx),
                "z" => self.send_raw_bytes(&[0x1A], cx),
                "l" => {
                    self.tty_buffer.lock().unwrap().clear();
                    self.send_raw_bytes(&[0x0C], cx);
                }
                "v" => {
                    if let Some(clip) = cx.read_from_clipboard() {
                        if let Some(text) = clip.text() {
                            if !text.is_empty() {
                                self.send_raw_bytes(text.as_bytes(), cx);
                            }
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            "enter" => self.send_raw_bytes(b"\r", cx),
            "backspace" => self.send_raw_bytes(&[0x7F], cx),
            "tab" => self.send_raw_bytes(&[0x09], cx),
            "escape" => self.send_raw_bytes(&[0x1B], cx),
            "up" => self.send_raw_bytes(b"\x1b[A", cx),
            "down" => self.send_raw_bytes(b"\x1b[B", cx),
            "right" => self.send_raw_bytes(b"\x1b[C", cx),
            "left" => self.send_raw_bytes(b"\x1b[D", cx),
            "home" => self.send_raw_bytes(b"\x1b[H", cx),
            "end" => self.send_raw_bytes(b"\x1b[F", cx),
            "delete" => self.send_raw_bytes(b"\x1b[3~", cx),
            "pageup" => self.send_raw_bytes(b"\x1b[5~", cx),
            "pagedown" => self.send_raw_bytes(b"\x1b[6~", cx),
            "space" => self.send_raw_bytes(b" ", cx),
            _ => {
                if let Some(ref ch) = ev.keystroke.key_char {
                    if !ch.is_empty() {
                        self.send_raw_bytes(ch.as_bytes(), cx);
                    }
                } else if key.len() == 1 {
                    self.send_raw_bytes(key.as_bytes(), cx);
                }
            }
        }
    }

    #[inline(never)]
    pub(crate) fn render_tty_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let tty_is_dark = theme.mode.is_dark() || self.force_dark_terminal;
        let sem = SemanticColors::for_theme(tty_is_dark);
        let mono_font = theme.mono_font_family.clone();
        let mono_px = mono_font_size(cx);
        let row_h = px((f32::from(mono_px) * 1.42).max(16.0));
        let cursor_w = px((f32::from(mono_px) * 0.56).max(6.0));
        let cursor_h = px((f32::from(mono_px) * 1.05).max(12.0));
        let id_base = self.tab_id * 100;

        let (tty_bg, bar_bg, tty_fg, tty_border): (Hsla, Hsla, Hsla, Hsla) =
            if self.force_dark_terminal && !theme.mode.is_dark() {
                (
                    rgb(0x0b1120).into(),
                    rgb(0x0f172a).into(),
                    rgb(0xe2e8f0).into(),
                    rgb(0x1e293b).into(),
                )
            } else {
                (
                    theme.background,
                    theme.secondary,
                    theme.foreground,
                    theme.border,
                )
            };

        let connected = self.is_connected.load(Ordering::Acquire);
        let status_color = if connected { sem.success } else { sem.warning };
        let lines_snapshot: Vec<String> = self.tty_buffer.lock().unwrap().lines.clone();
        let line_count = lines_snapshot.len();
        let local_echo = self.local_echo;
        let ansi_color_enabled = self.ansi_color_enabled;
        let tty_text_fg: Hsla = self
            .rx_text_color_hex
            .map(|h| rgb(h).into())
            .unwrap_or(tty_fg);

        v_flex()
            .relative()
            .flex_1()
            .size_full()
            .bg(tty_bg)
            .track_focus(&self.tty_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_tty_key_down(ev, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.tty_focus);
                    if this.context_menu_open {
                        this.context_menu_open = false;
                        this.context_menu_seq = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.tty_focus);
                    this.context_menu_open = true;
                    this.context_menu_pos = ev.position;
                    this.context_menu_seq = None;
                    cx.notify();
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .bg(bar_bg)
                    .border_b_1()
                    .border_color(tty_border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(7.))
                                    .h(rem_px(7.))
                                    .rounded_full()
                                    .bg(status_color),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .font_semibold()
                                    .text_color(status_color)
                                    .child(if connected {
                                        "TTY 实时交互终端 · 已连接 (点击屏幕直接按键 · 支持 UTF-8/GBK 与 ANSI 彩色)"
                                    } else {
                                        "TTY 实时交互终端 · 当前未连接 (请先点击顶栏「连接」后再按键发送)"
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("tty-ctrlc", id_base))
                                    .xsmall()
                                    .danger()
                                    .disabled(!connected)
                                    .label("Ctrl+C")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_raw_bytes(&[0x03], cx);
                                    })),
                            )
                            .child(
                                Button::new(("tty-tab", id_base))
                                    .xsmall()
                                    .disabled(!connected)
                                    .label("Tab")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_raw_bytes(&[0x09], cx);
                                    })),
                            )
                            .child(
                                Button::new(("tty-esc", id_base))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!connected)
                                    .label("Esc")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_raw_bytes(&[0x1B], cx);
                                    })),
                            )
                            .child(
                                Button::new(("tty-up", id_base))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!connected)
                                    .label("↑")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_raw_bytes(b"\x1b[A", cx);
                                    })),
                            )
                            .child(
                                Button::new(("tty-dn", id_base))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!connected)
                                    .label("↓")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_raw_bytes(b"\x1b[B", cx);
                                    })),
                            )
                            .child({
                                let b = Button::new(("tty-echo", id_base))
                                    .xsmall()
                                    .label(if local_echo { "回显:开" } else { "回显:关" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.local_echo = !this.local_echo;
                                        cx.notify();
                                    }));
                                if local_echo { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new(("tty-copy", id_base))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制屏幕")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let text: String = this
                                            .tty_buffer
                                            .lock()
                                            .unwrap()
                                            .lines
                                            .iter()
                                            .map(|l| strip_ansi(l))
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                        this.backend.notify_success("已复制 TTY 终端屏幕纯文本");
                                    })),
                            )
                            .child(
                                Button::new(("tty-clr", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label("清屏")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.tty_buffer.lock().unwrap().clear();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child({
                let lines_arc = Arc::new(lines_snapshot);
                let prev_tty = self.last_tty_lines.swap(line_count, Ordering::Relaxed);
                if self.auto_scroll && line_count > 0 && line_count != prev_tty {
                    self.tty_scroll_handle
                        .scroll_to_item(line_count - 1, ScrollStrategy::Bottom);
                }
                uniform_list(
                    ("tty-screen-scroll", id_base),
                    line_count,
                    move |range, _window, _cx| {
                        range
                            .map(|idx| {
                                let line = &lines_arc[idx];
                                let is_last = idx + 1 == line_count;
                                let spans = if ansi_color_enabled {
                                    parse_ansi_spans_themed(line, tty_is_dark)
                                } else {
                                    vec![crate::views::ansi::AnsiSpan {
                                        text: crate::views::ansi::strip_ansi(line),
                                        fg: None,
                                        bg: None,
                                        bold: false,
                                        dim: false,
                                    }]
                                };
                                h_flex()
                                    .w_full()
                                    .px_3()
                                    .min_h(row_h)
                                    .items_center()
                                    .font_family(mono_font.clone())
                                    .text_size(mono_px)
                                    .text_color(tty_text_fg)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .children(spans.into_iter().map(|sp| {
                                        let mut el = div().child(sp.text);
                                        if let Some(fg) = sp.fg {
                                            el = el.text_color(fg);
                                        }
                                        if let Some(bg_c) = sp.bg {
                                            el = el.bg(bg_c).px_0p5().rounded_xs();
                                        }
                                        if sp.bold {
                                            el = el.font_bold();
                                        }
                                        el
                                    }))
                                    .when(is_last, |this| {
                                        this.child(
                                            div()
                                                .w(cursor_w)
                                                .h(cursor_h)
                                                .ml_0p5()
                                                .bg(status_color.opacity(0.85)),
                                        )
                                    })
                            })
                            .collect()
                    },
                )
                .flex_1()
                .size_full()
                .track_scroll(self.tty_scroll_handle.clone())
            })
            .when(self.context_menu_open, |this| {
                this.child(self.render_receive_context_menu(cx))
            })
            .into_any_element()
    }

    #[inline(never)]
    pub(crate) fn render_mini_waveform_dock(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let traces: Vec<(String, Hsla, Vec<f64>)> = self
            .mini_wave
            .lock()
            .unwrap()
            .iter()
            .map(|(n, c, q)| (n.clone(), *c, q.iter().copied().collect()))
            .collect();
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (_, _, vals) in &traces {
            for &v in vals {
                if v < lo {
                    lo = v;
                }
                if v > hi {
                    hi = v;
                }
            }
        }
        if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
            lo = -10.0;
            hi = 10.0;
        }
        let pad = (hi - lo) * 0.12;
        let y_min = lo - pad;
        let y_max = hi + pad;
        let legend = traces
            .iter()
            .map(|(n, c, v)| (*c, format!("{}={:+.2}", n, v.last().copied().unwrap_or(0.0))))
            .collect::<Vec<_>>();
        let grid_color = border.opacity(0.45);

        v_flex()
            .w_full()
            .h(rem_px(138.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(border)
            .bg(card_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.6))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .font_bold()
                                    .text_color(theme.primary)
                                    .child("同屏实时曲线 (遥测联动)"),
                            )
                            .children(legend.into_iter().map(|(col, label)| {
                                div()
                                    .font_family(mono.clone())
                                    .text_size(rem_px(10.))
                                    .text_color(col)
                                    .child(label)
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("mw-clr", self.tab_id))
                                    .xsmall()
                                    .ghost()
                                    .label("清曲线")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mini_wave.lock().unwrap().clear();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("mw-hide", self.tab_id))
                                    .xsmall()
                                    .ghost()
                                    .label("收起")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_mini_wave = false;
                                        this.persist_serial_prefs(cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        canvas(
                            move |_b, _w, _cx| {},
                            move |bounds, _, window, _cx| {
                                let w = bounds.size.width;
                                let h = bounds.size.height;
                                if w <= px(10.) || h <= px(10.) {
                                    return;
                                }
                                for i in 1..4 {
                                    let y = bounds.origin.y + h * (i as f32 / 4.0);
                                    let mut pb = PathBuilder::stroke(px(1.0));
                                    pb.move_to(point(bounds.origin.x, y));
                                    pb.line_to(point(bounds.origin.x + w, y));
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, grid_color);
                                    }
                                }
                                let span = (y_max - y_min).max(1e-6);
                                for (_, col, vals) in &traces {
                                    if vals.len() < 2 {
                                        continue;
                                    }
                                    let mut pb = PathBuilder::stroke(px(1.8));
                                    let count = vals.len();
                                    for (i, &val) in vals.iter().enumerate() {
                                        let nx = i as f32 / (count - 1).max(1) as f32;
                                        let ny = ((val - y_min) / span).clamp(0.0, 1.0) as f32;
                                        let pt = point(
                                            bounds.origin.x + w * nx,
                                            bounds.origin.y + h * (1.0 - ny),
                                        );
                                        if i == 0 {
                                            pb.move_to(pt);
                                        } else {
                                            pb.line_to(pt);
                                        }
                                    }
                                    if let Ok(path) = pb.build() {
                                        window.paint_path(path, *col);
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .when(self.mini_wave.lock().unwrap().is_empty(), |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("等待 CSV / KV / JSON / JustFloat / 自定义二进制协议遥测数据，或在「⚙ 选项」点击「注入仿真日志」"),
                        )
                    }),
            )
            .into_any_element()
    }
}
