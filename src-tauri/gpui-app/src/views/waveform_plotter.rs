#[path = "waveform/canvases.rs"]
pub mod canvases;
#[path = "waveform/elf_panel.rs"]
mod elf_panel;
#[path = "waveform/exporter.rs"]
pub mod exporter;
#[path = "waveform/plotter_view.rs"]
mod plotter_view;
#[path = "waveform/series_store.rs"]
pub mod series_store;
#[path = "waveform/trigger_cursor.rs"]
pub mod trigger_cursor;

pub use plotter_view::WaveformPlotterView;
pub use series_store::{decimate_minmax, decimate_minmax_indexed, ChannelSeries};
pub use trigger_cursor::{
    compute_cursor_delta, find_trigger_window_start, find_trigger_window_start_scaled,
    find_trigger_window_start_transformed, TriggerMode,
};

#[cfg(test)]
mod tests {
    use super::*;
    use hil_desktop_core::event_bus::{WaveformPoint, WaveformPointsEvent};
    use std::collections::VecDeque;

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
        assert_eq!(
            find_trigger_window_start(&vals, 60, TriggerMode::Off, 0.0),
            None
        );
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
        vals[750] = 9.0;
        let dec = decimate_minmax_indexed(&vals, 100);
        let spike = dec.iter().find(|(_, v)| (*v - 9.0).abs() < 1e-6).unwrap();
        assert!(
            (spike.0 - 0.75).abs() < 0.02,
            "expected spike near x=0.75, got {}",
            spike.0
        );
    }

    #[test]
    fn measured_sample_rate_tracks_real_timestamps() {
        let mut ch = ChannelSeries::new("CH_HW", 0x10b981);
        for i in 0..20u64 {
            ch.push_with_ts(i as f64, 1000 + i * 10);
        }
        let (fs, measured) = ch.measured_sample_rate_hz();
        assert!(measured);
        assert!((fs - 100.0).abs() < 0.5, "expected ~100 Hz, got {}", fs);
    }

    #[test]
    fn multi_source_channels_never_alias_and_csv_export_aligns_timestamps_with_scaling() {
        let mut chs = Vec::new();
        series_store::ingest_waveform_points_event(
            &mut chs,
            &WaveformPointsEvent {
                port: "COM3".into(),
                points: vec![WaveformPoint {
                    channel: "CH1".into(),
                    value: 2.0,
                    timestamp_ms: 1000,
                }],
            },
        );
        series_store::ingest_waveform_points_event(
            &mut chs,
            &WaveformPointsEvent {
                port: "COM4".into(),
                points: vec![WaveformPoint {
                    channel: "CH1".into(),
                    value: 5.0,
                    timestamp_ms: 1025,
                }],
            },
        );
        assert_eq!(chs.len(), 2);
        assert_eq!(chs[0].name, "COM3:CH1");
        assert_eq!(chs[1].name, "COM4:CH1");
        chs[0].y_scale = 3.0;
        chs[0].y_offset = 1.0; // 2.0 * 3 + 1 = 7.0
        let csv = exporter::build_aligned_csv(&chs);
        assert!(csv.contains("0,1000,7.000000,"));
        assert!(csv.contains("1,1025,,5.000000"));
        let json = exporter::build_waveform_json(&chs, 0);
        assert!(json.contains("7.0"));
    }

    #[test]
    fn trigger_finder_honors_y_scale_and_y_offset() {
        let mut vals = VecDeque::new();
        for i in 0..100 {
            vals.push_back((i as f64) * 0.1);
        }
        assert_eq!(
            find_trigger_window_start_transformed(&vals, 1.0, 0.0, 40, TriggerMode::Rising, 15.0),
            None
        );
        assert!(
            find_trigger_window_start_transformed(&vals, 1.0, 10.0, 40, TriggerMode::Rising, 15.0)
                .is_some()
        );
    }
}
