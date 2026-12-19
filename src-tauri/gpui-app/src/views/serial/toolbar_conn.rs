use super::pane::SerialSessionPane;
use super::types::{RightDrawer, SessionTransport};
use crate::i18n::tr;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    select::Select,
    ActiveTheme as _, Disableable as _, IconName, Sizable as _,
};
use std::sync::atomic::Ordering;

impl SerialSessionPane {
    pub(crate) fn toggle_drawer(&mut self, target: RightDrawer, cx: &mut Context<Self>) {
        if self.drawer == target {
            self.drawer = RightDrawer::None;
        } else {
            self.drawer = target;
            if target != RightDrawer::None {
                self.last_drawer = target;
            }
        }
        self.persist_serial_prefs(cx);
        cx.notify();
    }

    pub(crate) fn toggle_drawer_collapse(&mut self, cx: &mut Context<Self>) {
        if self.drawer == RightDrawer::None {
            self.drawer = if self.last_drawer == RightDrawer::None {
                RightDrawer::ControlPad
            } else {
                self.last_drawer
            };
        } else {
            self.last_drawer = self.drawer;
            self.drawer = RightDrawer::None;
        }
        self.persist_serial_prefs(cx);
        cx.notify();
    }

    #[inline(never)]
    pub(crate) fn render_top_conn_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let card_bg = theme.secondary;
        let border = theme.border;
        let id_base = self.tab_id * 100;
        let connected = self.is_connected.load(Ordering::Acquire);
        let connecting = self.connecting_in_flight.load(Ordering::Acquire) && !connected;
        let current_is_dap = self
            .ports
            .get(self.selected_port_idx)
            .map(|p| p.is_daplink)
            .unwrap_or(false);

        h_flex()
            .w_full()
            .px_2p5()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .justify_between()
            .flex_wrap()
            .bg(card_bg)
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .when(self.transport == SessionTransport::Serial, |this| {
                        this.child(
                            div()
                                .w(rem_px(210.))
                                .child(Select::new(&self.port_select).xsmall()),
                        )
                        .child(
                            Button::new(("port-ref", id_base))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Redo2)
                                .disabled(self.port_refreshing)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh_ports(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .w(rem_px(126.))
                                .child(Select::new(&self.baud_select).xsmall()),
                        )
                        .when(self.baud_custom_mode, |this| {
                            this.child(
                                div()
                                    .w(rem_px(98.))
                                    .child(Input::new(&self.custom_baud_input).xsmall()),
                            )
                        })
                        .child(
                            div()
                                .w(rem_px(76.))
                                .child(Select::new(&self.data_bits_select).xsmall()),
                        )
                        .child(
                            div()
                                .w(rem_px(76.))
                                .child(Select::new(&self.framing_select).xsmall()),
                        )
                        .child(
                            div()
                                .w(rem_px(96.))
                                .child(Select::new(&self.flow_select).xsmall()),
                        )
                    })
                    .when(self.transport != SessionTransport::Serial, |this| {
                        let peers_cnt = self.net_peer_count.load(Ordering::Relaxed);
                        let sid_opt = *self.net_session_id.lock().unwrap();
                        let active_peers = sid_opt
                            .map(|sid| self.backend.network.list_peers(sid))
                            .unwrap_or_default();
                        let active_target_peer = self.target_tcp_peer.clone();
                        this.child(
                            Button::new(("net-mode", id_base))
                                .xsmall()
                                .label(format!("协议: {}", self.transport.label()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.disconnect_if_open();
                                    this.target_tcp_peer = None;
                                    this.transport = this.transport.next_net();
                                    this.transport_atomic
                                        .store(this.transport as u8, Ordering::Release);
                                    let ep = if this.transport == SessionTransport::Rtt
                                        && this.rtt_use_tcp
                                    {
                                        "127.0.0.1:19021"
                                    } else {
                                        this.transport.default_endpoint()
                                    };
                                    this.net_addr_input
                                        .update(cx, |inp, cx| inp.set_value(ep, window, cx));
                                    cx.notify();
                                })),
                        )
                        .when(self.transport == SessionTransport::Rtt, |el| {
                            el.child(
                                Button::new(("rtt-kind", id_base))
                                    .xsmall()
                                    .ghost()
                                    .label(if self.rtt_use_tcp {
                                        "模式: TCP RTT"
                                    } else {
                                        "模式: 原生 SWD"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.disconnect_if_open();
                                        this.rtt_use_tcp = !this.rtt_use_tcp;
                                        if this.rtt_use_tcp {
                                            this.net_addr_input.update(cx, |inp, cx| {
                                                inp.set_value("127.0.0.1:19021", window, cx);
                                            });
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(!self.rtt_use_tcp, |sub| {
                                sub.child(
                                    div()
                                        .w(rem_px(114.))
                                        .child(Input::new(&self.rtt_ram_start_input).xsmall()),
                                )
                                .child(
                                    div()
                                        .w(rem_px(84.))
                                        .child(Input::new(&self.rtt_ram_size_input).xsmall()),
                                )
                            })
                            .when(self.rtt_use_tcp, |sub| {
                                sub.child(
                                    div()
                                        .w(rem_px(168.))
                                        .child(Input::new(&self.net_addr_input).xsmall()),
                                )
                            })
                        })
                        .when(self.transport != SessionTransport::Rtt, |el| {
                            el.child(
                                div()
                                    .w(rem_px(168.))
                                    .child(Input::new(&self.net_addr_input).xsmall()),
                            )
                        })
                        .when(self.transport == SessionTransport::Udp, |el| {
                            el.child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child("→"),
                            )
                            .child(
                                div()
                                    .w(rem_px(168.))
                                    .child(Input::new(&self.udp_target_input).xsmall()),
                            )
                        })
                        .when(
                            self.transport == SessionTransport::TcpServer && connected,
                            |el| {
                                let target_lbl = match &active_target_peer {
                                    Some(p) => format!("单播: {}", p),
                                    None => format!(
                                        "广播 ({} 客户端)",
                                        peers_cnt.max(active_peers.len())
                                    ),
                                };
                                el.child(
                                    Button::new(("tcp-peer-cyc", id_base))
                                        .xsmall()
                                        .label(target_lbl)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let Some(sid) = *this.net_session_id.lock().unwrap()
                                            else {
                                                return;
                                            };
                                            let peers = this.backend.network.list_peers(sid);
                                            if peers.is_empty() {
                                                this.target_tcp_peer = None;
                                            } else {
                                                this.target_tcp_peer = match &this.target_tcp_peer {
                                                    None => Some(peers[0].clone()),
                                                    Some(cur) => {
                                                        let idx =
                                                            peers.iter().position(|p| p == cur);
                                                        match idx {
                                                            Some(i) if i + 1 < peers.len() => {
                                                                Some(peers[i + 1].clone())
                                                            }
                                                            _ => None,
                                                        }
                                                    }
                                                };
                                            }
                                            cx.notify();
                                        })),
                                )
                                .when_some(active_target_peer, |sub, peer_to_kick| {
                                    sub.child(
                                        Button::new(("tcp-peer-kick", id_base))
                                            .xsmall()
                                            .danger()
                                            .label("踢出")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(sid) =
                                                    *this.net_session_id.lock().unwrap()
                                                {
                                                    match this
                                                        .backend
                                                        .network
                                                        .kick_peer(sid, peer_to_kick.clone())
                                                    {
                                                        Ok(()) => {
                                                            this.target_tcp_peer = None;
                                                            this.backend.notify_info(format!(
                                                                "已断开客户端 {}",
                                                                peer_to_kick
                                                            ));
                                                        }
                                                        Err(e) => this.backend.notify_warn(e),
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                            },
                        )
                    })
                    .child(if connecting {
                        Button::new(("ser-tog", id_base))
                            .xsmall()
                            .warning()
                            .label("连接中... (取消)")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                    } else if connected {
                        Button::new(("ser-tog", id_base))
                            .xsmall()
                            .danger()
                            .label(if self.transport == SessionTransport::Serial {
                                tr(self.locale, "disconnect")
                            } else {
                                "断开"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                    } else {
                        Button::new(("ser-tog", id_base))
                            .xsmall()
                            .primary()
                            .label(if self.transport == SessionTransport::Serial {
                                tr(self.locale, "connect")
                            } else {
                                "连接 / 监听"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_connection(cx)))
                    })
                    .when(self.transport == SessionTransport::Serial, |this| {
                        this.child(div().w(rem_px(1.)).h(rem_px(16.)).bg(border))
                            .child({
                                let b = Button::new(("dtr", id_base))
                                    .xsmall()
                                    .disabled(!connected)
                                    .label(if connected && self.dtr { "DTR:1" } else { "DTR:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let want = !this.dtr;
                                        if let Some(port) =
                                            this.leased_serial_port.lock().unwrap().clone()
                                        {
                                            match this.backend.serial.set_dtr(&port, want) {
                                                Ok(()) => this.dtr = want,
                                                Err(e) => {
                                                    this.status_msg = Some(e.clone());
                                                    this.backend.notify_error(e);
                                                }
                                            }
                                        }
                                        cx.notify();
                                    }));
                                if connected && self.dtr { b.primary() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new(("rts", id_base))
                                    .xsmall()
                                    .disabled(!connected)
                                    .label(if connected && self.rts { "RTS:1" } else { "RTS:0" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let want = !this.rts;
                                        if let Some(port) =
                                            this.leased_serial_port.lock().unwrap().clone()
                                        {
                                            match this.backend.serial.set_rts(&port, want) {
                                                Ok(()) => this.rts = want,
                                                Err(e) => {
                                                    this.status_msg = Some(e.clone());
                                                    this.backend.notify_error(e);
                                                }
                                            }
                                        }
                                        cx.notify();
                                    }));
                                if connected && self.rts { b.primary() } else { b.ghost() }
                            })
                            .child(
                                Button::new(("rst", id_base))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!connected || !current_is_dap)
                                    .label("复位")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.trigger_reset(false, cx)),
                                    ),
                            )
                            .child(
                                Button::new(("boot", id_base))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!connected || !current_is_dap)
                                    .label("BOOT")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.trigger_reset(true, cx)),
                                    ),
                            )
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .children(
                        [
                            ("drw-ctl", "控件", RightDrawer::ControlPad),
                            ("drw-pro", "协议", RightDrawer::Protocol),
                            ("drw-cmd", "命令组", RightDrawer::CommandGroup),
                            ("drw-trg", "触发器", RightDrawer::Triggers),
                            ("drw-mb", "Modbus", RightDrawer::Modbus),
                            ("drw-ing", "ING烧录", RightDrawer::IngFlash),
                        ]
                        .into_iter()
                        .map(|(bid, lbl, target)| {
                            let active = self.drawer == target;
                            let b = Button::new((bid, id_base))
                                .xsmall()
                                .label(lbl)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_drawer(target, cx);
                                }));
                            if active { b.primary() } else { b.ghost() }
                        }),
                    ),
            )
            .into_any_element()
    }
}
