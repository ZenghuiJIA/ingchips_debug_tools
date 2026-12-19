use super::pane::SerialSessionPane;
use super::store::LogEntry;
use super::types::{RightDrawer, SessionTransport, SplitMode};
use crate::i18n::Locale;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Bounds, Context, Entity, Pixels, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{AppConfig, DesktopBackend};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) struct SessionTabItem {
    pub id: usize,
    pub alias: Option<String>,
    pub pane: Entity<SerialSessionPane>,
    pub is_connected: Arc<AtomicBool>,
    pub logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
}

pub struct SerialTerminalView {
    pub(crate) backend: DesktopBackend,
    pub locale: Locale,
    pub(crate) tabs: Vec<SessionTabItem>,
    pub(crate) next_tab_id: usize,
    pub(crate) active_tab_id: usize,
    pub(crate) secondary_tab_id: Option<usize>,
    pub(crate) split_mode: SplitMode,
    pub(crate) split_ratio: f32,
    pub(crate) is_dragging_split: bool,
    pub(crate) workspace_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    pub(crate) mcp_shared: bool,
    pub(crate) editing_alias: bool,
    pub(crate) alias_input: Entity<InputState>,
    pub(crate) _subscriptions: Vec<Subscription>,
}

impl SerialTerminalView {
    pub fn new(
        backend: DesktopBackend,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let alias_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入标签别名后按 Enter 确认 (留空恢复默认)...")
        });
        let alias_sub = cx.subscribe_in(
            &alias_input,
            window,
            |this, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let val = input.read(cx).value().trim().to_string();
                    this.apply_active_alias(val, cx);
                }
            },
        );
        let cfg = backend.config.get();
        let init_drawer = RightDrawer::from_config_str(&cfg.serial_drawer);
        let init_ratio = cfg.serial_split_ratio.clamp(0.20, 0.80);
        let saved_split = SplitMode::from_config_str(&cfg.serial_split_mode);
        let mcp_shared = backend.bridge.is_mcp_shared();

        let mut this = Self {
            backend,
            locale,
            tabs: Vec::new(),
            next_tab_id: 1,
            active_tab_id: 1,
            secondary_tab_id: None,
            split_mode: SplitMode::Single,
            split_ratio: init_ratio,
            is_dragging_split: false,
            workspace_bounds: Arc::new(Mutex::new(None)),
            mcp_shared,
            editing_alias: false,
            alias_input,
            _subscriptions: vec![alias_sub],
        };
        this.add_tab(init_drawer, window, cx);
        if !cfg!(test) && saved_split != SplitMode::Single {
            this.set_split_mode(saved_split, window, cx);
        }
        this
    }

    pub(crate) fn persist_workspace_split(&self) {
        if cfg!(test) {
            return;
        }
        let mode_str = self.split_mode.as_config_str().to_string();
        let ratio = self.split_ratio.clamp(0.20, 0.80);
        self.backend.config.update(move |cfg| {
            cfg.serial_split_mode = mode_str;
            cfg.serial_split_ratio = ratio;
        });
    }

    pub(crate) fn apply_active_alias(&mut self, val: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == self.active_tab_id) {
            tab.alias = if val.is_empty() {
                None
            } else {
                Some(val.clone())
            };
        }
        self.editing_alias = false;
        self.backend.notify_success(if val.is_empty() {
            "已恢复默认串口标签名".to_string()
        } else {
            format!("已重命名当前标签为「{}」", val)
        });
        cx.notify();
    }

    pub fn add_tab(
        &mut self,
        default_drawer: RightDrawer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.add_tab_with_transport(SessionTransport::Serial, default_drawer, window, cx)
    }

    pub fn add_tab_with_transport(
        &mut self,
        transport: SessionTransport,
        default_drawer: RightDrawer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let preferred_port_idx = self.tabs.len();
        let is_connected = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(256)));
        let pane = cx.new(|cx| {
            SerialSessionPane::new(
                id,
                self.backend.clone(),
                self.locale,
                transport,
                preferred_port_idx,
                default_drawer,
                Arc::clone(&is_connected),
                Arc::clone(&logs),
                window,
                cx,
            )
        });
        self.tabs.push(SessionTabItem {
            id,
            alias: None,
            pane,
            is_connected,
            logs,
        });
        self.active_tab_id = id;
        cx.notify();
        id
    }

    pub fn close_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        if let Some(pos) = self.tabs.iter().position(|t| t.id == id) {
            let item = self.tabs.remove(pos);
            item.pane.update(cx, |p, _| p.disconnect_if_open());
            if self.active_tab_id == id {
                self.active_tab_id = self.tabs[pos.min(self.tabs.len() - 1)].id;
            }
            if self.secondary_tab_id == Some(id) {
                self.secondary_tab_id = self
                    .tabs
                    .iter()
                    .find(|t| t.id != self.active_tab_id)
                    .map(|t| t.id);
            }
            if self.tabs.len() < 2 {
                self.split_mode = SplitMode::Single;
                self.persist_workspace_split();
            }
            cx.notify();
        }
    }

    pub fn set_split_mode(
        &mut self,
        mode: SplitMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode != SplitMode::Single && self.tabs.len() < 2 {
            let prev_active = self.active_tab_id;
            let new_id = self.add_tab(RightDrawer::None, window, cx);
            self.active_tab_id = prev_active;
            self.secondary_tab_id = Some(new_id);
        }
        self.split_mode = mode;
        if mode != SplitMode::Single {
            let valid = self
                .secondary_tab_id
                .map(|sid| sid != self.active_tab_id && self.tabs.iter().any(|t| t.id == sid))
                .unwrap_or(false);
            if !valid {
                self.secondary_tab_id = self
                    .tabs
                    .iter()
                    .find(|t| t.id != self.active_tab_id)
                    .map(|t| t.id)
                    .or_else(|| self.tabs.first().map(|t| t.id));
            }
        }
        self.persist_workspace_split();
        cx.notify();
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn split_mode(&self) -> SplitMode {
        self.split_mode
    }

    pub fn set_locale(&mut self, locale: Locale, cx: &mut Context<Self>) {
        self.locale = locale;
        for tab in &self.tabs {
            tab.pane.update(cx, |p, cx| {
                p.set_locale(locale);
                cx.notify();
            });
        }
    }

    pub fn is_connected(&self) -> bool {
        self.tabs
            .iter()
            .any(|t| t.is_connected.load(Ordering::Relaxed))
    }

    pub fn log_count(&self) -> usize {
        self.tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
            .map(|t| t.logs.lock().unwrap().len())
            .unwrap_or(0)
    }

    pub fn inject_demo_rx(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
        {
            tab.pane.update(cx, |p, cx| p.inject_demo_rx(cx));
        }
    }

    pub fn send_payload(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
        {
            tab.pane.update(cx, |p, cx| p.send_payload(text, cx));
        }
    }

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.pane.update(cx, |p, cx| p.reload_from_config(cfg, cx));
        }
        cx.notify();
    }

    pub fn active_connection_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.is_connected.load(Ordering::Relaxed))
            .count()
    }

    pub fn focus_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
        {
            tab.pane
                .update(cx, |p, cx| p.focus_filter_input(window, cx));
        }
    }

    pub(crate) fn render_secondary_header(
        &self,
        tab_headers: &[(usize, String, bool, bool)],
        ratio: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let pct = (ratio * 100.0).round() as u32;

        h_flex()
            .w_full()
            .px_2p5()
            .py_1()
            .gap_2()
            .items_center()
            .justify_between()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(rem_px(10.5))
                            .font_semibold()
                            .text_color(sem.info)
                            .child("副屏会话:"),
                    )
                    .children(tab_headers.iter().map(|(tid, label, _, _)| {
                        let id = *tid;
                        let selected = self.secondary_tab_id == Some(id);
                        div()
                            .id(("sec-pick", id))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected { sem.info } else { theme.border })
                            .bg(if selected {
                                sem.info.opacity(0.16)
                            } else {
                                theme.background
                            })
                            .text_size(rem_px(10.5))
                            .text_color(if selected {
                                sem.info
                            } else {
                                theme.muted_foreground
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.secondary_tab_id = Some(id);
                                cx.notify();
                            }))
                            .child(label.clone())
                    })),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("split-ratio-btn")
                            .xsmall()
                            .ghost()
                            .label(format!("比例 {}/{} (重置)", pct, 100 - pct))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.split_ratio = 0.50;
                                this.persist_workspace_split();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("close-split-btn")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_split_mode(SplitMode::Single, window, cx);
                            })),
                    ),
            )
    }
}
