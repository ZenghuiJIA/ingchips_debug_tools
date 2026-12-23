use gpui::{rgb, Hsla};
use hil_desktop_core::{event_bus::WaveformPointsEvent, TelemetrySourceKind};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_POINTS: usize = 4000;
pub const MAX_CHANNELS: usize = 24;
pub const SAMPLE_RATE_HZ: f64 = 50.0;
pub const FFT_WINDOW_POINTS: usize = 1024;

pub const CHANNEL_COLORS: [u32; 8] = [
    0x10b981, 0x06b6d4, 0xf59e0b, 0xf43f5e, 0xa855f7, 0x3b82f6, 0xec4899, 0x84cc16,
];

/// High-contrast channel palette for light themes so bright yellow/lime remain legible (>= 4.5:1).
pub const CHANNEL_COLORS_LIGHT: [u32; 8] = [
    0x047857, 0x0e7490, 0xb45309, 0xbe123c, 0x7e22ce, 0x1d4ed8, 0xbe185d, 0x4d7c0f,
];

/// Configurable waveform UI refresh rate presets (20Hz .. 250Hz).
pub const REFRESH_PRESETS: [(&str, u64); 7] = [
    ("20Hz", 50),
    ("30Hz", 33),
    ("50Hz", 20),
    ("60Hz", 16),
    ("120Hz", 8),
    ("240Hz", 4),
    ("250Hz MAX", 4),
];

/// Time-span window presets for real-timestamp aligned X-axis mode.
pub const TIME_WINDOW_PRESETS_MS: [(&str, u64); 6] = [
    ("1 s", 1_000),
    ("2 s", 2_000),
    ("5 s", 5_000),
    ("10 s", 10_000),
    ("30 s", 30_000),
    ("60 s", 60_000),
];

pub fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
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
pub fn decimate_minmax(values: &[f64], max_buckets: usize) -> Vec<f64> {
    decimate_minmax_indexed(values, max_buckets)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

/// Extract transformed `(timestamp_ms, value)` samples inside `[t_start_ms, t_end_ms]`
/// (including 1 preceding boundary point if available so traces anchor cleanly to the left edge).
pub fn extract_time_window(
    values: &VecDeque<f64>,
    timestamps_ms: &VecDeque<u64>,
    y_scale: f64,
    y_offset: f64,
    t_start_ms: u64,
    t_end_ms: u64,
) -> Vec<(u64, f64)> {
    let n = values.len().min(timestamps_ms.len());
    if n == 0 || t_end_ms <= t_start_ms {
        return Vec::new();
    }
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if timestamps_ms[mid] < t_start_ms {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let start_idx = lo.saturating_sub(1);
    let mut out = Vec::new();
    for i in start_idx..n {
        let ts = timestamps_ms[i];
        if ts > t_end_ms {
            if !out.is_empty() {
                let v = values[i] * y_scale + y_offset;
                if v.is_finite() {
                    out.push((t_end_ms, v));
                }
            }
            break;
        }
        let v = values[i] * y_scale + y_offset;
        if v.is_finite() {
            out.push((ts.max(t_start_ms), v));
        }
    }
    out
}

/// Peak-preserving Min-Max decimation over real-world millisecond timestamps `[t_start_ms, t_end_ms]`.
///
/// Aligns asynchronous multi-rate sources (e.g., 1 kHz Serial + 20 Hz SWD/ELF) onto a single
/// accurate horizontal timeline `nx in [0.0, 1.0]`.
pub fn decimate_minmax_timed(
    samples: &[(u64, f64)],
    t_start_ms: u64,
    t_end_ms: u64,
    max_buckets: usize,
) -> Vec<(f32, f64)> {
    let n = samples.len();
    if n == 0 || t_end_ms <= t_start_ms {
        return Vec::new();
    }
    let span = (t_end_ms - t_start_ms) as f64;
    let to_nx = |ts: u64| -> f32 {
        ((ts.saturating_sub(t_start_ms) as f64) / span).clamp(0.0, 1.0) as f32
    };
    let buckets = max_buckets.max(1);
    if n <= buckets * 2 {
        return samples
            .iter()
            .filter(|(_, v)| v.is_finite())
            .map(|&(ts, v)| (to_nx(ts), v))
            .collect();
    }

    let mut bucket_min: Vec<(u64, f64, bool)> = vec![(0, f64::INFINITY, false); buckets];
    let mut bucket_max: Vec<(u64, f64, bool)> = vec![(0, f64::NEG_INFINITY, false); buckets];
    for &(ts, v) in samples {
        if !v.is_finite() {
            continue;
        }
        let nx = to_nx(ts);
        let b = ((nx * buckets as f32) as usize).min(buckets - 1);
        if !bucket_min[b].2 || v < bucket_min[b].1 {
            bucket_min[b] = (ts, v, true);
        }
        if !bucket_max[b].2 || v > bucket_max[b].1 {
            bucket_max[b] = (ts, v, true);
        }
    }

    let mut out = Vec::with_capacity(buckets * 2);
    for b in 0..buckets {
        let (ts_lo, v_lo, has_lo) = bucket_min[b];
        let (ts_hi, v_hi, has_hi) = bucket_max[b];
        if !has_lo || !has_hi {
            continue;
        }
        if ts_lo == ts_hi && (v_lo - v_hi).abs() < 1e-12 {
            out.push((to_nx(ts_lo), v_lo));
        } else if ts_lo <= ts_hi {
            out.push((to_nx(ts_lo), v_lo));
            out.push((to_nx(ts_hi), v_hi));
        } else {
            out.push((to_nx(ts_hi), v_hi));
            out.push((to_nx(ts_lo), v_lo));
        }
    }
    out
}

/// Lookup the nearest sample value at normalized horizontal coordinate `nx in [0.0, 1.0]`.
pub fn sample_value_at_nx(trace: &[(f32, f64)], nx: f32) -> Option<f64> {
    if trace.is_empty() {
        return None;
    }
    let pos = trace.partition_point(|&(x, _)| x < nx);
    if pos == 0 {
        Some(trace[0].1)
    } else if pos >= trace.len() {
        Some(trace[trace.len() - 1].1)
    } else {
        let (x0, v0) = trace[pos - 1];
        let (x1, v1) = trace[pos];
        if (nx - x0).abs() <= (x1 - nx).abs() {
            Some(v0)
        } else {
            Some(v1)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChannelSeries {
    pub name: String,
    pub raw_channel: String,
    pub source_port: String,
    pub color: Hsla,
    pub visible: bool,
    pub y_scale: f64,
    pub y_offset: f64,
    pub is_simulated: bool,
    pub values: VecDeque<f64>,
    pub timestamps_ms: VecDeque<u64>,
}

#[derive(Debug, Clone)]
pub struct ChannelSummary {
    pub index: usize,
    pub name: String,
    pub display_name: String,
    pub source_port: String,
    pub color: Hsla,
    pub visible: bool,
    pub y_scale: f64,
    pub y_offset: f64,
    pub is_simulated: bool,
    pub min: f64,
    pub max: f64,
    pub last: f64,
}

impl ChannelSeries {
    pub fn new(name: impl Into<String>, color_hex: u32) -> Self {
        Self::new_with_source(name, "HW", color_hex, false)
    }

    pub fn new_with_sim(name: impl Into<String>, color_hex: u32, is_simulated: bool) -> Self {
        let src = if is_simulated { "SIM" } else { "HW" };
        Self::new_with_source(name, src, color_hex, is_simulated)
    }

    pub fn new_with_source(
        name: impl Into<String>,
        source_port: impl Into<String>,
        color_hex: u32,
        is_simulated: bool,
    ) -> Self {
        let nm = name.into();
        let src = source_port.into();
        let raw_ch = nm
            .strip_prefix(&format!("{}:", src))
            .unwrap_or(&nm)
            .to_string();
        Self {
            name: nm,
            raw_channel: raw_ch,
            source_port: src,
            color: rgb(color_hex).into(),
            visible: true,
            y_scale: 1.0,
            y_offset: 0.0,
            is_simulated,
            values: VecDeque::with_capacity(MAX_POINTS),
            timestamps_ms: VecDeque::with_capacity(MAX_POINTS),
        }
    }

    pub fn push_with_ts(&mut self, v: f64, ts_ms: u64) {
        if self.values.len() >= MAX_POINTS {
            self.values.pop_front();
            self.timestamps_ms.pop_front();
        }
        self.values.push_back(v);
        self.timestamps_ms.push_back(ts_ms);
    }

    #[inline]
    pub fn transform(&self, raw: f64) -> f64 {
        raw * self.y_scale + self.y_offset
    }

    /// Return all stored samples transformed into physical display units (`v * y_scale + y_offset`).
    pub fn transformed_values(&self) -> Vec<f64> {
        self.values.iter().map(|&v| self.transform(v)).collect()
    }

    /// Return up to the most recent `max_pts` transformed samples (decoupled from `x_zoom` window
    /// so FFT frequency resolution never collapses when zooming in on a glitch!).
    pub fn transformed_recent_window(&self, pan_offset_pts: usize, max_pts: usize) -> Vec<f64> {
        let total = self.values.len();
        if total == 0 {
            return Vec::new();
        }
        let end = total.saturating_sub(pan_offset_pts).max(1).min(total);
        let start = end.saturating_sub(max_pts);
        self.values
            .iter()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(|&v| self.transform(v))
            .collect()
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

    pub fn matches_source_filter(&self, filter: Option<&str>) -> bool {
        match filter {
            None => true,
            Some(src) => self.source_port.eq_ignore_ascii_case(src),
        }
    }

    pub fn summary(&self, index: usize, collapse_single_source_prefix: bool) -> ChannelSummary {
        let (min, max) = self.min_max();
        let last = self
            .values
            .back()
            .copied()
            .map(|v| self.transform(v))
            .unwrap_or(0.0);
        let display_name = if collapse_single_source_prefix && !self.raw_channel.is_empty() {
            self.raw_channel.clone()
        } else {
            self.name.clone()
        };
        ChannelSummary {
            index,
            name: self.name.clone(),
            display_name,
            source_port: self.source_port.clone(),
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

    pub fn min_max(&self) -> (f64, f64) {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for &v in &self.values {
            let sv = self.transform(v);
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

/// Ingest incoming `WaveformPointsEvent` using source-qualified channel names (`COM3:CH1`, `SWD:rpm`)
/// so same-named channels from multiple open serial ports or Live Watch never alias into one trace.
pub fn ingest_waveform_points_event(chs: &mut Vec<ChannelSeries>, wp: &WaveformPointsEvent) -> bool {
    let incoming_is_sim = wp.source_kind() == TelemetrySourceKind::Simulated
        || wp.points.iter().all(|p| p.channel.starts_with("[SIM]"));
    // Replace startup demo channels cleanly when real hardware telemetry arrives
    if !incoming_is_sim && !chs.is_empty() && chs.iter().all(|c| c.is_simulated) {
        chs.clear();
    }
    let src_tag = if wp.port.trim().is_empty() {
        "UNKNOWN".to_string()
    } else {
        wp.port.trim().to_string()
    };
    let mut updated = false;
    for pt in &wp.points {
        if !pt.value.is_finite() {
            continue;
        }
        let ts = if pt.timestamp_ms > 0 {
            pt.timestamp_ms
        } else {
            now_ms_u64()
        };
        let qualified = wp.qualified_channel_name(&pt.channel);
        if let Some(existing) = chs.iter_mut().find(|c| c.name == qualified) {
            existing.push_with_ts(pt.value, ts);
            updated = true;
        } else if chs.len() < MAX_CHANNELS {
            let color = CHANNEL_COLORS[chs.len() % CHANNEL_COLORS.len()];
            let mut c = ChannelSeries::new_with_source(
                qualified,
                src_tag.clone(),
                color,
                incoming_is_sim,
            );
            c.raw_channel = pt.channel.clone();
            c.push_with_ts(pt.value, ts);
            chs.push(c);
            updated = true;
        }
    }
    updated
}
