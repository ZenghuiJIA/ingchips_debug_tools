use crate::i18n::Locale;
use gpui::{
    canvas, div, point, prelude::*, px, rgb, Context, Hsla, PathBuilder, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    dsp::{compute_fft, measure_waveform},
    BackendEvent, DesktopBackend,
};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_POINTS: usize = 300;
const CHANNEL_COLORS: [u32; 5] = [0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e, 0xa855f7];

#[derive(Debug, Clone)]
pub struct ChannelSeries {
    pub name: String,
    pub color: Hsla,
    pub visible: bool,
    pub values: VecDeque<f64>,
}

impl ChannelSeries {
    fn new(name: impl Into<String>, color_hex: u32) -> Self {
        Self {
            name: name.into(),
            color: rgb(color_hex).into(),
            visible: true,
            values: VecDeque::with_capacity(MAX_POINTS),
        }
    }

    fn push(&mut self, v: f64) {
        if self.values.len() >= MAX_POINTS {
            self.values.pop_front();
        }
        self.values.push_back(v);
    }

    fn min_max(&self) -> (f64, f64) {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for &v in &self.values {
            if v < min {
                min = v;
            }
            if v > max {
                max = v;
            }
        }
        if !min.is_finite() {
            (-1.0, 1.0)
        } else {
            (min, max)
        }
    }
}

pub struct WaveformPlotterView {
    _backend: DesktopBackend,
    pub locale: Locale,
    channels: Arc<Mutex<Vec<ChannelSeries>>>,
    paused: bool,
    sim_running: bool,
    sim_tick: u64,
    auto_scale: bool,
    protocol_idx: usize,
    _sub_id: u64,
}

impl WaveformPlotterView {
    pub fn new(backend: DesktopBackend, locale: Locale, cx: &mut Context<Self>) -> Self {
        let channels = Arc::new(Mutex::new(vec![
            ChannelSeries::new("CH1_Sin", CHANNEL_COLORS[0]),
            ChannelSeries::new("CH2_Cos", CHANNEL_COLORS[1]),
            ChannelSeries::new("CH3_Tri", CHANNEL_COLORS[2]),
        ]));

        {
            let mut chs = channels.lock().unwrap();
            for i in 0..140 {
                let t = i as f64 / 50.0;
                chs[0].push((2.0 * PI * 2.0 * t).sin() * 10.0);
                chs[1].push((2.0 * PI * 2.0 * t).cos() * 8.0);
                let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
                chs[2].push(tri);
            }
        }

        let ch_ref = Arc::clone(&channels);
        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                let mut chs = ch_ref.lock().unwrap();
                for pt in &wp.points {
                    if let Some(existing) = chs.iter_mut().find(|c| c.name == pt.channel) {
                        existing.push(pt.value);
                    } else {
                        let color = CHANNEL_COLORS[chs.len() % CHANNEL_COLORS.len()];
                        let mut c = ChannelSeries::new(pt.channel.clone(), color);
                        c.push(pt.value);
                        chs.push(c);
                    }
                }
            }
        });

        let _ = cx;
        Self {
            _backend: backend,
            locale,
            channels,
            paused: false,
            sim_running: false,
            sim_tick: 140,
            auto_scale: true,
            protocol_idx: 0,
            _sub_id: sub_id,
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn channel_count(&self) -> usize {
        self.channels.lock().unwrap().len()
    }

    pub fn step_simulation(&mut self) {
        if self.paused {
            return;
        }
        self.sim_tick += 1;
        let t = self.sim_tick as f64 / 50.0;
        let mut chs = self.channels.lock().unwrap();
        if chs.len() >= 3 {
            chs[0].push((2.0 * PI * 2.0 * t).sin() * 10.0);
            chs[1].push((2.0 * PI * 2.0 * t).cos() * 8.0);
            let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
            chs[2].push(tri);
        }
    }

    fn toggle_simulation(&mut self, cx: &mut Context<Self>) {
        self.sim_running = !self.sim_running;
        if self.sim_running {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                    let keep_going = this
                        .update(cx, |view, cx| {
                            if !view.sim_running {
                                return false;
                            }
                            view.step_simulation();
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }
}

impl Render for WaveformPlotterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let protocols = ["Auto (CSV/KV/JSON)", "FireWater", "JustFloat Binary", "Custom Binary"];

        let snapshot: Vec<ChannelSeries> = self.channels.lock().unwrap().clone();

        let (y_min, y_max) = if self.auto_scale {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for ch in snapshot.iter().filter(|c| c.visible) {
                let (cmin, cmax) = ch.min_max();
                if cmin < lo {
                    lo = cmin;
                }
                if cmax > hi {
                    hi = cmax;
                }
            }
            if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
                (-12.0, 12.0)
            } else {
                let pad = (hi - lo) * 0.12;
                (lo - pad, hi + pad)
            }
        } else {
            (-15.0, 15.0)
        };

        let primary_ch = snapshot.iter().find(|c| c.visible && !c.values.is_empty());
        let (vpp_str, rms_str, mean_str, fft_str) = if let Some(ch) = primary_ch {
            let slice: Vec<f64> = ch.values.iter().copied().collect();
            let stats = measure_waveform(&slice);
            let fft = compute_fft(&slice, 50.0);
            (
                stats.as_ref().map(|s| format!("{:.2}", s.peak_to_peak)).unwrap_or_else(|| "--".into()),
                stats.as_ref().map(|s| format!("{:.2}", s.rms)).unwrap_or_else(|| "--".into()),
                stats.as_ref().map(|s| format!("{:.2}", s.mean)).unwrap_or_else(|| "--".into()),
                fft.map(|f| format!("{:.2} Hz", f.peak_frequency_hz)).unwrap_or_else(|| "--".into()),
            )
        } else {
            ("--".into(), "--".into(), "--".into(), "--".into())
        };

        let paint_channels = snapshot.clone();
        let grid_color = border.opacity(0.45);
        let zero_axis_color = muted_fg.opacity(0.45);
        let y_mid = (y_min + y_max) * 0.5;

        v_flex()
            .size_full()
            .bg(bg)
            // Top Oscilloscope Toolbar
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(card_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("wave-sim")
                                    .small()
                                    .primary()
                                    .label(if self.sim_running { "停止 50Hz 仿真" } else { "启动 50Hz 虚拟信号" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_simulation(cx))),
                            )
                            .child(
                                Button::new("wave-pause")
                                    .small()
                                    .label(if self.paused { "继续采样" } else { "暂停" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.paused = !this.paused;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("wave-scale")
                                    .small()
                                    .label(if self.auto_scale { "自适应 Y 轴" } else { "固定量程 ±15" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.auto_scale = !this.auto_scale;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("wave-proto")
                                    .small()
                                    .label(format!("协议: {}", protocols[self.protocol_idx]))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.protocol_idx = (this.protocol_idx + 1) % 4;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("wave-clear")
                                    .small()
                                    .ghost()
                                    .label("清空波形")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        for ch in this.channels.lock().unwrap().iter_mut() {
                                            ch.values.clear();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(Tag::info().small().child("GPU Canvas 60FPS")),
            )
            // 4 KPI Metric Cards
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .pt_3()
                    .gap_3()
                    .child(kpi_card("峰峰值 (Vpp)", vpp_str, rgb(0x10b981).into(), card_bg, border, muted_fg))
                    .child(kpi_card("有效值 (RMS)", rms_str, rgb(0x06b6d4).into(), card_bg, border, muted_fg))
                    .child(kpi_card("均值 (Mean)", mean_str, rgb(0xf59e0b).into(), card_bg, border, muted_fg))
                    .child(kpi_card("FFT 主频峰值", fft_str, rgb(0xa855f7).into(), card_bg, border, muted_fg)),
            )
            // Main Split Area: GPU Canvas + Channel Sidebar
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .p_3()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Oscilloscope Canvas with Y-axis tick overlay
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h_full()
                            .rounded_xl()
                            .border_1()
                            .border_color(border)
                            .bg(card_bg)
                            .overflow_hidden()
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, _, window, _cx| {
                                        let w = bounds.size.width;
                                        let h = bounds.size.height;
                                        if w <= px(10.) || h <= px(10.) {
                                            return;
                                        }
                                        for i in 1..6 {
                                            let y = bounds.origin.y + h * (i as f32 / 6.0);
                                            let mut pb = PathBuilder::stroke(px(1.0));
                                            pb.move_to(point(bounds.origin.x, y));
                                            pb.line_to(point(bounds.origin.x + w, y));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, grid_color);
                                            }
                                        }
                                        for i in 1..10 {
                                            let x = bounds.origin.x + w * (i as f32 / 10.0);
                                            let mut pb = PathBuilder::stroke(px(1.0));
                                            pb.move_to(point(x, bounds.origin.y));
                                            pb.line_to(point(x, bounds.origin.y + h));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, grid_color);
                                            }
                                        }

                                        let span = (y_max - y_min).max(1e-6);
                                        // Zero axis line if 0 is within range
                                        if y_min < 0.0 && y_max > 0.0 {
                                            let zero_ny = ((0.0 - y_min) / span) as f32;
                                            let zy = bounds.origin.y + h * (1.0 - zero_ny);
                                            let mut pb = PathBuilder::stroke(px(1.2));
                                            pb.move_to(point(bounds.origin.x, zy));
                                            pb.line_to(point(bounds.origin.x + w, zy));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, zero_axis_color);
                                            }
                                        }

                                        for ch in paint_channels.iter().filter(|c| c.visible && c.values.len() >= 2) {
                                            let mut pb = PathBuilder::stroke(px(2.2));
                                            let count = ch.values.len();
                                            for (i, &val) in ch.values.iter().enumerate() {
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
                                                window.paint_path(path, ch.color);
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            // Y-Axis Scale Labels Overlay
                            .child(
                                v_flex()
                                    .absolute()
                                    .top_2()
                                    .bottom_2()
                                    .left_2()
                                    .justify_between()
                                    .text_size(px(10.))
                                    .text_color(muted_fg)
                                    .child(format!("{:+.1}", y_max))
                                    .child(format!("{:+.1}", y_mid))
                                    .child(format!("{:+.1}", y_min)),
                            ),
                    )
                    // Right: Channel Cards Sidebar
                    .child(
                        v_flex()
                            .w(px(235.))
                            .h_full()
                            .gap_2()
                            .child(div().text_xs().font_bold().text_color(muted_fg).child("信号通道列表 (点击显隐)"))
                            .children(snapshot.iter().enumerate().map(|(idx, ch)| {
                                let (min, max) = ch.min_max();
                                let last = ch.values.back().copied().unwrap_or(0.0);
                                v_flex()
                                    .id(("ch-card", idx))
                                    .p_2p5()
                                    .gap_1()
                                    .rounded_lg()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if ch.visible { ch.color.opacity(0.6) } else { border })
                                    .bg(card_bg)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                            c.visible = !c.visible;
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(ch.color))
                                                    .child(div().text_xs().font_semibold().child(ch.name.clone())),
                                            )
                                            .child(Icon::new(if ch.visible { IconName::Eye } else { IconName::EyeOff }).xsmall().text_color(muted_fg)),
                                    )
                                    .child(
                                        div()
                                            .text_base()
                                            .font_bold()
                                            .text_color(if ch.visible { ch.color } else { muted_fg })
                                            .child(format!("{:+.3}", last)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(muted_fg)
                                            .child(format!("Min {:+.1}  ~  Max {:+.1}", min, max)),
                                    )
                            })),
                    ),
            )
    }
}

fn kpi_card(
    title: &'static str,
    val: String,
    accent: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted_fg: Hsla,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .px_3()
        .py_2()
        .gap_0p5()
        .rounded_lg()
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .child(div().text_size(px(10.5)).text_color(muted_fg).child(title))
        .child(div().text_sm().font_bold().text_color(accent).child(val))
}
