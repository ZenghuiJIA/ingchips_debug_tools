use super::types::{RightDrawer, SessionTransport, SplitMode};
use super::workspace::SerialTerminalView;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{
    canvas, div, prelude::*, relative, Context, MouseButton, MouseMoveEvent, MouseUpEvent, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl Render for SerialTerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;

        let connected_count = self
            .tabs
            .iter()
            .filter(|t| t.is_connected.load(Ordering::Relaxed))
            .count();
        let total_tabs = self.tabs.len();

        let primary_pane = self
            .tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
            .map(|t| t.pane.clone());

        let secondary_pane = self
            .secondary_tab_id
            .and_then(|sid| self.tabs.iter().find(|t| t.id == sid))
            .map(|t| t.pane.clone());

        let ratio = self.split_ratio;
        let tab_headers: Vec<(usize, String, bool, bool)> = self
            .tabs
            .iter()
            .map(|t| {
                let pane_ref = t.pane.read(cx);
                let lbl = t.alias.clone().unwrap_or_else(|| pane_ref.tab_label(cx));
                let conn = t.is_connected.load(Ordering::Acquire);
                let connecting = pane_ref.connecting_in_flight.load(Ordering::Acquire) && !conn;
                (t.id, lbl, conn, connecting)
            })
            .collect();

        let wb_capture = Arc::clone(&self.workspace_bounds);

        v_flex()
            .size_full()
            .bg(bg)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if !this.is_dragging_split || this.split_mode == SplitMode::Single {
                    return;
                }
                let measured = *this.workspace_bounds.lock().unwrap();
                let new_ratio = match this.split_mode {
                    SplitMode::Horizontal => {
                        if let Some(b) = measured {
                            let rel_x = f32::from(ev.position.x) - f32::from(b.origin.x);
                            let w = f32::from(b.size.width).max(1.0);
                            (rel_x / w).clamp(0.20, 0.80)
                        } else {
                            let vp = window.viewport_size();
                            (f32::from(ev.position.x) / f32::from(vp.width).max(1.0))
                                .clamp(0.20, 0.80)
                        }
                    }
                    SplitMode::Vertical => {
                        if let Some(b) = measured {
                            let rel_y = f32::from(ev.position.y) - f32::from(b.origin.y);
                            let h = f32::from(b.size.height).max(1.0);
                            (rel_y / h).clamp(0.20, 0.80)
                        } else {
                            let vp = window.viewport_size();
                            (f32::from(ev.position.y) / f32::from(vp.height).max(1.0))
                                .clamp(0.20, 0.80)
                        }
                    }
                    SplitMode::Single => 0.50,
                };
                this.split_ratio = new_ratio;
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.is_dragging_split {
                        this.is_dragging_split = false;
                        this.persist_workspace_split();
                        cx.notify();
                    }
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .pt_1()
                    .pb_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(card_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .id("serial-session-tabs")
                            .flex_1()
                            .gap_1()
                            .items_center()
                            .overflow_x_scroll()
                            .children(tab_headers.iter().map(|(tid, label, conn, connecting)| {
                                let id = *tid;
                                let active = self.active_tab_id == id;
                                let is_secondary = self.split_mode != SplitMode::Single
                                    && self.secondary_tab_id == Some(id);
                                let dot_color = if *conn {
                                    sem.success
                                } else if *connecting {
                                    sem.warning
                                } else {
                                    muted_fg
                                };
                                h_flex()
                                    .id(("stab", id))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px_2p5()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if active {
                                        sem.success
                                    } else if is_secondary {
                                        sem.info
                                    } else {
                                        border
                                    })
                                    .bg(if active { bg } else { card_bg })
                                    .hover(|s| s.bg(theme.accent))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.active_tab_id = id;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(rem_px(7.))
                                            .h(rem_px(7.))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(if active {
                                                theme.foreground
                                            } else {
                                                muted_fg
                                            })
                                            .child(label.clone()),
                                    )
                                    .when(is_secondary, |this| {
                                        this.child(
                                            div()
                                                .text_size(rem_px(9.))
                                                .text_color(sem.info)
                                                .child("副屏"),
                                        )
                                    })
                                    .when(total_tabs > 1, |this| {
                                        this.child(
                                            Button::new(("stab-close", id))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.close_tab(id, cx);
                                                })),
                                        )
                                    })
                            }))
                            .child(
                                Button::new("add-serial-tab")
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .label("串口")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab(RightDrawer::None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("add-tcp-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("+TCP/UDP")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab_with_transport(
                                            SessionTransport::TcpClient,
                                            RightDrawer::None,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("add-rtt-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("+RTT")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_tab_with_transport(
                                            SessionTransport::Rtt,
                                            RightDrawer::None,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("rename-serial-tab")
                                    .xsmall()
                                    .ghost()
                                    .label("重命名")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.editing_alias = !this.editing_alias;
                                        if this.editing_alias {
                                            let cur = this
                                                .tabs
                                                .iter()
                                                .find(|t| t.id == this.active_tab_id)
                                                .and_then(|t| t.alias.clone())
                                                .unwrap_or_default();
                                            this.alias_input.update(cx, |st, cx| {
                                                st.set_value(cur, window, cx);
                                                st.focus(window, cx);
                                            });
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                h_flex()
                                    .p_0p5()
                                    .gap_0p5()
                                    .rounded_md()
                                    .bg(bg)
                                    .border_1()
                                    .border_color(border)
                                    .child({
                                        let b = Button::new("split-single")
                                            .xsmall()
                                            .label("单屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(SplitMode::Single, window, cx);
                                            }));
                                        if self.split_mode == SplitMode::Single {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("split-h")
                                            .xsmall()
                                            .label("左右分屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(
                                                    SplitMode::Horizontal,
                                                    window,
                                                    cx,
                                                );
                                            }));
                                        if self.split_mode == SplitMode::Horizontal {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("split-v")
                                            .xsmall()
                                            .label("上下分屏")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.set_split_mode(
                                                    SplitMode::Vertical,
                                                    window,
                                                    cx,
                                                );
                                            }));
                                        if self.split_mode == SplitMode::Vertical {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .id("mcp-bridge-toggle")
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if self.mcp_shared {
                                        sem.success.opacity(0.45)
                                    } else {
                                        sem.warning.opacity(0.45)
                                    })
                                    .bg(if self.mcp_shared {
                                        sem.success.opacity(0.12)
                                    } else {
                                        sem.warning.opacity(0.12)
                                    })
                                    .text_size(rem_px(10.5))
                                    .font_semibold()
                                    .text_color(if self.mcp_shared {
                                        sem.success
                                    } else {
                                        sem.warning
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mcp_shared = !this.mcp_shared;
                                        this.backend.bridge.set_mcp_shared(this.mcp_shared);
                                        this.backend.notify_info(if this.mcp_shared {
                                            "已开启 MCP 串口共享桥：AI Agent 可协同读写当前已打开串口"
                                        } else {
                                            "已切换为独占锁定：拒绝外部 MCP 写入当前串口"
                                        });
                                        cx.notify();
                                    }))
                                    .child(if self.mcp_shared { "MCP 共享" } else { "独占锁定" }),
                            )
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .text_color(muted_fg)
                                    .child(format!("并发: {}/{}", connected_count, total_tabs)),
                            ),
                    ),
            )
            .when(self.editing_alias, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(card_bg)
                        .border_b_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted_fg).child("当前标签别名:"))
                        .child(
                            div()
                                .w(rem_px(240.))
                                .child(Input::new(&self.alias_input).xsmall()),
                        )
                        .child(
                            Button::new("alias-save")
                                .xsmall()
                                .primary()
                                .label("确定")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let val = this.alias_input.read(cx).value().trim().to_string();
                                    this.apply_active_alias(val, cx);
                                })),
                        )
                        .child(
                            Button::new("alias-cancel")
                                .xsmall()
                                .ghost()
                                .label("取消")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_alias = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        canvas(
                            move |bounds, _w, _cx| {
                                *wb_capture.lock().unwrap() = Some(bounds);
                            },
                            move |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(match self.split_mode {
                        SplitMode::Single => div()
                            .size_full()
                            .overflow_hidden()
                            .when_some(primary_pane, |this, pane| this.child(pane))
                            .into_any_element(),
                        SplitMode::Horizontal => div()
                            .flex()
                            .flex_row()
                            .size_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(relative(ratio))
                                    .h_full()
                                    .overflow_hidden()
                                    .border_r_1()
                                    .border_color(border)
                                    .when_some(primary_pane, |this, pane| this.child(pane)),
                            )
                            .child(
                                div()
                                    .id("h-splitter")
                                    .w(rem_px(6.))
                                    .h_full()
                                    .bg(if self.is_dragging_split {
                                        sem.success.opacity(0.45)
                                    } else {
                                        card_bg
                                    })
                                    .hover(move |s| s.bg(sem.success.opacity(0.3)))
                                    .cursor_col_resize()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.is_dragging_split = true;
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(rem_px(2.))
                                            .h(rem_px(36.))
                                            .rounded_full()
                                            .bg(if self.is_dragging_split {
                                                sem.success
                                            } else {
                                                muted_fg.opacity(0.6)
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .h_full()
                                    .overflow_hidden()
                                    .child(self.render_secondary_header(&tab_headers, ratio, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .w_full()
                                            .overflow_hidden()
                                            .when_some(secondary_pane, |this, pane| this.child(pane)),
                                    ),
                            )
                            .into_any_element(),
                        SplitMode::Vertical => v_flex()
                            .size_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .h(relative(ratio))
                                    .w_full()
                                    .overflow_hidden()
                                    .border_b_1()
                                    .border_color(border)
                                    .when_some(primary_pane, |this, pane| this.child(pane)),
                            )
                            .child(
                                div()
                                    .id("v-splitter")
                                    .h(rem_px(6.))
                                    .w_full()
                                    .bg(if self.is_dragging_split {
                                        sem.success.opacity(0.45)
                                    } else {
                                        card_bg
                                    })
                                    .hover(move |s| s.bg(sem.success.opacity(0.3)))
                                    .cursor_row_resize()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.is_dragging_split = true;
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .h(rem_px(2.))
                                            .w(rem_px(36.))
                                            .rounded_full()
                                            .bg(if self.is_dragging_split {
                                                sem.success
                                            } else {
                                                muted_fg.opacity(0.6)
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .w_full()
                                    .overflow_hidden()
                                    .child(self.render_secondary_header(&tab_headers, ratio, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .w_full()
                                            .overflow_hidden()
                                            .when_some(secondary_pane, |this, pane| this.child(pane)),
                                    ),
                            )
                            .into_any_element(),
                    }),
            )
    }
}
