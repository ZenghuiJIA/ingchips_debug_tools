use super::series_store::{ChannelSeries, FFT_WINDOW_POINTS, SAMPLE_RATE_HZ};
use hil_desktop_core::dsp::{compute_fft, measure_waveform};
use std::collections::BTreeMap;

/// Build a multi-channel CSV where ALL values honor `v * y_scale + y_offset` (matching screen KPIs)
/// and multi-rate / multi-source channels are aligned chronologically by `timestamp_ms`.
pub fn build_aligned_csv(chs: &[ChannelSeries]) -> String {
    let mut header = String::from("row,timestamp_ms");
    for c in chs {
        header.push(',');
        let safe_name = c.name.replace(',', "_").replace('"', "'");
        header.push_str(&safe_name);
    }
    header.push('\n');

    if chs.is_empty() {
        return header;
    }

    // Check if all non-empty channels share identical sample length & identical timestamp sequences
    let first_non_empty = chs.iter().find(|c| !c.values.is_empty());
    let Some(ref_ch) = first_non_empty else {
        return header;
    };
    let same_timeline = chs.iter().filter(|c| !c.values.is_empty()).all(|c| {
        c.values.len() == ref_ch.values.len() && c.timestamps_ms == ref_ch.timestamps_ms
    });

    if same_timeline {
        let len = ref_ch.values.len();
        let mut out = header;
        for i in 0..len {
            let ts = ref_ch.timestamps_ms.get(i).copied().unwrap_or(0);
            out.push_str(&format!("{},{}", i, ts));
            for c in chs {
                out.push(',');
                if let Some(&v) = c.values.get(i) {
                    out.push_str(&format!("{:.6}", c.transform(v)));
                }
            }
            out.push('\n');
        }
        return out;
    }

    // Heterogeneous multi-source / multi-rate timeline: align rows chronologically by `(timestamp_ms, sub_seq)`!
    let mut timeline: BTreeMap<(u64, usize), Vec<Option<f64>>> = BTreeMap::new();
    for (ch_idx, c) in chs.iter().enumerate() {
        let mut prev_ts = u64::MAX;
        let mut dup_ord = 0usize;
        for (i, &raw_v) in c.values.iter().enumerate() {
            let ts = c.timestamps_ms.get(i).copied().unwrap_or(i as u64);
            if ts == prev_ts {
                dup_ord += 1;
            } else {
                prev_ts = ts;
                dup_ord = 0;
            }
            let row = timeline
                .entry((ts, dup_ord))
                .or_insert_with(|| vec![None; chs.len()]);
            row[ch_idx] = Some(c.transform(raw_v));
        }
    }

    let mut out = header;
    for (row_idx, ((ts, _), vals)) in timeline.into_iter().enumerate() {
        out.push_str(&format!("{},{}", row_idx, ts));
        for cell in vals {
            out.push(',');
            if let Some(v) = cell {
                out.push_str(&format!("{:.6}", v));
            }
        }
        out.push('\n');
    }
    out
}

/// Build waveform JSON snapshot consistently using transformed physical values (`v * y_scale + y_offset`).
pub fn build_waveform_json(chs: &[ChannelSeries], selected_dsp_ch: usize) -> String {
    let (fs_hz, fs_meas) = chs
        .get(selected_dsp_ch)
        .or_else(|| chs.first())
        .map(|c| c.measured_sample_rate_hz())
        .unwrap_or((SAMPLE_RATE_HZ, false));

    let payload = serde_json::json!({
        "sample_rate_hz": fs_hz,
        "sample_rate_measured": fs_meas,
        "channels": chs.iter().map(|c| {
            let vals = c.transformed_values();
            let stats = measure_waveform(&vals);
            serde_json::json!({
                "name": c.name,
                "source_port": c.source_port,
                "simulated": c.is_simulated,
                "y_scale": c.y_scale,
                "y_offset": c.y_offset,
                "count": vals.len(),
                "min": stats.as_ref().map(|s| s.min),
                "max": stats.as_ref().map(|s| s.max),
                "vpp": stats.as_ref().map(|s| s.peak_to_peak),
                "rms": stats.as_ref().map(|s| s.rms),
                "mean": stats.as_ref().map(|s| s.mean),
                "values": vals,
            })
        }).collect::<Vec<_>>()
    });
    serde_json::to_string_pretty(&payload).unwrap_or_default()
}

/// Build FFT CSV from transformed recent window (`FFT_WINDOW_POINTS`) matching live FFT spectrum.
pub fn build_fft_csv(chs: &[ChannelSeries], selected_dsp_ch: usize, pan_offset_pts: usize) -> Option<String> {
    let target = chs.get(selected_dsp_ch).or_else(|| chs.first())?;
    let vals = target.transformed_recent_window(pan_offset_pts, FFT_WINDOW_POINTS);
    let (fs_hz, _) = target.measured_sample_rate_hz();
    let fft = compute_fft(&vals, fs_hz)?;
    let mut csv = String::from("freq_hz,magnitude\n");
    for (f, m) in &fft.bins {
        csv.push_str(&format!("{:.4},{:.6}\n", f, m));
    }
    Some(csv)
}

/// Build Markdown KPI & FFT summary consistently using transformed physical values.
pub fn build_kpi_markdown(chs: &[ChannelSeries], selected_dsp_ch: usize, pan_offset_pts: usize) -> String {
    let mut md = String::from(
        "| Channel | Source | Samples | Scale/Offset | Min | Max | Mean | Vpp | RMS |\n|---|---|---|---|---|---|---|---|---|\n",
    );
    for c in chs {
        let vals = c.transformed_values();
        if let Some(s) = measure_waveform(&vals) {
            md.push_str(&format!(
                "| {} | {} | {} | ×{:.2} {:+.2} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
                c.name,
                c.source_port,
                vals.len(),
                c.y_scale,
                c.y_offset,
                s.min,
                s.max,
                s.mean,
                s.peak_to_peak,
                s.rms
            ));
        }
    }
    if let Some(c) = chs.get(selected_dsp_ch).or_else(|| chs.first()) {
        let vals = c.transformed_recent_window(pan_offset_pts, FFT_WINDOW_POINTS);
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
    md
}
