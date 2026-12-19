use crate::i18n::loc_text;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerMode {
    Off,
    Rising,
    Falling,
    SingleRising,
}

impl TriggerMode {
    pub const ALL: [TriggerMode; 4] = [
        Self::Off,
        Self::Rising,
        Self::Falling,
        Self::SingleRising,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => loc_text("触发: 关", "觸發: 關", "Trig: Off"),
            Self::Rising => loc_text("触发: 上升沿 ↑", "觸發: 上升沿 ↑", "Trig: Rising ↑"),
            Self::Falling => loc_text("触发: 下降沿 ↓", "觸發: 下降沿 ↓", "Trig: Falling ↓"),
            Self::SingleRising => loc_text("触发: 单次 ↑", "觸發: 單次 ↑", "Trig: Single ↑"),
        }
    }

    pub fn from_label(s: &str) -> Self {
        if s.contains("单次") || s.contains("單次") || s.contains("Single") {
            Self::SingleRising
        } else if s.contains("上升") || s.contains("Rising") {
            Self::Rising
        } else if s.contains("下降") || s.contains("Falling") {
            Self::Falling
        } else {
            Self::Off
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

/// Compute dual-cursor A/B delta metrics: `(idx_a, idx_b, dt_ms, freq_hz, dy)`.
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
