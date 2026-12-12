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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_POINTS: usize = 4000;
const MAX_CHANNELS: usize = 24;
const SAMPLE_RATE_HZ: f64 = 50.0;

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
const CHANNEL_COLORS: [u32; 8] = [
    0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e, 0xa855f7, 0x3b82f6, 0xec4899, 0x84cc16,
];

/// High-contrast channel palette for light themes so bright yellow/lime remain legible.
const CHANNEL_COLORS_LIGHT: [u32; 8] = [
    0x047857, 0x0e7490, 0xb45309, 0xbe123c, 0x7e22ce, 0x1d4ed8, 0xbe185d, 0x4d7c0f,
];

/// Configurable waveform UI refresh rate presets (20Hz .. Unlimited).
const REFRESH_PRESETS: [(&str, u64); 7] = [
    ("20Hz", 50),
    ("30Hz", 33),
    ("50Hz", 20),
    ("60Hz", 16),
    ("120Hz", 8),
    ("240Hz", 4),
    ("极速(250Hz)", 4),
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
    find_trigger_window_start_scaled(values, 1.0, visible_pts, mode, level)
}

/// Trigger edge finder honoring channel `y_scale` consistently with rendered traces.
pub fn find_trigger_window_start_scaled(
    values: &VecDeque<f64>,
    y_scale: f64,
    visible_pts: usize,
    mode: TriggerMode,
    level: f64,
) -> Option<usize> {
    find_trigger_window_start_transformed(values, y_scale, 0.0, visible_pts, mode, level)
}

/// Trigger edge finder honoring both channel `y_scale` and `y_offset` (`v * y_scale + y_offset`).
pub fn find_trigger_window_start_transformed(
    values: &VecDeque<f64>,
    y_scale: f64,
    y_offset: f64,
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
        let prev = values[i - 1] * y_scale + y_offset;
        let curr = values[i] * y_scale + y_offset;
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

/// Peak-preserving Min-Max decimation returning chronological `(normalized_x, value)` pairs
/// so flat segments never warp the horizontal time axis and cursors align accurately.
pub fn decimate_minmax_indexed(values: &[f64], max_buckets: usize) -> Vec<(f32, f64)> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let denom = (n - 1).max(1) as f32;
    if n <= max_buckets.max(1) * 2 {
        return values
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_finite())
            .map(|(i, &v)| (i as f32 / denom, v))
            .collect();
    }
    let buckets = max_buckets.max(1);
    let mut out = Vec::with_capacity(buckets * 2);
    let step = n as f64 / buckets as f64;
    for b in 0..buckets {
        let start = (b as f64 * step) as usize;
        let end = (((b + 1) as f64 * step) as usize)
            .min(n)
            .max(start + 1);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut lo_idx = start;
        let mut hi_idx = start;
        for (offset, &v) in values[start..end].iter().enumerate() {
            if !v.is_finite() {
                continue;
            }
            let idx = start + offset;
            if v < lo {
                lo = v;
                lo_idx = idx;
            }
            if v > hi {
                hi = v;
                hi_idx = idx;
            }
        }
        if lo.is_finite() && hi.is_finite() {
            if lo_idx == hi_idx {
                out.push((lo_idx as f32 / denom, lo));
            } else if lo_idx < hi_idx {
                out.push((lo_idx as f32 / denom, lo));
                out.push((hi_idx as f32 / denom, hi));
            } else {
                out.push((hi_idx as f32 / denom, hi));
                out.push((lo_idx as f32 / denom, lo));
            }
        }
    }
    out
}

/// Legacy flat Min-Max decimation retained for callers expecting plain `Vec<f64>`.
#[allow(dead_code)]
pub fn decimate_minmax(values: &[f64], max_buckets: usize) -> Vec<f64> {
    decimate_minmax_indexed(values, max_buckets)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

#[derive(Debug, Clone)]
pub struct ChannelSeries {
    pub name: String,
    pub color: Hsla,
    pub visible: bool,
    pub y_scale: f64,
    pub y_offset: f64,
    pub is_simulated: bool,
    pub values: VecDeque<f64>,
    pub timestamps_ms: VecDeque<u64>,
}

#[derive(Debug, Clone)]
struct ChannelSummary {
    name: String,
    color: Hsla,
    visible: bool,
    y_scale: f64,
    y_offset: f64,
    is_simulated: bool,
    min: f64,
    max: f64,
    last: f64,
}

impl ChannelSeries {
    #[cfg(test)]
    fn new(name: impl Into<String>, color_hex: u32) -> Self {
        Self::new_with_sim(name, color_hex, false)
    }

    fn new_with_sim(name: impl Into<String>, color_hex: u32, is_simulated: bool) -> Self {
        Self {
            name: name.into(),
            color: rgb(color_hex).into(),
            visible: true,
            y_scale: 1.0,
            y_offset: 0.0,
            is_simulated,
            values: VecDeque::with_capacity(MAX_POINTS),
            timestamps_ms: VecDeque::with_capacity(MAX_POINTS),
        }
    }

    fn push_with_ts(&mut self, v: f64, ts_ms: u64) {
        if self.values.len() >= MAX_POINTS {
            self.values.pop_front();
            self.timestamps_ms.pop_front();
        }
        self.values.push_back(v);
        self.timestamps_ms.push_back(ts_ms);
    }

    /// Estimate actual sample rate (Hz) from recent timestamps; returns `(fs_hz, is_measured)`.
    pub fn measured_sample_rate_hz(&self) -> (f64, bool) {
        if self.is_simulated || self.timestamps_ms.len() < 4 {
            return (SAMPLE_RATE_HZ, false);
        }
        let n = self.timestamps_ms.len();
        let lookback = n.min(64);
        let first_ts = self.timestamps_ms[n - lookback];
        let last_ts = self.timestamps_ms[n - 1];
        if last_ts > first_ts {
            let dt_ms = (last_ts - first_ts) as f64;
            let hz = (((lookback - 1) as f64) * 1000.0 / dt_ms).clamp(0.5, 200_000.0);
            (hz, true)
        } else {
            (SAMPLE_RATE_HZ, false)
        }
    }

    fn summary(&self) -> ChannelSummary {
        let (min, max) = self.min_max();
        let last = self.values.back().copied().unwrap_or(0.0) * self.y_scale + self.y_offset;
        ChannelSummary {
            name: self.name.clone(),
            color: self.color,
            visible: self.visible,
            y_scale: self.y_scale,
            y_offset: self.y_offset,
            is_simulated: self.is_simulated,
            min,
            max,
            last,
        }
    }

    fn min_max(&self) -> (f64, f64) {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for &v in &self.values {
            let sv = v * self.y_scale + self.y_offset;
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
    sim_gen: u64,
    is_visible: Arc<AtomicBool>,
    sim_tick: u64,
    auto_scale: bool,
    show_fft_spectrum: bool,
    fft_db_scale: bool,
    fft_hover_nx: Option<f32>,
    last_fft_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    show_xy_mode: bool,
    stacked_mode: bool,
    show_quick_pad: bool,
    quick_pad_port: Option<String>,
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

impl Drop for WaveformPlotterView {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._sub_id);
    }
}

impl WaveformPlotterView {
    pub fn new(backend: DesktopBackend, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let channels = Arc::new(Mutex::new(vec![
            ChannelSeries::new_with_sim("[SIM] CH1_Sin", CHANNEL_COLORS[0], true),
            ChannelSeries::new_with_sim("[SIM] CH2_Cos", CHANNEL_COLORS[1], true),
            ChannelSeries::new_with_sim("[SIM] CH3_Tri", CHANNEL_COLORS[2], true),
        ]));

        {
            let mut chs = channels.lock().unwrap();
            for i in 0..180 {
                let t = i as f64 / SAMPLE_RATE_HZ;
                let ts = (i as u64) * 20;
                chs[0].push_with_ts((2.0 * PI * 2.0 * t).sin() * 10.0, ts);
                chs[1].push_with_ts((2.0 * PI * 2.0 * t).cos() * 8.0, ts);
                let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
                chs[2].push_with_ts(tri, ts);
            }
        }

        let data_dirty = Arc::new(AtomicBool::new(false));
        let ch_ref = Arc::clone(&channels);
        let dirty_ref = Arc::clone(&data_dirty);
        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                let mut chs = ch_ref.lock().unwrap();
                let incoming_is_sim = wp.port.eq_ignore_ascii_case("SIM")
                    || wp.points.iter().all(|p| p.channel.starts_with("[SIM]"));
                // Never mix real hardware samples into startup demo channels
                if !incoming_is_sim && !chs.is_empty() && chs.iter().all(|c| c.is_simulated) {
                    chs.clear();
                }
                for pt in &wp.points {
                    if !pt.value.is_finite() {
                        continue;
                    }
                    let ts = if pt.timestamp_ms > 0 {
                        pt.timestamp_ms
                    } else {
                        now_ms_u64()
                    };
                    if let Some(existing) = chs.iter_mut().find(|c| c.name == pt.channel) {
                        existing.push_with_ts(pt.value, ts);
                    } else if chs.len() < MAX_CHANNELS {
                        let color = CHANNEL_COLORS[chs.len() % CHANNEL_COLORS.len()];
                        let mut c = ChannelSeries::new_with_sim(pt.channel.clone(), color, incoming_is_sim);
                        c.push_with_ts(pt.value, ts);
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
                this.backend
                    .serial
                    .set_telemetry_mode(hil_desktop_core::TelemetryParserMode::from_u8(
                        this.protocol_idx as u8,
                    ));
                this.backend.notify_info(format!("波形协议解析已切换为: {}", chosen));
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
        let is_visible = Arc::new(AtomicBool::new(false));
        let vis_ref = Arc::clone(&is_visible);
        cx.spawn(async move |this, cx| {
            loop {
                let idx = (rate_ref.load(Ordering::Relaxed) as usize) % REFRESH_PRESETS.len();
                let ms = if vis_ref.load(Ordering::Relaxed) {
                    REFRESH_PRESETS[idx].1
                } else {
                    250
                };
                cx.background_executor().timer(Duration::from_millis(ms)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.paused
                            && view.is_visible.load(Ordering::Relaxed)
                            && view.data_dirty.swap(false, Ordering::AcqRel)
                        {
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
            sim_gen: 0,
            is_visible,
            sim_tick: 180,
            auto_scale: true,
            show_fft_spectrum: false,
            fft_db_scale: false,
            fft_hover_nx: None,
            last_fft_bounds: Arc::new(Mutex::new(None)),
            show_xy_mode: false,
            stacked_mode: false,
            show_quick_pad: false,
            quick_pad_port: None,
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

    pub fn set_visible(&mut self, visible: bool) {
        self.is_visible.store(visible, Ordering::Release);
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
                let prev = ch.values[n - 2] * ch.y_scale + ch.y_offset;
                let curr = ch.values[n - 1] * ch.y_scale + ch.y_offset;
                if prev < self.trigger_level && curr >= self.trigger_level
                    && find_trigger_window_start_transformed(
                        &ch.values,
                        ch.y_scale,
                        ch.y_offset,
                        vis_pts,
                        TriggerMode::SingleRising,
                        self.trigger_level,
                    )
                    .is_some()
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
        let ts = self.sim_tick * 20;
        let mut chs = self.channels.lock().unwrap();
        if !chs.iter().any(|c| c.is_simulated) {
            chs.clear();
            chs.push(ChannelSeries::new_with_sim("[SIM] CH1_Sin", CHANNEL_COLORS[0], true));
            chs.push(ChannelSeries::new_with_sim("[SIM] CH2_Cos", CHANNEL_COLORS[1], true));
            chs.push(ChannelSeries::new_with_sim("[SIM] CH3_Tri", CHANNEL_COLORS[2], true));
        }
        if chs.len() >= 3 {
            chs[0].push_with_ts((2.0 * PI * 2.0 * t).sin() * 10.0, ts);
            chs[1].push_with_ts((2.0 * PI * 2.0 * t).cos() * 8.0, ts);
            let tri = (2.0 / PI) * ((2.0 * PI * 1.0 * t).sin()).asin() * 6.0;
            chs[2].push_with_ts(tri, ts);
        }
        drop(chs);
        self.check_single_shot_trigger();
    }

    fn toggle_simulation(&mut self, cx: &mut Context<Self>) {
        self.sim_running = !self.sim_running;
        self.sim_gen = self.sim_gen.wrapping_add(1);
        let my_gen = self.sim_gen;
        if self.sim_running {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                    let keep_going = this
                        .update(cx, |view, cx| {
                            if !view.sim_running || view.sim_gen != my_gen {
                                return false;
                            }
                            view.step_simulation();
                            if view.is_visible.load(Ordering::Relaxed) {
                                cx.notify();
                            }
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
        eff_fs_hz: f64,
        fs_measured: bool,
        has_sim_only: bool,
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
                                        if this.show_fft_spectrum {
                                            this.show_xy_mode = false;
                                        }
                                        cx.notify();
                                    }));
                                if self.show_fft_spectrum { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new("wave-xy-mode")
                                    .small()
                                    .label("XY 相位图")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_xy_mode = !this.show_xy_mode;
                                        if this.show_xy_mode {
                                            this.show_fft_spectrum = false;
                                        }
                                        cx.notify();
                                    }));
                                if self.show_xy_mode { b.primary() } else { b }
                            })
                            .child(
                                Button::new("wave-export-csv")
                                    .small()
                                    .ghost()
                                    .label("CSV")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let max_len = chs.iter().map(|c| c.values.len()).max().unwrap_or(0);
                                        let mut csv = String::from("index,timestamp_ms");
                                        for c in &chs {
                                            csv.push(',');
                                            csv.push_str(&c.name);
                                        }
                                        csv.push('\n');
                                        for i in 0..max_len {
                                            let ts = chs
                                                .iter()
                                                .find_map(|c| c.timestamps_ms.get(i).copied())
                                                .unwrap_or(0);
                                            csv.push_str(&format!("{},{}", i, ts));
                                            for c in &chs {
                                                csv.push(',');
                                                if let Some(&v) = c.values.get(i) {
                                                    csv.push_str(&format!("{:.6}", v * c.y_scale + c.y_offset));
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
                                        let (fs_hz, fs_meas) = chs
                                            .get(this.selected_dsp_ch)
                                            .or_else(|| chs.first())
                                            .map(|c| c.measured_sample_rate_hz())
                                            .unwrap_or((SAMPLE_RATE_HZ, false));
                                        let payload = serde_json::json!({
                                            "sample_rate_hz": fs_hz,
                                            "sample_rate_measured": fs_meas,
                                            "channels": chs.iter().map(|c| {
                                                let vals: Vec<f64> = c.values.iter().copied().collect();
                                                let stats = measure_waveform(&vals);
                                                serde_json::json!({
                                                    "name": c.name,
                                                    "simulated": c.is_simulated,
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
                                        let (target_vals, fs_hz): (Vec<f64>, f64) = chs
                                            .get(this.selected_dsp_ch)
                                            .or_else(|| chs.first())
                                            .map(|c| (c.values.iter().copied().collect(), c.measured_sample_rate_hz().0))
                                            .unwrap_or((Vec::new(), SAMPLE_RATE_HZ));
                                        let Some(fft) = compute_fft(&target_vals, fs_hz) else {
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
                                            let (fs_hz, fs_meas) = c.measured_sample_rate_hz();
                                            if let Some(f) = compute_fft(&vals, fs_hz) {
                                                md.push_str(&format!(
                                                    "\nFFT Peak ({} @ {:.1} Hz {}): {:.2} Hz (Mag {:.3})\n",
                                                    c.name,
                                                    fs_hz,
                                                    if fs_meas { "measured" } else { "sim/default" },
                                                    f.peak_frequency_hz,
                                                    f.peak_magnitude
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
                                            ch.timestamps_ms.clear();
                                        }
                                        this.pan_offset_pts = 0;
                                        this.last_dsp_eval = None;
                                        this.cached_fft_bins.clear();
                                        this.cached_kpi = ("--".into(), "--".into(), "--".into(), "--".into());
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when(self.sim_running || has_sim_only, |this| {
                                this.child(Tag::warning().small().child("SIM 仿真数据"))
                            })
                            .child(Tag::info().small().child(format!(
                                "Fs: {:.1} Hz ({})",
                                eff_fs_hz,
                                if fs_measured { "实测" } else { "仿真/默认" }
                            )))
                            .child(Tag::secondary().small().child(format!("DSP: {}", primary_name))),
                    ),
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
                                        .label("-步进")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let step = this.channels.lock().unwrap().get(this.selected_dsp_ch)
                                                .map(|c| {
                                                    let (mn, mx) = c.min_max();
                                                    ((mx - mn) * 0.05).max(0.01)
                                                })
                                                .unwrap_or(1.0);
                                            this.trigger_level -= step;
                                            cx.notify();
                                        })),
                                )
                                .child(Tag::warning().xsmall().child(format!("电平 {:+.2}", self.trigger_level)))
                                .child(
                                    Button::new("trig-lvl-up")
                                        .xsmall()
                                        .ghost()
                                        .label("+步进")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let step = this.channels.lock().unwrap().get(this.selected_dsp_ch)
                                                .map(|c| {
                                                    let (mn, mx) = c.min_max();
                                                    ((mx - mn) * 0.05).max(0.01)
                                                })
                                                .unwrap_or(1.0);
                                            this.trigger_level += step;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("trig-lvl-zero")
                                        .xsmall()
                                        .ghost()
                                        .label("归零")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.trigger_level = 0.0;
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
        let active_ports: Vec<String> = self
            .backend
            .serial
            .active_ports()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        let resolved_port: Option<String> = match &self.quick_pad_port {
            Some(p) if active_ports.iter().any(|ap| ap.eq_ignore_ascii_case(p)) => Some(p.clone()),
            _ if active_ports.len() == 1 => Some(active_ports[0].clone()),
            _ => None,
        };
        let port_btn_label = match &resolved_port {
            Some(p) => format!("VOFA+ 联动串口: {}", p),
            None if active_ports.len() > 1 => format!("请选择目标串口 ({} 个已开)", active_ports.len()),
            None => "未连接串口 (请先打开串口或 VCOM0)".into(),
        };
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
                Button::new("wave-qpad-port")
                    .xsmall()
                    .ghost()
                    .label(port_btn_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let ports: Vec<String> = this
                            .backend
                            .serial
                            .active_ports()
                            .into_iter()
                            .map(|(p, _)| p)
                            .collect();
                        if ports.is_empty() {
                            this.quick_pad_port = None;
                        } else {
                            this.quick_pad_port = match &this.quick_pad_port {
                                None => Some(ports[0].clone()),
                                Some(cur) => {
                                    let pos = ports.iter().position(|p| p == cur);
                                    match pos {
                                        Some(i) if i + 1 < ports.len() => Some(ports[i + 1].clone()),
                                        _ => Some(ports[0].clone()),
                                    }
                                }
                            };
                        }
                        cx.notify();
                    })),
            )
            .children(QUICK_PAD_ACTIONS.iter().enumerate().map(|(idx, act)| {
                let port_opt = resolved_port.clone();
                let multi_open = active_ports.len() > 1;
                let cmd = act.cmd;
                Button::new(("wave-qpad", idx))
                    .xsmall()
                    .label(act.label)
                    .on_click(cx.listener(move |this, _, _, _cx| {
                        let Some(port) = port_opt.as_deref() else {
                            if multi_open {
                                this.backend.notify_warn("当前打开了多个串口，请先点击左侧按钮显式选择 VOFA+ 目标串口");
                            } else {
                                this.backend.notify_warn("请先在串口终端打开物理串口或 VCOM0");
                            }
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
        summaries: &[ChannelSummary],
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
                    .children(summaries.iter().enumerate().map(|(idx, ch)| {
                        let (min, max) = (ch.min, ch.max);
                        let last = ch.last;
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
                                            .when(ch.is_simulated, |this| this.child(Tag::warning().xsmall().child("SIM")))
                                            .when(is_dsp, |this| this.child(Tag::info().xsmall().child("DSP"))),
                                    )
                                    .child(
                                        Button::new(("ch-eye", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(if ch.visible { IconName::Eye } else { IconName::EyeOff })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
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
                                                        cx.stop_propagation();
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            c.y_scale = (c.y_scale * 0.5).max(0.001);
                                                        }
                                                        this.last_dsp_eval = None;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ch-s1x", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("1×")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            c.y_scale = 1.0;
                                                            c.y_offset = 0.0;
                                                        }
                                                        this.last_dsp_eval = None;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ch-sup", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("×2")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            c.y_scale = (c.y_scale * 2.0).min(1000.0);
                                                        }
                                                        this.last_dsp_eval = None;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ch-off-dn", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("-Y")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            let (mn, mx) = c.min_max();
                                                            c.y_offset -= ((mx - mn) * 0.1).max(0.5);
                                                        }
                                                        this.last_dsp_eval = None;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new(("ch-off-up", idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("+Y")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(c) = this.channels.lock().unwrap().get_mut(idx) {
                                                            let (mn, mx) = c.min_max();
                                                            c.y_offset += ((mx - mn) * 0.1).max(0.5);
                                                        }
                                                        this.last_dsp_eval = None;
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
                                        "Min {:+.1} ~ Max {:+.1}{}{}",
                                        min,
                                        max,
                                        if (ch.y_scale - 1.0).abs() > 1e-4 {
                                            format!(" (×{:.2})", ch.y_scale)
                                        } else {
                                            String::new()
                                        },
                                        if ch.y_offset.abs() > 1e-4 {
                                            format!(" ({:+.1})", ch.y_offset)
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
        let is_dark = theme.mode.is_dark();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        let vis_pts = self.effective_visible_pts();

        // Extract only needed summaries and visible slices under a brief lock (avoid cloning 24x4000 VecDeques)
        let (
            summaries,
            primary_name,
            eff_fs_hz,
            fs_measured,
            has_sim_only,
            primary_slice,
            primary_ts,
            visible_slices,
        ) = {
            let chs = self.channels.lock().unwrap();
            let summaries: Vec<ChannelSummary> = chs
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let mut s = c.summary();
                    if !is_dark {
                        s.color = rgb(CHANNEL_COLORS_LIGHT[idx % CHANNEL_COLORS_LIGHT.len()]).into();
                    }
                    s
                })
                .collect();
            let has_sim_only = !chs.is_empty() && chs.iter().all(|c| c.is_simulated);
            let primary_ch = chs
                .get(self.selected_dsp_ch)
                .filter(|c| !c.values.is_empty())
                .or_else(|| chs.iter().find(|c| c.visible && !c.values.is_empty()));
            let primary_name = primary_ch
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "--".to_string());
            let (eff_fs_hz, fs_measured) = primary_ch
                .map(|c| c.measured_sample_rate_hz())
                .unwrap_or((SAMPLE_RATE_HZ, false));

            let trig_start = if self.pan_offset_pts == 0 {
                primary_ch.and_then(|c| {
                    find_trigger_window_start_transformed(
                        &c.values,
                        c.y_scale,
                        c.y_offset,
                        vis_pts,
                        self.trigger_mode,
                        self.trigger_level,
                    )
                })
            } else {
                None
            };

            let slice_for = |ch: &ChannelSeries| -> (Vec<f64>, Vec<u64>) {
                let total = ch.values.len();
                if total == 0 {
                    return (Vec::new(), Vec::new());
                }
                let start = if let Some(ts) = trig_start {
                    ts.min(total.saturating_sub(vis_pts))
                } else {
                    let end = total.saturating_sub(self.pan_offset_pts);
                    end.saturating_sub(vis_pts)
                };
                let end = (start + vis_pts).min(total);
                let vals = ch
                    .values
                    .iter()
                    .skip(start)
                    .take(end.saturating_sub(start))
                    .map(|&v| v * ch.y_scale + ch.y_offset)
                    .collect();
                let tss = ch
                    .timestamps_ms
                    .iter()
                    .skip(start)
                    .take(end.saturating_sub(start))
                    .copied()
                    .collect();
                (vals, tss)
            };

            let (primary_slice, primary_ts): (Vec<f64>, Vec<u64>) = primary_ch
                .map(slice_for)
                .unwrap_or_else(|| (Vec::new(), Vec::new()));
            let visible_slices: Vec<(String, Hsla, Vec<f64>)> = chs
                .iter()
                .enumerate()
                .filter(|(_, c)| c.visible)
                .map(|(idx, c)| {
                    let col = if is_dark {
                        c.color
                    } else {
                        rgb(CHANNEL_COLORS_LIGHT[idx % CHANNEL_COLORS_LIGHT.len()]).into()
                    };
                    (c.name.clone(), col, slice_for(c).0)
                })
                .filter(|(_, _, sl)| sl.len() >= 2)
                .collect();

            (
                summaries,
                primary_name,
                eff_fs_hz,
                fs_measured,
                has_sim_only,
                primary_slice,
                primary_ts,
                visible_slices,
            )
        };

        // Compute Y range (with Y-zoom centered on midpoint)
        let (raw_y_min, raw_y_max) = if self.auto_scale {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for (_, _, sl) in &visible_slices {
                for &v in sl {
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

        // Throttle DSP + Radix-2 FFT recomputation to ~8Hz using real measured Fs
        let should_eval_dsp = self
            .last_dsp_eval
            .map_or(true, |t| t.elapsed() >= Duration::from_millis(120));
        if should_eval_dsp {
            if !primary_slice.is_empty() {
                let stats = measure_waveform(&primary_slice);
                let fft = compute_fft(&primary_slice, eff_fs_hz);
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

        // Dual cursor A/B delta readout using actual sample timestamps when available
        let cursor_delta_str: Option<String> = match (self.cursor_a_nx, self.cursor_b_nx) {
            (Some(a), Some(b)) => compute_cursor_delta(&primary_slice, a, b, eff_fs_hz).map(
                |(ia, ib, fallback_dt_ms, fallback_freq_hz, dy)| {
                    let (dt_ms, freq_hz) = match (primary_ts.get(ia), primary_ts.get(ib)) {
                        (Some(&ta), Some(&tb)) if ta != tb => {
                            let d = tb.abs_diff(ta) as f64;
                            let f = if d > 0.0 { 1000.0 / d } else { 0.0 };
                            (d, f)
                        }
                        _ => (fallback_dt_ms, fallback_freq_hz),
                    };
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

        // Optional XY phase pair (first two visible channels)
        let xy_pair: Option<(String, String, Vec<(f64, f64)>)> = if self.show_xy_mode && visible_slices.len() >= 2 {
            let (nx_name, _, x_vals) = &visible_slices[0];
            let (ny_name, _, y_vals) = &visible_slices[1];
            let len = x_vals.len().min(y_vals.len());
            let pts: Vec<(f64, f64)> = (0..len)
                .map(|i| (x_vals[x_vals.len() - len + i], y_vals[y_vals.len() - len + i]))
                .collect();
            Some((nx_name.clone(), ny_name.clone(), pts))
        } else {
            None
        };

        let paint_traces: Vec<(String, Hsla, Vec<(f32, f64)>)> = visible_slices
            .into_iter()
            .map(|(n, col, sl)| (n, col, decimate_minmax_indexed(&sl, 600)))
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
            .child(self.render_toolbar(&primary_name, eff_fs_hz, fs_measured, has_sim_only, card_bg, border, cx))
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
                        let purple: Hsla = if is_dark { rgb(0xa855f7).into() } else { rgb(0x7e22ce).into() };
                        let emerald: Hsla = if is_dark { rgb(0x10b981).into() } else { rgb(0x047857).into() };
                        let amber: Hsla = rgb(0xf59e0b).into();
                        let max_freq = fft_bins_snapshot.last().map(|(f, _)| *f).unwrap_or(25.0);
                        let fft_db = self.fft_db_scale;
                        let fft_bounds_sink = Arc::clone(&self.last_fft_bounds);
                        let fft_hover_idx: Option<usize> = self.fft_hover_nx.and_then(|nx| {
                            if fft_bins_snapshot.is_empty() {
                                None
                            } else {
                                Some(((nx.clamp(0.0, 1.0) * (fft_bins_snapshot.len() - 1) as f32).round() as usize).min(fft_bins_snapshot.len() - 1))
                            }
                        });
                        let max_mag_for_hover = fft_bins_snapshot
                            .iter()
                            .map(|(_, m)| *m)
                            .fold(1e-9_f64, f64::max);
                        let fft_hover_label = fft_hover_idx.and_then(|i| {
                            fft_bins_snapshot.get(i).map(|(f, m)| {
                                let db = 20.0 * (m.max(1e-12) / max_mag_for_hover).log10();
                                format!("{:.2} Hz · Mag {:.3} ({:.1} dB)", f, m, db)
                            })
                        });
                        div()
                            .id("wave-fft-canvas")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded_xl()
                            .border_1()
                            .border_color(border)
                            .bg(card_bg)
                            .overflow_hidden()
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let b = *this.last_fft_bounds.lock().unwrap();
                                if let Some(bounds) = b {
                                    let w: f32 = bounds.size.width.into();
                                    if w > 1.0 {
                                        let rel: f32 = (ev.position.x - bounds.origin.x).into();
                                        this.fft_hover_nx = Some((rel / w).clamp(0.0, 1.0));
                                        cx.notify();
                                    }
                                }
                            }))
                            .child(
                                canvas(
                                    move |bounds, _window, _cx| {
                                        *fft_bounds_sink.lock().unwrap() = Some(bounds);
                                    },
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
                                            let norm = if fft_db {
                                                let db = 20.0 * (mag.max(1e-12) / max_mag).log10();
                                                ((db + 80.0) / 80.0).clamp(0.0, 1.0) as f32
                                            } else {
                                                (mag / max_mag).clamp(0.0, 1.0) as f32
                                            };
                                            let bh = (h - px(24.)) * norm;
                                            let bx = bounds.origin.x + bar_step * i as f32;
                                            let by = bounds.origin.y + h - px(18.) - bh;
                                            let col = if fft_hover_idx == Some(i) {
                                                amber
                                            } else if i == peak_idx {
                                                emerald
                                            } else {
                                                purple.opacity(0.82)
                                            };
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
                                    .child(if fft_db { "0.0 Hz (-80..0 dB)" } else { "0.0 Hz (Linear)" })
                                    .child(format!("{:.1} Hz (Mid)", max_freq * 0.5))
                                    .child(format!("{:.1} Hz (Nyquist)", max_freq)),
                            )
                            .child(
                                h_flex()
                                    .absolute()
                                    .top_2()
                                    .right_3()
                                    .gap_1p5()
                                    .items_center()
                                    .when_some(fft_hover_label, |el, lbl| {
                                        el.child(Tag::warning().small().child(lbl))
                                    })
                                    .child(
                                        Button::new("fft-db-tog")
                                            .xsmall()
                                            .label(if fft_db { "刻度: dB" } else { "刻度: 线性" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.fft_db_scale = !this.fft_db_scale;
                                                cx.notify();
                                            })),
                                    )
                                    .child(Tag::primary().small().child(format!("Radix-2 FFT · Peak {}", fft_str))),
                            )
                            .into_any_element()
                    } else if self.show_xy_mode {
                        let cyan: Hsla = rgb(0x06b6d4).into();
                        let emerald: Hsla = rgb(0x10b981).into();
                        let (x_label, y_label, pts) = xy_pair.unwrap_or_else(|| {
                            ("X (需≥2可见通道)".into(), "Y".into(), Vec::new())
                        });
                        let pt_count = pts.len();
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
                                        if w <= px(16.) || h <= px(16.) {
                                            return;
                                        }
                                        // Grid + center axes
                                        for i in 1..6 {
                                            let fx = bounds.origin.x + w * (i as f32 / 6.0);
                                            let fy = bounds.origin.y + h * (i as f32 / 6.0);
                                            let mut pv = PathBuilder::stroke(px(1.0));
                                            pv.move_to(point(fx, bounds.origin.y));
                                            pv.line_to(point(fx, bounds.origin.y + h));
                                            if let Ok(p) = pv.build() { window.paint_path(p, grid_color); }
                                            let mut ph = PathBuilder::stroke(px(1.0));
                                            ph.move_to(point(bounds.origin.x, fy));
                                            ph.line_to(point(bounds.origin.x + w, fy));
                                            if let Ok(p) = ph.build() { window.paint_path(p, grid_color); }
                                        }
                                        if pts.len() < 2 {
                                            return;
                                        }
                                        let (mut x_lo, mut x_hi) = (f64::INFINITY, f64::NEG_INFINITY);
                                        let (mut y_lo, mut y_hi) = (f64::INFINITY, f64::NEG_INFINITY);
                                        for &(x, y) in &pts {
                                            if x < x_lo { x_lo = x; }
                                            if x > x_hi { x_hi = x; }
                                            if y < y_lo { y_lo = y; }
                                            if y > y_hi { y_hi = y; }
                                        }
                                        if (x_hi - x_lo).abs() < 1e-6 { x_lo -= 1.0; x_hi += 1.0; }
                                        if (y_hi - y_lo).abs() < 1e-6 { y_lo -= 1.0; y_hi += 1.0; }
                                        let x_pad = (x_hi - x_lo) * 0.1;
                                        let y_pad = (y_hi - y_lo) * 0.1;
                                        let (xmin, xspan) = (x_lo - x_pad, (x_hi - x_lo + 2.0 * x_pad).max(1e-6));
                                        let (ymin, yspan) = (y_lo - y_pad, (y_hi - y_lo + 2.0 * y_pad).max(1e-6));

                                        let mut pb = PathBuilder::stroke(px(2.0));
                                        let mut last_pt = None;
                                        for (i, &(x, y)) in pts.iter().enumerate() {
                                            let nx = ((x - xmin) / xspan).clamp(0.0, 1.0) as f32;
                                            let ny = ((y - ymin) / yspan).clamp(0.0, 1.0) as f32;
                                            let pt = point(
                                                bounds.origin.x + w * nx,
                                                bounds.origin.y + h * (1.0 - ny),
                                            );
                                            if i == 0 { pb.move_to(pt); } else { pb.line_to(pt); }
                                            last_pt = Some(pt);
                                        }
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, cyan);
                                        }
                                        if let Some(lp) = last_pt {
                                            window.paint_quad(fill(
                                                Bounds::new(point(lp.x - px(4.), lp.y - px(4.)), size(px(8.), px(8.))),
                                                emerald,
                                            ));
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top_2()
                                    .right_3()
                                    .child(Tag::info().small().child(format!("XY Lissajous · {} pts", pt_count))),
                            )
                            .child(
                                h_flex()
                                    .absolute()
                                    .bottom_2()
                                    .left_2()
                                    .gap_3()
                                    .font_family(mono.clone())
                                    .text_size(px(10.5))
                                    .text_color(muted_fg)
                                    .child(format!("X轴: {}", x_label))
                                    .child(format!("Y轴: {}", y_label)),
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
                                                for &(_, v) in values {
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
                                                for (i, &(nx, val)) in values.iter().enumerate() {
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
                                                for (i, &(nx, val)) in values.iter().enumerate() {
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
                                        .right_3()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(bg.opacity(0.88))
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
                    .child(self.render_channel_sidebar(&summaries, card_bg, border, muted_fg, mono, cx)),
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

    #[test]
    fn decimate_minmax_indexed_preserves_horizontal_time_positions() {
        let mut vals = vec![0.0_f64; 1000];
        vals[750] = 9.0; // sharp spike at 75%
        let dec = decimate_minmax_indexed(&vals, 100);
        let spike = dec.iter().find(|(_, v)| (*v - 9.0).abs() < 1e-6).unwrap();
        assert!((spike.0 - 0.75).abs() < 0.02, "expected spike near x=0.75, got {}", spike.0);
    }

    #[test]
    fn measured_sample_rate_tracks_real_timestamps() {
        let mut ch = ChannelSeries::new("CH_HW", 0x10b981);
        for i in 0..20u64 {
            ch.push_with_ts(i as f64, 1000 + i * 10); // 10ms period = 100 Hz
        }
        let (fs, measured) = ch.measured_sample_rate_hz();
        assert!(measured);
        assert!((fs - 100.0).abs() < 0.5, "expected ~100 Hz, got {}", fs);
    }

    #[test]
    fn trigger_finder_honors_y_scale_and_y_offset() {
        let mut vals = VecDeque::new();
        for i in 0..100 {
            vals.push_back((i as f64) * 0.1); // raw 0.0..9.9
        }
        // Without offset, crossing 15.0 with y_scale=1.0 is impossible
        assert_eq!(find_trigger_window_start_transformed(&vals, 1.0, 0.0, 40, TriggerMode::Rising, 15.0), None);
        // With y_offset=+10.0, 0..9.9 becomes 10.0..19.9, crossing 15.0 cleanly!
        assert!(find_trigger_window_start_transformed(&vals, 1.0, 10.0, 40, TriggerMode::Rising, 15.0).is_some());
    }
}
