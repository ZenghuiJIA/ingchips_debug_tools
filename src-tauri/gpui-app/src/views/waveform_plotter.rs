use crate::i18n::Locale;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, ClipboardItem, Context, Entity,
    Hsla, PathBuilder, Subscription, Window,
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
const CHANNEL_COLORS: [u32; 5] = [0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e, 0xa855f7];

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

/// Peak-preserving Min-Max decimation so high-rate streams (up to 4000 pts @ 240Hz/Unlimited)
/// never stall GPU path tessellation while preserving every transient spike.
fn decimate_minmax(values: &[f64], max_buckets: usize) -> Vec<f64> {
    if values.len() <= max_buckets * 2 {
        return values.to_vec();
    }
    let mut out = Vec::with_capacity(max_buckets * 2);
    let step = values.len() as f64 / max_buckets as f64;
    for b in 0..max_buckets {
        let start = (b as f64 * step) as usize;
        let end = (((b + 1) as f64 * step) as usize).min(values.len()).max(start + 1);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &v in &values[start..end] {
            if v < lo { lo = v; }
            if v > hi { hi = v; }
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
    backend: DesktopBackend,
    pub locale: Locale,
    channels: Arc<Mutex<Vec<ChannelSeries>>>,
    data_dirty: Arc<AtomicBool>,
    paused: bool,
    sim_running: bool,
    sim_tick: u64,
    auto_scale: bool,
    show_fft_spectrum: bool,
    protocol_idx: usize,
    selected_dsp_ch: usize,
    window_points_idx: usize,
    refresh_rate_idx: Arc<AtomicU8>,
    win_select: Entity<SelectState<Vec<String>>>,
    fps_select: Entity<SelectState<Vec<String>>>,
    proto_select: Entity<SelectState<Vec<String>>>,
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
            for i in 0..140 {
                let t = i as f64 / 50.0;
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

        let win_items: Vec<String> = vec!["100 pts".into(), "300 pts".into(), "600 pts".into(), "1500 pts".into(), "3000 pts".into()];
        let win_select = cx.new(|cx| SelectState::new(win_items, Some(IndexPath::default().row(1)), window, cx));
        let fps_items: Vec<String> = REFRESH_PRESETS.iter().map(|(l, _)| (*l).to_string()).collect();
        let fps_select = cx.new(|cx| SelectState::new(fps_items, Some(IndexPath::default().row(3)), window, cx));
        let proto_items: Vec<String> = vec!["Auto (CSV/KV/JSON)".into(), "FireWater".into(), "JustFloat Binary".into(), "Custom Binary".into()];
        let proto_select = cx.new(|cx| SelectState::new(proto_items, Some(IndexPath::default().row(0)), window, cx));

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

        // Configurable refresh-rate wake-up loop (20Hz / 30Hz / 50Hz / 60Hz / 120Hz / 240Hz / Unlimited)
        cx.spawn(async move |this, cx| {
            loop {
                let idx = (rate_ref.load(Ordering::Relaxed) as usize) % REFRESH_PRESETS.len();
                let ms = REFRESH_PRESETS[idx].1;
                cx.background_executor().timer(Duration::from_millis(ms)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.paused && view.data_dirty.swap(false, Ordering::AcqRel) {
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
            sim_tick: 140,
            auto_scale: true,
            show_fft_spectrum: false,
            protocol_idx: 0,
            selected_dsp_ch: 0,
            window_points_idx: 1, // 300 pts
            refresh_rate_idx,
            win_select,
            fps_select,
            proto_select,
            cached_kpi: ("--".into(), "--".into(), "--".into(), "--".into()),
            cached_fft_bins: Vec::new(),
            last_dsp_eval: None,
            _sub_id: sub_id,
            _subscriptions: vec![win_sub, fps_sub, proto_sub],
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

        let window_sizes = [100usize, 300, 600, 1500, 3000];
        let win_pts = window_sizes[self.window_points_idx % window_sizes.len()];
        let primary_ch = snapshot
            .get(self.selected_dsp_ch)
            .filter(|c| !c.values.is_empty())
            .or_else(|| snapshot.iter().find(|c| c.visible && !c.values.is_empty()));
        let primary_name = primary_ch.map(|c| c.name.as_str()).unwrap_or("--");

        // Throttle DSP + Radix-2 FFT recomputation to ~8Hz (120ms) instead of every 60fps frame
        let should_eval_dsp = self
            .last_dsp_eval
            .map_or(true, |t| t.elapsed() >= Duration::from_millis(120));
        if should_eval_dsp {
            if let Some(ch) = primary_ch {
                let total = ch.values.len();
                let skip = total.saturating_sub(win_pts);
                let slice: Vec<f64> = ch.values.iter().skip(skip).copied().collect();
                let stats = measure_waveform(&slice);
                let fft = compute_fft(&slice, 50.0);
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

        // Single-pass visible trace extraction with Min-Max peak-preserving decimation
        let paint_traces: Vec<(Hsla, Vec<f64>)> = snapshot
            .iter()
            .filter(|c| c.visible && c.values.len() >= 2)
            .map(|c| {
                let total = c.values.len();
                let skip = total.saturating_sub(win_pts);
                let raw_slice: Vec<f64> = c.values.iter().skip(skip).copied().collect();
                (c.color, decimate_minmax(&raw_slice, 600))
            })
            .collect();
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
                            .child({
                                let b = Button::new("wave-sim")
                                    .small()
                                    .label(if self.sim_running { "停止 50Hz 仿真" } else { "启动 50Hz 虚拟信号" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_simulation(cx)));
                                if self.sim_running { b.danger() } else { b.primary() }
                            })
                            .child({
                                let b = Button::new("wave-pause")
                                    .small()
                                    .label(if self.paused { "继续采样" } else { "暂停冻结" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.paused = !this.paused;
                                        cx.notify();
                                    }));
                                if self.paused { b.primary() } else { b }
                            })
                            .child({
                                let b = Button::new("wave-scale")
                                    .small()
                                    .label(if self.auto_scale { "自适应 Y 轴" } else { "固定量程 ±15" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.auto_scale = !this.auto_scale;
                                        cx.notify();
                                    }));
                                if self.auto_scale { b.primary() } else { b }
                            })
                            .child(div().w(px(102.)).child(Select::new(&self.win_select).small()))
                            .child(div().w(px(90.)).child(Select::new(&self.fps_select).small()))
                            .child(div().w(px(155.)).child(Select::new(&self.proto_select).small()))
                            .child({
                                let b = Button::new("wave-fft-mode")
                                    .small()
                                    .label(if self.show_fft_spectrum { "FFT 频谱图" } else { "时域波形" })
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
                                    .label("导出 CSV")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let max_len = chs.iter().map(|c| c.values.len()).max().unwrap_or(0);
                                        let mut csv = String::new();
                                        csv.push_str("index");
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
                                    .label("导出 JSON")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let payload = serde_json::json!({
                                            "sample_rate_hz": 50.0,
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
                                    .label("导出 FFT")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.channels.lock().unwrap().clone();
                                        let target_vals: Vec<f64> = chs
                                            .get(this.selected_dsp_ch)
                                            .or_else(|| chs.first())
                                            .map(|c| c.values.iter().copied().collect())
                                            .unwrap_or_default();
                                        let Some(fft) = compute_fft(&target_vals, 50.0) else {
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
                                            if let Some(f) = compute_fft(&vals, 50.0) {
                                                md.push_str(&format!("\nFFT Peak ({}): {:.2} Hz (Mag {:.3})\n", c.name, f.peak_frequency_hz, f.peak_magnitude));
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
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Tag::secondary().small().child(format!("DSP: {}", primary_name))),
                    ),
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
                    .child(kpi_card("FFT 主频峰值", fft_str.clone(), rgb(0xa855f7).into(), card_bg, border, muted_fg)),
            )
            // Main Split Area: GPU Canvas + Channel Sidebar
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .p_3()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Oscilloscope Time-Domain OR FFT Spectrum Canvas
                    .child(if self.show_fft_spectrum {
                        let purple: Hsla = rgb(0xa855f7).into();
                        let emerald: Hsla = rgb(0x10b981).into();
                        let max_freq = fft_bins_snapshot.last().map(|(f, _)| *f).unwrap_or(25.0);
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
                                    .font_family(theme.mono_font_family.clone())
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

                                        for (color, values) in &paint_traces {
                                            let mut pb = PathBuilder::stroke(px(2.2));
                                            let count = values.len();
                                            for (i, &val) in values.iter().enumerate() {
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
                                                window.paint_path(path, *color);
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                v_flex()
                                    .absolute()
                                    .top_2()
                                    .bottom_2()
                                    .left_2()
                                    .justify_between()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(10.))
                                    .text_color(muted_fg)
                                    .child(format!("{:+.1}", y_max))
                                    .child(format!("{:+.1}", y_mid))
                                    .child(format!("{:+.1}", y_min)),
                            )
                            .when(self.paused, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_3()
                                        .child(Tag::warning().small().child("HOLD / 已冻结")),
                                )
                            })
                            .into_any_element()
                    })
                    // Right: Scrollable Channel Cards Sidebar
                    .child(
                        div()
                            .id("wave-ch-scroll")
                            .w(px(240.))
                            .h_full()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(div().text_xs().font_bold().text_color(muted_fg).child("信号通道 (点击选中 DSP · 眼睛显隐)"))
                                    .children(snapshot.iter().enumerate().map(|(idx, ch)| {
                                        let (min, max) = ch.min_max();
                                        let last = ch.values.back().copied().unwrap_or(0.0);
                                        let is_dsp = idx == self.selected_dsp_ch;
                                        v_flex()
                                            .id(("ch-card", idx))
                                            .p_2p5()
                                            .gap_1()
                                            .rounded_lg()
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(if is_dsp { ch.color } else if ch.visible { ch.color.opacity(0.45) } else { border })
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
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(ch.color))
                                                            .child(div().text_xs().font_semibold().child(ch.name.clone()))
                                                            .when(is_dsp, |this| {
                                                                this.child(Tag::info().xsmall().child("DSP"))
                                                            }),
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
                                                div()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_base()
                                                    .font_bold()
                                                    .text_color(if ch.visible { ch.color } else { muted_fg })
                                                    .child(format!("{:+.3}", last)),
                                            )
                                            .child(
                                                div()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_size(px(10.5))
                                                    .text_color(muted_fg)
                                                    .child(format!("Min {:+.1}  ~  Max {:+.1}", min, max)),
                                            )
                                    })),
                            ),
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
