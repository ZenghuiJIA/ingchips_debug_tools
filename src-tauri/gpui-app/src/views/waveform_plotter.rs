use crate::i18n::Locale;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, ClipboardItem, Context, Entity,
    Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels,
    ScrollDelta, ScrollWheelEvent, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    dsp::{compute_fft, measure_waveform},
    BackendEvent, DesktopBackend,
};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_POINTS: usize = 4000;
const MAX_CHANNELS: usize = 24;
const SAMPLE_RATE_HZ: f64 = 50.0;
const CHANNEL_COLORS: [u32; 8] = [
    0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e, 0xa855f7, 0x3b82f6, 0xec4899, 0x84cc16,
];

/// Configurable waveform UI refresh rate presets (20Hz .. Unlimited).
const REFRESH_PRESETS: [(&str, u64); 7] = [
    ("20Hz", 50),
    ("30Hz", 33),
    ("50Hz", 20),
    ("60Hz", 16),
    ("120Hz", 8),
    ("240Hz", 4),
    ("无限制", 1),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerMode {
    Off,
    Rising,
    Falling,
    SingleRising,
}

impl TriggerMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "触发: 关",
            Self::Rising => "触发: 上升沿 ↑",
            Self::Falling => "触发: 下降沿 ↓",
            Self::SingleRising => "触发: 单次 ↑",
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s {
            "触发: 上升沿 ↑" => Self::Rising,
            "触发: 下降沿 ↓" => Self::Falling,
            "触发: 单次 ↑" => Self::SingleRising,
            _ => Self::Off,
        }
    }
}

/// Find a trigger-aligned window start index so the triggering edge sits at ~25% of the view.
pub fn find_trigger_window_start(
    values: &VecDeque<f64>,
    visible_pts: usize,
    mode: TriggerMode,
    level: f64,
) -> Option<usize> {
    if mode == TriggerMode::Off || values.len() < 4 || visible_pts < 4 {
        return None;
    }
    let pre_trigger = visible_pts / 4;
    let post_trigger = visible_pts.saturating_sub(pre_trigger);
    if values.len() <= post_trigger + 1 {
        return None;
    }
    let scan_end = values.len().saturating_sub(post_trigger);
    let scan_start = pre_trigger.max(1);
    if scan_start >= scan_end {
        return None;
    }
    for i in (scan_start..scan_end).rev() {
        let prev = values[i - 1];
        let curr = values[i];
        let crossed = match mode {
            TriggerMode::Rising | TriggerMode::SingleRising => prev < level && curr >= level,
            TriggerMode::Falling => prev > level && curr <= level,
            TriggerMode::Off => false,
        };
        if crossed {
            return Some(i.saturating_sub(pre_trigger));
        }
    }
    None
}

/// Compute dual-cursor A/B delta metrics: (idx_a, idx_b, dt_ms, freq_hz, dy).
pub fn compute_cursor_delta(
    slice: &[f64],
    a_nx: f32,
    b_nx: f32,
    sample_rate_hz: f64,
) -> Option<(usize, usize, f64, f64, f64)> {
    if slice.len() < 2 {
        return None;
    }
    let last = slice.len() - 1;
    let ia = ((a_nx.clamp(0.0, 1.0) * last as f32).round() as usize).min(last);
    let ib = ((b_nx.clamp(0.0, 1.0) * last as f32).round() as usize).min(last);
    let ds = (ib as f64 - ia as f64).abs();
    let dt_sec = if sample_rate_hz > 0.0 {
        ds / sample_rate_hz
    } else {
        0.0
    };
    let dt_ms = dt_sec * 1000.0;
    let freq_hz = if dt_sec > 1e-9 { 1.0 / dt_sec } else { 0.0 };
    let dy = slice[ib] - slice[ia];
    Some((ia, ib, dt_ms, freq_hz, dy))
}

/// Peak-preserving Min-Max decimation so high-rate streams (up to 4000 pts @ 240Hz/Unlimited)
/// never stall GPU path tessellation while preserving every transient spike.
pub fn decimate_minmax(values: &[f64], max_buckets: usize) -> Vec<f64> {
    if values.len() <= max_buckets * 2 {
        return values.to_vec();
    }
    let mut out = Vec::with_capacity(max_buckets * 2);
    let step = values.len() as f64 / max_buckets as f64;
    for b in 0..max_buckets {
        let start = (b as f64 * step) as usize;
        let end = (((b + 1) as f64 * step) as usize)
            .min(values.len())
            .max(start + 1);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &v in &values[start..end] {
            if v < lo {
                lo = v;
            }
            if v > hi {
                hi = v;
            }
        }
        if lo.is_finite() && hi.is_finite() {
            out.push(lo);
            if (hi - lo).abs() > 1e-12 {
                out.push(hi);
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct ChannelSeries {
    pub name: String,
    pub color: Hsla,
    pub visible: bool,
    pub y_scale: f64,
    pub values: VecDeque<f64>,
}

impl ChannelSeries {
    fn new(name: impl Into<String>, color_hex: u32) -> Self {
        Self {
            name: name.into(),
            color: rgb(color_hex).into(),
            visible: true,
            y_scale: 1.0,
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
            let sv = v * self.y_scale;
            if sv < min {
                min = sv;
            }
            if sv > max {
                max = sv;
            }
        }
        if !min.is_finite() {
            (-1.0, 1.0)
        } else {
            (min, max)
        }
    }
}

#[derive(Clone)]
struct QuickPadAction {
    label: &'static str,
    cmd: &'static str,
}

const QUICK_PAD_ACTIONS: &[QuickPadAction] = &[
    QuickPadAction { label: "PWM=200", cmd: "PWM=200\r\n" },
    QuickPadAction { label: "PWM=500", cmd: "PWM=500\r\n" },
    QuickPadAction { label: "PWM=800", cmd: "PWM=800\r\n" },
    QuickPadAction { label: "KP=1.20", cmd: "KP=1.20\r\n" },
    QuickPadAction { label: "LED=1", cmd: "LED=1\r\n" },
    QuickPadAction { label: "LED=0", cmd: "LED=0\r\n" },
    QuickPadAction { label: "AT+VER", cmd: "AT+VER\r\n" },
];

pub struct WaveformPlotterView {
    backend: DesktopBackend,
    pub locale: Locale,
    channels: Arc<Mutex<Vec<ChannelSeries>>>,
    data_dirty: Arc<AtomicBool>,
    paused: bool,
    sim_running: bool,
    sim_tick: u64,
    auto_scale: bool,
    show_fft_spectrum: bool,
    stacked_mode: bool,
    show_quick_pad: bool,
    protocol_idx: usize,
    selected_dsp_ch: usize,
    window_points_idx: usize,
    refresh_rate_idx: Arc<AtomicU8>,
    // Oscilloscope zoom, pan, crosshair, dual cursors & edge trigger
    x_zoom: f64,
    y_zoom: f64,
    pan_offset_pts: usize,
    dragging: bool,
    drag_start_x: f32,
    drag_start_pan: usize,
    hover_nx: Option<f32>,
    cursor_mode: bool,
    cursor_a_nx: Option<f32>,
    cursor_b_nx: Option<f32>,
    next_cursor_is_b: bool,
    trigger_mode: TriggerMode,
    trigger_level: f64,
    trigger_armed: bool,
    last_canvas_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    win_select: Entity<SelectState<Vec<String>>>,
    fps_select: Entity<SelectState<Vec<String>>>,
    proto_select: Entity<SelectState<Vec<String>>>,
    trig_select: Entity<SelectState<Vec<String>>>,
    cached_kpi: (String, String, String, String),
    cached_fft_bins: Vec<(f64, f64)>,
    last_dsp_eval: Option<Instant>,
    _sub_id: u64,
    _subscriptions: Vec<Subscription>,
}

impl WaveformPlotterView {
    pub fn new(backend: DesktopBackend, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let channels = Arc::new(Mutex::new(vec![
            ChannelSeries::new("CH1_Sin", CHANNEL_COLORS[0]),
            ChannelSeries::new("CH2_Cos", CHANNEL_COLORS[1]),
            ChannelSeries::new("CH3_Tri", CHANNEL_COLORS[2]),
        ]));

        {
            let mut chs = channels.lock().unwrap();
            for i in 0..180 {
                let t = i as f64 / SAMPLE_RATE_HZ;
                chs[0].push((2.0 * PI * 2.0 * t).sin() * 10.0);
                chs[1].push((2.0 * PI * 2.0 * t).cos() * 8.0);
                let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
                chs[2].push(tri);
            }
        }

        let data_dirty = Arc::new(AtomicBool::new(false));
        let ch_ref = Arc::clone(&channels);
        let dirty_ref = Arc::clone(&data_dirty);
        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                let mut chs = ch_ref.lock().unwrap();
                for pt in &wp.points {
                    if let Some(existing) = chs.iter_mut().find(|c| c.name == pt.channel) {
                        existing.push(pt.value);
                    } else if chs.len() < MAX_CHANNELS {
                        let color = CHANNEL_COLORS[chs.len() % CHANNEL_COLORS.len()];
                        let mut c = ChannelSeries::new(pt.channel.clone(), color);
                        c.push(pt.value);
                        chs.push(c);
                    }
                }
                dirty_ref.store(true, Ordering::Release);
            }
        });

        let refresh_rate_idx = Arc::new(AtomicU8::new(3)); // Default 60Hz (16ms)
        let rate_ref = Arc::clone(&refresh_rate_idx);

        let win_items: Vec<String> = vec![
            "100 pts".into(),
            "300 pts".into(),
            "600 pts".into(),
            "1500 pts".into(),
            "3000 pts".into(),
        ];
        let win_select = cx.new(|cx| SelectState::new(win_items, Some(IndexPath::default().row(1)), window, cx));
        let fps_items: Vec<String> = REFRESH_PRESETS.iter().map(|(l, _)| (*l).to_string()).collect();
        let fps_select = cx.new(|cx| SelectState::new(fps_items, Some(IndexPath::default().row(3)), window, cx));
        let proto_items: Vec<String> = vec![
            "Auto (CSV/KV/JSON)".into(),
            "FireWater".into(),
            "JustFloat Binary".into(),
            "Custom Binary".into(),
        ];
        let proto_select = cx.new(|cx| SelectState::new(proto_items, Some(IndexPath::default().row(0)), window, cx));
        let trig_items: Vec<String> = vec![
            TriggerMode::Off.label().into(),
            TriggerMode::Rising.label().into(),
            TriggerMode::Falling.label().into(),
            TriggerMode::SingleRising.label().into(),
        ];
        let trig_select = cx.new(|cx| SelectState::new(trig_items, Some(IndexPath::default().row(0)), window, cx));

        let win_sub = cx.subscribe_in(&win_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.window_points_idx = match chosen.as_str() {
                    "100 pts" => 0,
                    "300 pts" => 1,
                    "600 pts" => 2,
                    "1500 pts" => 3,
                    _ => 4,
                };
                cx.notify();
            }
        });
        let fps_sub = cx.subscribe_in(&fps_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                if let Some(pos) = REFRESH_PRESETS.iter().position(|(l, _)| *l == chosen.as_str()) {
                    this.refresh_rate_idx.store(pos as u8, Ordering::Relaxed);
                }
                cx.notify();
            }
        });
        let proto_sub = cx.subscribe_in(&proto_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.protocol_idx = match chosen.as_str() {
                    "FireWater" => 1,
                    "JustFloat Binary" => 2,
                    "Custom Binary" => 3,
                    _ => 0,
                };
                cx.notify();
            }
        });
        let trig_sub = cx.subscribe_in(&trig_select, window, |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
            if let SelectEvent::Confirm(Some(chosen)) = ev {
                this.trigger_mode = TriggerMode::from_label(chosen);
                this.trigger_armed = this.trigger_mode == TriggerMode::SingleRising;
                if this.trigger_armed {
                    this.paused = false;
                }
                cx.notify();
            }
        });

        // Configurable refresh-rate wake-up loop (20Hz .. Unlimited)
        cx.spawn(async move |this, cx| {
            loop {
                let idx = (rate_ref.load(Ordering::Relaxed) as usize) % REFRESH_PRESETS.len();
                let ms = REFRESH_PRESETS[idx].1;
                cx.background_executor().timer(Duration::from_millis(ms)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.paused && view.data_dirty.swap(false, Ordering::AcqRel) {
                            view.check_single_shot_trigger();
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();

        Self {
            backend,
            locale,
            channels,
            data_dirty,
            paused: false,
            sim_running: false,
            sim_tick: 180,
            auto_scale: true,
            show_fft_spectrum: false,
            stacked_mode: false,
            show_quick_pad: false,
            protocol_idx: 0,
            selected_dsp_ch: 0,
            window_points_idx: 1, // 300 pts
            refresh_rate_idx,
            x_zoom: 1.0,
            y_zoom: 1.0,
            pan_offset_pts: 0,
            dragging: false,
            drag_start_x: 0.0,
            drag_start_pan: 0,
            hover_nx: None,
            cursor_mode: false,
            cursor_a_nx: None,
            cursor_b_nx: None,
            next_cursor_is_b: false,
            trigger_mode: TriggerMode::Off,
            trigger_level: 0.0,
            trigger_armed: false,
            last_canvas_bounds: Arc::new(Mutex::new(None)),
            win_select,
            fps_select,
            proto_select,
            trig_select,
            cached_kpi: ("--".into(), "--".into(), "--".into(), "--".into()),
            cached_fft_bins: Vec::new(),
            last_dsp_eval: None,
            _sub_id: sub_id,
            _subscriptions: vec![win_sub, fps_sub, proto_sub, trig_sub],
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn channel_count(&self) -> usize {
        self.channels.lock().unwrap().len()
    }

    fn effective_visible_pts(&self) -> usize {
        let window_sizes = [100usize, 300, 600, 1500, 3000];
        let base = window_sizes[self.window_points_idx % window_sizes.len()];
        ((base as f64) / self.x_zoom.clamp(0.5, 20.0)).round().clamp(16.0, MAX_POINTS as f64) as usize
    }

    fn check_single_shot_trigger(&mut self) {
        if self.trigger_mode != TriggerMode::SingleRising || !self.trigger_armed {
            return;
        }
        let vis_pts = self.effective_visible_pts();
        let chs = self.channels.lock().unwrap();
        if let Some(ch) = chs.get(self.selected_dsp_ch).or_else(|| chs.first()) {
            let n = ch.values.len();
            if n >= 2 {
                let prev = ch.values[n - 2] * ch.y_scale;
                let curr = ch.values[n - 1] * ch.y_scale;
                if prev < self.trigger_level && curr >= self.trigger_level
                    && find_trigger_window_start(&ch.values, vis_pts, TriggerMode::SingleRising, self.trigger_level).is_some()
                {
                    self.trigger_armed = false;
                    self.paused = true;
                    self.backend.notify_success(format!(
                        "单次上升沿触发已捕获 (阈值 {:+.2})",
                        self.trigger_level
                    ));
                }
            }
        }
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.x_zoom = 1.0;
        self.y_zoom = 1.0;
        self.pan_offset_pts = 0;
        self.cursor_a_nx = None;
        self.cursor_b_nx = None;
        self.next_cursor_is_b = false;
        cx.notify();
    }

    pub fn step_simulation(&mut self) {
        if self.paused {
            return;
        }
        self.sim_tick += 1;
        let t = self.sim_tick as f64 / SAMPLE_RATE_HZ;
        let mut chs = self.channels.lock().unwrap();
        if chs.len() >= 3 {
            chs[0].push((2.0 * PI * 2.0 * t).sin() * 10.0);
            chs[1].push((2.0 * PI * 2.0 * t).cos() * 8.0);
            let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
            chs[2].push(tri);
        }
        drop(chs);
        self.check_single_shot_trigger();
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

    fn map_pos_to_nx(&self, pos_x: Pixels) -> Option<f32> {
        let b = (*self.last_canvas_bounds.lock().unwrap())?;
        let w = f32::from(b.size.width);
        if w <= 2.0 {
            return None;
        }
        let rel = (f32::from(pos_x) - f32::from(b.origin.x)) / w;
        Some(rel.clamp(0.0, 1.0))
    }

    fn handle_canvas_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y) / 30.0,
        };
        if dy.abs() < 1e-4 {
            return;
        }
        let factor = if dy > 0.0 { 1.22 } else { 1.0 / 1.22 };
        if ev.modifiers.shift {
            self.y_zoom = (self.y_zoom * factor).clamp(0.25, 16.0);
        } else {
            self.x_zoom = (self.x_zoom * factor).clamp(0.5, 20.0);
        }
        cx.notify();
    }

    fn handle_canvas_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(nx) = self.map_pos_to_nx(ev.position.x) else {
            return;
        };
        if ev.button == MouseButton::Right {
            self.cursor_mode = true;
            self.cursor_b_nx = Some(nx);
            cx.notify();
            return;
        }
        if ev.click_count >= 2 {
            self.reset_view(cx);
            return;
        }
        if self.cursor_mode {
            if !self.next_cursor_is_b || self.cursor_a_nx.is_none() {
                self.cursor_a_nx = Some(nx);
                self.next_cursor_is_b = true;
            } else {
                self.cursor_b_nx = Some(nx);
                self.next_cursor_is_b = false;
            }
            cx.notify();
        } else {
            self.dragging = true;
            self.drag_start_x = f32::from(ev.position.x);
            self.drag_start_pan = self.pan_offset_pts;
            self.paused = true;
            cx.notify();
        }
    }

    fn handle_canvas_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let nx = self.map_pos_to_nx(ev.position.x);
        let mut changed = self.hover_nx != nx;
        self.hover_nx = nx;
        if self.dragging {
            if let Some(b) = *self.last_canvas_bounds.lock().unwrap() {
                let w = f32::from(b.size.width).max(1.0);
                let dx_px = f32::from(ev.position.x) - self.drag_start_x;
                let vis_pts = self.effective_visible_pts() as f64;
                let delta_pts = ((dx_px as f64 / w as f64) * vis_pts).round() as isize;
                let max_pan = self
                    .channels
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|c| c.values.len())
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(vis_pts as usize);
                let next_pan = (self.drag_start_pan as isize + delta_pts).clamp(0, max_pan as isize) as usize;
                if next_pan != self.pan_offset_pts {
                    self.pan_offset_pts = next_pan;
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn handle_canvas_mouse_up(&mut self, _ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.dragging {
            self.dragging = false;
            cx.notify();
        }
    }

    #[inline(never)]
    fn render_toolbar(
        &self,
        primary_name: &str,
        card_bg: Hsla,
        border: Hsla,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .bg(card_bg)
            .border_b_1()
            .border_color(border)
            // Row 1: Sampling, Scale, Presets, Export
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .items_center()
                            .child({
                                let b = Button::new("wave-sim")
                                    .small()
                                    .label(if self.sim_running { "停止 50Hz 仿真" } else { "启动 50Hz 仿真" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_simulation(cx)));
                                if self.sim_running { b.danger() } else { b.primary() }
                            })
                            .child({
                                let b = Button::new("wave-pause")
                                    .small()
                                    .label(if self.paused { "继续采样" } else { "暂停冻结" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.paused = !this.paused;
                                        if !this.paused {
                                            this.pan_offset_pts = 0;
                                        }
                                        cx.notify();
                                    }));
                                if self.paused { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new("wave-scale")
                                    .small()
                                    .label(if self.auto_scale { "自适应 Y" } else { "固定 ±15" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.auto_scale = !this.auto_scale;
                                        cx.notify();
                                    }));
                                if self.auto_scale { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new("wave-stacked")
                                    .small()
                                    .label(if self.stacked_mode { "分图模式" } else { "叠加模式" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stacked_mode = !this.stacked_mode;
                                        cx.notify();
                                    }));
                                if self.stacked_mode { b.primary() } else { b }
                            })
                            .child(div().w(px(96.)).child(Select::new(&self.win_select).small()))
                            .child(div().w(px(86.)).child(Select::new(&self.fps_select).small()))
                            .child(div().w(px(145.)).child(Select::new(&self.proto_select).small()))
                            .child({
                                let b = Button::new("wave-fft-mode")
                                    .small()
                                    .label(if self.show_fft_spectrum { "FFT 频谱" } else { "时域波形" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_fft_spectrum = !this.show_fft_spectrum;
                                        cx.notify();
                                    }));
                                if self.show_fft_spectrum { b.primary() } else { b }
                            })
                            .child(
                                Button::new("wave-export-csv")
                                    .small()
                                    .ghost()
                                    .label("CSV")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let max_len = chs.iter().map(|c| c.values.len()).max().unwrap_or(0);
                                        let mut csv = String::from("index");
                                        for c in &chs {
                                            csv.push(',');
                                            csv.push_str(&c.name);
                                        }
                                        csv.push('\n');
                                        for i in 0..max_len {
                                            csv.push_str(&i.to_string());
                                            for c in &chs {
                                                csv.push(',');
                                                if let Some(v) = c.values.get(i) {
                                                    csv.push_str(&format!("{:.6}", v));
                                                }
                                            }
                                            csv.push('\n');
                                        }
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("CSV Waveform", &["csv"])
                                                        .set_file_name("waveform_capture.csv")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, csv)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("波形 CSV 已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出 CSV 失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("wave-export-json")
                                    .small()
                                    .ghost()
                                    .label("JSON")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let payload = serde_json::json!({
                                            "sample_rate_hz": SAMPLE_RATE_HZ,
                                            "channels": chs.iter().map(|c| {
                                                let vals: Vec<f64> = c.values.iter().copied().collect();
                                                let stats = measure_waveform(&vals);
                                                serde_json::json!({
                                                    "name": c.name,
                                                    "count": vals.len(),
                                                    "vpp": stats.as_ref().map(|s| s.max - s.min),
                                                    "rms": stats.as_ref().map(|s| s.rms),
                                                    "mean": stats.as_ref().map(|s| s.mean),
                                                    "values": vals,
                                                })
                                            }).collect::<Vec<_>>()
                                        });
                                        let json_str = serde_json::to_string_pretty(&payload).unwrap_or_default();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("JSON Waveform", &["json"])
                                                        .set_file_name("waveform_capture.json")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, json_str)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("波形 JSON 已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出 JSON 失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("wave-export-fft")
                                    .small()
                                    .ghost()
                                    .label("FFT")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let target_vals: Vec<f64> = chs
                                            .get(this.selected_dsp_ch)
                                            .or_else(|| chs.first())
                                            .map(|c| c.values.iter().copied().collect())
                                            .unwrap_or_default();
                                        let Some(fft) = compute_fft(&target_vals, SAMPLE_RATE_HZ) else {
                                            this.backend.notify_warn("采样点不足，暂无 FFT 频谱可导出");
                                            return;
                                        };
                                        let mut csv = String::from("freq_hz,magnitude\n");
                                        for (f, m) in &fft.bins {
                                            csv.push_str(&format!("{:.4},{:.6}\n", f, m));
                                        }
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("FFT Spectrum CSV", &["csv"])
                                                        .set_file_name("fft_spectrum.csv")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, csv)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("FFT 频谱已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出 FFT 失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("wave-copy-kpi")
                                    .small()
                                    .ghost()
                                    .label("复制摘要")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let mut md = String::from("| Channel | Samples | Min | Max | Mean | Vpp | RMS |\n|---|---|---|---|---|---|---|\n");
                                        for c in &chs {
                                            let vals: Vec<f64> = c.values.iter().copied().collect();
                                            if let Some(s) = measure_waveform(&vals) {
                                                md.push_str(&format!(
                                                    "| {} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
                                                    c.name, vals.len(), s.min, s.max, s.mean, s.max - s.min, s.rms
                                                ));
                                            }
                                        }
                                        if let Some(c) = chs.get(this.selected_dsp_ch).or_else(|| chs.first()) {
                                            let vals: Vec<f64> = c.values.iter().copied().collect();
                                            if let Some(f) = compute_fft(&vals, SAMPLE_RATE_HZ) {
                                                md.push_str(&format!(
                                                    "\nFFT Peak ({}): {:.2} Hz (Mag {:.3})\n",
                                                    c.name, f.peak_frequency_hz, f.peak_magnitude
                                                ));
                                            }
                                        }
                                        cx.write_to_clipboard(ClipboardItem::new_string(md));
                                        this.backend.notify_success("已复制全通道 DSP/FFT 指标摘要 (Markdown)");
                                    })),
                            )
                            .child(
                                Button::new("wave-clear")
                                    .small()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        for ch in this.channels.lock().unwrap().iter_mut() {
                                            ch.values.clear();
                                        }
                                        this.pan_offset_pts = 0;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(Tag::secondary().small().child(format!("DSP: {}", primary_name))),
            )
            // Row 2: Oscilloscope Interactive Controls (Trigger, Cursors, Zoom, VOFA+ Quick Pad)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(border.opacity(0.6))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .items_center()
                            .child(div().w(px(138.)).child(Select::new(&self.trig_select).xsmall()))
                            .when(self.trigger_mode != TriggerMode::Off, |this| {
                                this.child(
                                    Button::new("trig-lvl-down")
                                        .xsmall()
                                        .ghost()
                                        .label("-1")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.trigger_level -= 1.0;
                                            cx.notify();
                                        })),
                                )
                                .child(Tag::warning().xsmall().child(format!("电平 {:+.1}", self.trigger_level)))
                                .child(
                                    Button::new("trig-lvl-up")
                                        .xsmall()
                                        .ghost()
                                        .label("+1")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.trigger_level += 1.0;
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(self.trigger_mode == TriggerMode::SingleRising, |this| {
                                this.child(
                                    Button::new("trig-rearm")
                                        .xsmall()
                                        .primary()
                                        .label(if self.trigger_armed { "待触发..." } else { "重新待命" })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.trigger_armed = true;
                                            this.paused = false;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child({
                                let b = Button::new("wave-cursor-mode")
                                    .xsmall()
                                    .label(if self.cursor_mode { "双游标 A/B (开)" } else { "拖拽平移 / 游标" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cursor_mode = !this.cursor_mode;
                                        cx.notify();
                                    }));
                                if self.cursor_mode { b.primary() } else { b }
                            })
                            .child(
                                Button::new("wave-zoom-reset")
                                    .xsmall()
                                    .ghost()
                                    .label(format!("复位 ({:.1}x / Y:{:.1}x)", self.x_zoom, self.y_zoom))
                                    .on_click(cx.listener(|this, _, _, cx| this.reset_view(cx))),
                            )
                            .child({
                                let b = Button::new("wave-quick-pad")
                                    .xsmall()
                                    .label(if self.show_quick_pad { "收起 VOFA+ 快捷调参" } else { "VOFA+ 快捷调参条" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_quick_pad = !this.show_quick_pad;
                                        cx.notify();
                                    }));
                                if self.show_quick_pad { b.primary() } else { b }
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(cx.theme().muted_foreground)
                            .child("滚轮缩放X · Shift+滚轮缩放Y · 左键拖拽平移 · 右键置游标B · 双击复位"),
                    ),
            )
    }

    #[inline(never)]
    fn render_quick_control_bar(&self, card_bg: Hsla, border: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let active_ports = self.backend.serial.active_ports();
        let target_port = active_ports.first().map(|(p, _)| p.clone());
        h_flex()
            .w_full()
            .px_3()
            .py_1p5()
            .gap_2()
            .flex_wrap()
            .items_center()
            .bg(card_bg)
            .border_t_1()
            .border_color(border)
            .child(
                Tag::info()
                    .xsmall()
                    .child(match &target_port {
                        Some(p) => format!("VOFA+ 联动串口: {}", p),
                        None => "未连接串口 (请先打开串口或 VCOM0)".into(),
                    }),
            )
            .children(QUICK_PAD_ACTIONS.iter().enumerate().map(|(idx, act)| {
                let port_opt = target_port.clone();
                let cmd = act.cmd;
                Button::new(("wave-qpad", idx))
                    .xsmall()
                    .label(act.label)
                    .on_click(cx.listener(move |this, _, _, _cx| {
                        let Some(port) = port_opt.as_deref() else {
                            this.backend.notify_warn("请先在串口终端打开物理串口或 VCOM0");
                            return;
                        };
                        match this.backend.serial.send(port, cmd.as_bytes()) {
                            Ok(_) => this.backend.notify_success(format!("已发送 {} → {}", cmd.trim(), port)),
                            Err(e) => this.backend.notify_error(e),
                        }
                    }))
            }))
    }

    #[inline(never)]
    fn render_channel_sidebar(
        &self,
        snapshot: &[ChannelSeries],
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: gpui::SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("wave-ch-scroll")
            .w(px(248.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_xs().font_bold().text_color(muted_fg).child("信号通道 (点击选 DSP · 眼睛显隐)"))
                    .children(snapshot.iter().enumerate().map(|(idx, ch)| {
                        let (min, max) = ch.min_max();
                        let last = ch.values.back().copied().unwrap_or(0.0) * ch.y_scale;
                        let is_dsp = idx == self.selected_dsp_ch;
                        v_flex()
                            .id(("ch-card", idx))
                            .p_2()
                            .gap_1()
                            .rounded_lg()
                            .cursor_pointer()
                            .overflow_hidden()
                            .border_1()
                            .border_color(if is_dsp {
                                ch.color
                            } else if ch.visible {
                                ch.color.opacity(0.45)
                            } else {
                                border
                            })
                            .bg(if is_dsp { ch.color.opacity(0.09) } else { card_bg })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_dsp_ch = idx;
                                this.last_dsp_eval = None;
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().w(px(8.)).h(px(8.)).flex_shrink_0().rounded_full().bg(ch.color))
                                            .child(div().truncate().text_xs().font_semibold().child(ch.name.clone()))
                                            .when(is_dsp, |this| this.child(Tag::info().xsmall().child("DSP"))),
                                    )
                                    .child(
                                        Button::new(("ch-eye", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(if ch.visible { IconName::Eye } else { IconName::EyeOff })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                    c.visible = !c.visible;
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_base()
                                            .font_bold()
                                            .text_color(if ch.visible { ch.color } else { muted_fg })
                                            .child(format!("{:+.3}", last)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_0p5()
                                            .child(
                                                Button::new(("ch-sdown", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("÷2")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            c.y_scale = (c.y_scale * 0.5).max(0.001);
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ch-sup", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("×2")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            c.y_scale = (c.y_scale * 2.0).min(1000.0);
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(10.0))
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(format!(
                                        "Min {:+.1} ~ Max {:+.1}{}",
                                        min,
                                        max,
                                        if (ch.y_scale - 1.0).abs() > 1e-4 {
                                            format!(" (×{:.2})", ch.y_scale)
                                        } else {
                                            String::new()
                                        }
                                    )),
                            )
                    })),
            )
    }
}

impl Render for WaveformPlotterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        let snapshot: Vec<ChannelSeries> = self.channels.lock().unwrap().clone();
        let vis_pts = self.effective_visible_pts();

        let primary_ch = snapshot
            .get(self.selected_dsp_ch)
            .filter(|c| !c.values.is_empty())
            .or_else(|| snapshot.iter().find(|c| c.visible && !c.values.is_empty()));
        let primary_name = primary_ch.map(|c| c.name.as_str()).unwrap_or("--");

        // Trigger window start anchor (if enabled and not manually panned)
        let trig_start = if self.pan_offset_pts == 0 {
            primary_ch.and_then(|c| {
                find_trigger_window_start(&c.values, vis_pts, self.trigger_mode, self.trigger_level)
            })
        } else {
            None
        };

        // Slice helper honoring zoom + pan + trigger anchor
        let slice_for = |ch: &ChannelSeries| -> Vec<f64> {
            let total = ch.values.len();
            if total == 0 {
                return Vec::new();
            }
            let start = if let Some(ts) = trig_start {
                ts.min(total.saturating_sub(vis_pts))
            } else {
                let end = total.saturating_sub(self.pan_offset_pts);
                end.saturating_sub(vis_pts)
            };
            let end = (start + vis_pts).min(total);
            ch.values
                .iter()
                .skip(start)
                .take(end.saturating_sub(start))
                .map(|&v| v * ch.y_scale)
                .collect()
        };

        let primary_slice: Vec<f64> = primary_ch.map(slice_for).unwrap_or_default();

        // Compute Y range (with Y-zoom centered on midpoint)
        let (raw_y_min, raw_y_max) = if self.auto_scale {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for ch in snapshot.iter().filter(|c| c.visible) {
                let sl = slice_for(ch);
                for &v in &sl {
                    if v < lo { lo = v; }
                    if v > hi { hi = v; }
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
        let y_mid = (raw_y_min + raw_y_max) * 0.5;
        let half_span = ((raw_y_max - raw_y_min) * 0.5 / self.y_zoom.clamp(0.25, 16.0)).max(1e-4);
        let (y_min, y_max) = (y_mid - half_span, y_mid + half_span);

        // Throttle DSP + Radix-2 FFT recomputation to ~8Hz
        let should_eval_dsp = self
            .last_dsp_eval
            .map_or(true, |t| t.elapsed() >= Duration::from_millis(120));
        if should_eval_dsp {
            if !primary_slice.is_empty() {
                let stats = measure_waveform(&primary_slice);
                let fft = compute_fft(&primary_slice, SAMPLE_RATE_HZ);
                self.cached_fft_bins = fft.as_ref().map(|f| f.bins.clone()).unwrap_or_default();
                self.cached_kpi = (
                    stats.as_ref().map(|s| format!("{:.2}", s.peak_to_peak)).unwrap_or_else(|| "--".into()),
                    stats.as_ref().map(|s| format!("{:.2}", s.rms)).unwrap_or_else(|| "--".into()),
                    stats.as_ref().map(|s| format!("{:.2}", s.mean)).unwrap_or_else(|| "--".into()),
                    fft.map(|f| format!("{:.2} Hz", f.peak_frequency_hz)).unwrap_or_else(|| "--".into()),
                );
            } else {
                self.cached_fft_bins.clear();
                self.cached_kpi = ("--".into(), "--".into(), "--".into(), "--".into());
            }
            self.last_dsp_eval = Some(Instant::now());
        }
        let (vpp_str, rms_str, mean_str, fft_str) = self.cached_kpi.clone();
        let fft_bins_snapshot = self.cached_fft_bins.clone();

        // Visible traces: (name, color, decimated_values, raw_slice_for_hover)
        let visible_slices: Vec<(String, Hsla, Vec<f64>)> = snapshot
            .iter()
            .filter(|c| c.visible)
            .map(|c| (c.name.clone(), c.color, slice_for(c)))
            .filter(|(_, _, sl)| sl.len() >= 2)
            .collect();

        // Crosshair hover readout string
        let hover_readout: Option<String> = self.hover_nx.and_then(|nx| {
            if visible_slices.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            for (name, _, sl) in visible_slices.iter().take(4) {
                let idx = ((nx * (sl.len() - 1) as f32).round() as usize).min(sl.len() - 1);
                parts.push(format!("{}={:+.2}", name, sl[idx]));
            }
            Some(parts.join("  "))
        });

        // Dual cursor A/B delta readout
        let cursor_delta_str: Option<String> = match (self.cursor_a_nx, self.cursor_b_nx) {
            (Some(a), Some(b)) => compute_cursor_delta(&primary_slice, a, b, SAMPLE_RATE_HZ).map(
                |(ia, ib, dt_ms, freq_hz, dy)| {
                    format!(
                        "游标 A:#{}  B:#{}  |  Δt = {:.1} ms ({:.2} Hz)  |  ΔY({}) = {:+.3}",
                        ia, ib, dt_ms, freq_hz, primary_name, dy
                    )
                },
            ),
            (Some(a), None) if !primary_slice.is_empty() => {
                let ia = ((a * (primary_slice.len() - 1) as f32).round() as usize)
                    .min(primary_slice.len() - 1);
                Some(format!(
                    "游标 A:#{} ({:+.3}) — 请再点击或右键放置游标 B",
                    ia, primary_slice[ia]
                ))
            }
            _ => None,
        };

        let paint_traces: Vec<(String, Hsla, Vec<f64>)> = visible_slices
            .into_iter()
            .map(|(n, col, sl)| (n, col, decimate_minmax(&sl, 600)))
            .collect();

        let grid_color = border.opacity(0.45);
        let zero_axis_color = muted_fg.opacity(0.45);
        let hover_nx = self.hover_nx;
        let cursor_a_nx = self.cursor_a_nx;
        let cursor_b_nx = self.cursor_b_nx;
        let stacked_mode = self.stacked_mode;
        let trig_mode = self.trigger_mode;
        let trig_level = self.trigger_level;
        let bounds_sink = Arc::clone(&self.last_canvas_bounds);

        v_flex()
            .size_full()
            .bg(bg)
            .child(self.render_toolbar(primary_name, card_bg, border, cx))
            // 4 KPI Metric Cards
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .pt_2()
                    .gap_2()
                    .child(kpi_card("峰峰值 (Vpp)", vpp_str, rgb(0x10b981).into(), card_bg, border, muted_fg))
                    .child(kpi_card("有效值 (RMS)", rms_str, rgb(0x06b6d4).into(), card_bg, border, muted_fg))
                    .child(kpi_card("均值 (Mean)", mean_str, rgb(0xf59e0b).into(), card_bg, border, muted_fg))
                    .child(kpi_card("FFT 主频峰值", fft_str.clone(), rgb(0xa855f7).into(), card_bg, border, muted_fg)),
            )
            // Dual-Cursor Delta Measurement Banner (visible when cursors active)
            .when_some(cursor_delta_str, |this, text| {
                this.child(
                    h_flex()
                        .mx_3()
                        .mt_2()
                        .px_3()
                        .py_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(Hsla::from(rgb(0x06b6d4)).opacity(0.5))
                        .bg(Hsla::from(rgb(0x06b6d4)).opacity(0.08))
                        .justify_between()
                        .items_center()
                        .child(div().font_family(mono.clone()).text_xs().font_semibold().child(text))
                        .child(
                            Button::new("clear-cursors")
                                .xsmall()
                                .ghost()
                                .label("清除游标")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cursor_a_nx = None;
                                    this.cursor_b_nx = None;
                                    this.next_cursor_is_b = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Main Split Area: GPU Canvas + Channel Sidebar
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .p_3()
                    .gap_3()
                    .overflow_hidden()
                    .child(if self.show_fft_spectrum {
                        let purple: Hsla = rgb(0xa855f7).into();
                        let emerald: Hsla = rgb(0x10b981).into();
                        let max_freq = fft_bins_snapshot.last().map(|(f, _)| *f).unwrap_or(25.0);
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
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
                                        if w <= px(10.) || h <= px(10.) || fft_bins_snapshot.is_empty() {
                                            return;
                                        }
                                        for i in 1..5 {
                                            let y = bounds.origin.y + h * (i as f32 / 5.0);
                                            let mut pb = PathBuilder::stroke(px(1.0));
                                            pb.move_to(point(bounds.origin.x, y));
                                            pb.line_to(point(bounds.origin.x + w, y));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, grid_color);
                                            }
                                        }
                                        let max_mag = fft_bins_snapshot
                                            .iter()
                                            .map(|(_, m)| *m)
                                            .fold(1e-6_f64, f64::max);
                                        let count = fft_bins_snapshot.len();
                                        let bar_step = w / count as f32;
                                        let bar_w = (bar_step * 0.72).max(px(2.0));
                                        let mut peak_idx = 0usize;
                                        let mut peak_m = 0.0;
                                        for (i, &(_, m)) in fft_bins_snapshot.iter().enumerate() {
                                            if m > peak_m {
                                                peak_m = m;
                                                peak_idx = i;
                                            }
                                        }
                                        for (i, &(_, mag)) in fft_bins_snapshot.iter().enumerate() {
                                            let norm = (mag / max_mag).clamp(0.0, 1.0) as f32;
                                            let bh = (h - px(24.)) * norm;
                                            let bx = bounds.origin.x + bar_step * i as f32;
                                            let by = bounds.origin.y + h - px(18.) - bh;
                                            let col = if i == peak_idx { emerald } else { purple.opacity(0.8) };
                                            window.paint_quad(fill(Bounds::new(point(bx, by), size(bar_w, bh)), col));
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                h_flex()
                                    .absolute()
                                    .bottom_1()
                                    .left_2()
                                    .right_2()
                                    .justify_between()
                                    .font_family(mono.clone())
                                    .text_size(px(10.))
                                    .text_color(muted_fg)
                                    .child("0.0 Hz")
                                    .child(format!("{:.1} Hz (Mid)", max_freq * 0.5))
                                    .child(format!("{:.1} Hz (Nyquist)", max_freq)),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top_2()
                                    .right_3()
                                    .child(Tag::primary().small().child(format!("Radix-2 FFT · Peak {}", fft_str))),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id("wave-time-canvas")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded_xl()
                            .border_1()
                            .border_color(border)
                            .bg(card_bg)
                            .overflow_hidden()
                            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                                this.handle_canvas_wheel(ev, cx);
                            }))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                this.handle_canvas_mouse_down(ev, cx);
                            }))
                            .on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                this.handle_canvas_mouse_down(ev, cx);
                            }))
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                this.handle_canvas_mouse_move(ev, cx);
                            }))
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                this.handle_canvas_mouse_up(ev, cx);
                            }))
                            .child(
                                canvas(
                                    move |bounds, _window, _cx| {
                                        *bounds_sink.lock().unwrap() = Some(bounds);
                                    },
                                    move |bounds, _, window, _cx| {
                                        let w = bounds.size.width;
                                        let h = bounds.size.height;
                                        if w <= px(10.) || h <= px(10.) {
                                            return;
                                        }
                                        // Vertical time grid lines
                                        for i in 1..10 {
                                            let x = bounds.origin.x + w * (i as f32 / 10.0);
                                            let mut pb = PathBuilder::stroke(px(1.0));
                                            pb.move_to(point(x, bounds.origin.y));
                                            pb.line_to(point(x, bounds.origin.y + h));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, grid_color);
                                            }
                                        }

                                        if stacked_mode && !paint_traces.is_empty() {
                                            let lanes = paint_traces.len().min(8);
                                            let lane_h = h / lanes as f32;
                                            for (li, (_name, color, values)) in paint_traces.iter().take(lanes).enumerate() {
                                                let lane_top = bounds.origin.y + lane_h * li as f32;
                                                if li > 0 {
                                                    let mut sep = PathBuilder::stroke(px(1.2));
                                                    sep.move_to(point(bounds.origin.x, lane_top));
                                                    sep.line_to(point(bounds.origin.x + w, lane_top));
                                                    if let Ok(path) = sep.build() {
                                                        window.paint_path(path, border);
                                                    }
                                                }
                                                let mut lo = f64::INFINITY;
                                                let mut hi = f64::NEG_INFINITY;
                                                for &v in values {
                                                    if v < lo { lo = v; }
                                                    if v > hi { hi = v; }
                                                }
                                                if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
                                                    lo -= 1.0;
                                                    hi += 1.0;
                                                }
                                                let pad = (hi - lo) * 0.14;
                                                let lmin = lo - pad;
                                                let lspan = ((hi + pad) - lmin).max(1e-6);
                                                let mut pb = PathBuilder::stroke(px(2.0));
                                                let count = values.len();
                                                for (i, &val) in values.iter().enumerate() {
                                                    let nx = i as f32 / (count - 1).max(1) as f32;
                                                    let ny = ((val - lmin) / lspan).clamp(0.0, 1.0) as f32;
                                                    let pt = point(
                                                        bounds.origin.x + w * nx,
                                                        lane_top + lane_h * (1.0 - ny),
                                                    );
                                                    if i == 0 { pb.move_to(pt); } else { pb.line_to(pt); }
                                                }
                                                if let Ok(path) = pb.build() {
                                                    window.paint_path(path, *color);
                                                }
                                            }
                                        } else {
                                            // Overlay horizontal grid
                                            for i in 1..6 {
                                                let y = bounds.origin.y + h * (i as f32 / 6.0);
                                                let mut pb = PathBuilder::stroke(px(1.0));
                                                pb.move_to(point(bounds.origin.x, y));
                                                pb.line_to(point(bounds.origin.x + w, y));
                                                if let Ok(path) = pb.build() {
                                                    window.paint_path(path, grid_color);
                                                }
                                            }
                                            let span = (y_max - y_min).max(1e-6);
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
                                            // Trigger threshold line
                                            if trig_mode != TriggerMode::Off && trig_level >= y_min && trig_level <= y_max {
                                                let tny = ((trig_level - y_min) / span) as f32;
                                                let ty = bounds.origin.y + h * (1.0 - tny);
                                                let mut pb = PathBuilder::stroke(px(1.3));
                                                pb.move_to(point(bounds.origin.x, ty));
                                                pb.line_to(point(bounds.origin.x + w, ty));
                                                if let Ok(path) = pb.build() {
                                                    window.paint_path(path, Hsla::from(rgb(0xf59e0b)).opacity(0.75));
                                                }
                                            }
                                            for (_name, color, values) in &paint_traces {
                                                let mut pb = PathBuilder::stroke(px(2.1));
                                                let count = values.len();
                                                for (i, &val) in values.iter().enumerate() {
                                                    let nx = i as f32 / (count - 1).max(1) as f32;
                                                    let ny = ((val - y_min) / span).clamp(0.0, 1.0) as f32;
                                                    let pt = point(
                                                        bounds.origin.x + w * nx,
                                                        bounds.origin.y + h * (1.0 - ny),
                                                    );
                                                    if i == 0 { pb.move_to(pt); } else { pb.line_to(pt); }
                                                }
                                                if let Ok(path) = pb.build() {
                                                    window.paint_path(path, *color);
                                                }
                                            }
                                        }

                                        // Crosshair hover guide line
                                        if let Some(nx) = hover_nx {
                                            let cx_px = bounds.origin.x + w * nx;
                                            let mut pb = PathBuilder::stroke(px(1.0));
                                            pb.move_to(point(cx_px, bounds.origin.y));
                                            pb.line_to(point(cx_px, bounds.origin.y + h));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, muted_fg.opacity(0.65));
                                            }
                                        }
                                        // Cursor A (Amber)
                                        if let Some(ax) = cursor_a_nx {
                                            let x = bounds.origin.x + w * ax;
                                            let mut pb = PathBuilder::stroke(px(1.8));
                                            pb.move_to(point(x, bounds.origin.y));
                                            pb.line_to(point(x, bounds.origin.y + h));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, Hsla::from(rgb(0xf59e0b)));
                                            }
                                        }
                                        // Cursor B (Cyan)
                                        if let Some(bx) = cursor_b_nx {
                                            let x = bounds.origin.x + w * bx;
                                            let mut pb = PathBuilder::stroke(px(1.8));
                                            pb.move_to(point(x, bounds.origin.y));
                                            pb.line_to(point(x, bounds.origin.y + h));
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, Hsla::from(rgb(0x06b6d4)));
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .when(!self.stacked_mode, |this| {
                                this.child(
                                    v_flex()
                                        .absolute()
                                        .top_2()
                                        .bottom_2()
                                        .left_2()
                                        .justify_between()
                                        .font_family(mono.clone())
                                        .text_size(px(10.))
                                        .text_color(muted_fg)
                                        .child(format!("{:+.1}", y_max))
                                        .child(format!("{:+.1}", y_mid))
                                        .child(format!("{:+.1}", y_min)),
                                )
                            })
                            .when_some(hover_readout, |this, text| {
                                this.child(
                                    div()
                                        .absolute()
                                        .bottom_2()
                                        .left_2()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(bg.opacity(0.85))
                                        .border_1()
                                        .border_color(border)
                                        .font_family(mono.clone())
                                        .text_size(px(10.5))
                                        .child(text),
                                )
                            })
                            .when(self.paused || self.pan_offset_pts > 0, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_3()
                                        .child(Tag::warning().small().child(if self.pan_offset_pts > 0 {
                                            format!("HOLD · 回溯 -{} pts", self.pan_offset_pts)
                                        } else {
                                            "HOLD / 已冻结".into()
                                        })),
                                )
                            })
                            .into_any_element()
                    })
                    .child(self.render_channel_sidebar(&snapshot, card_bg, border, muted_fg, mono, cx)),
            )
            .when(self.show_quick_pad, |this| {
                this.child(self.render_quick_control_bar(card_bg, border, cx))
            })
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
        .min_w_0()
        .overflow_hidden()
        .px_3()
        .py_2()
        .gap_0p5()
        .rounded_lg()
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .child(div().w_full().truncate().text_size(px(10.5)).text_color(muted_fg).child(title))
        .child(div().w_full().truncate().text_sm().font_bold().text_color(accent).child(val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_finder_locates_rising_and_falling_edges() {
        let mut vals = VecDeque::new();
        for i in 0..200 {
            vals.push_back(((i as f64) * 0.2).sin() * 5.0);
        }
        let r = find_trigger_window_start(&vals, 60, TriggerMode::Rising, 0.0);
        let f = find_trigger_window_start(&vals, 60, TriggerMode::Falling, 0.0);
        assert!(r.is_some());
        assert!(f.is_some());
        assert_eq!(find_trigger_window_start(&vals, 60, TriggerMode::Off, 0.0), None);
    }

    #[test]
    fn dual_cursor_delta_computes_dt_freq_and_dy() {
        let slice: Vec<f64> = (0..101).map(|i| i as f64 * 0.5).collect();
        let (ia, ib, dt_ms, freq_hz, dy) = compute_cursor_delta(&slice, 0.2, 0.7, 50.0).unwrap();
        assert_eq!(ia, 20);
        assert_eq!(ib, 70);
        assert!((dt_ms - 1000.0).abs() < 1e-6);
        assert!((freq_hz - 1.0).abs() < 1e-6);
        assert!((dy - 25.0).abs() < 1e-6);
    }
}
