use super::canvases::STACKED_LANES_PER_PAGE;
use super::exporter::{build_aligned_csv, build_fft_csv, build_kpi_markdown, build_waveform_json};
use super::series_store::{
    decimate_minmax_indexed, decimate_minmax_timed, extract_time_window,
    ingest_waveform_points_event, sample_value_at_nx, ChannelSeries, ChannelSummary,
    CHANNEL_COLORS, CHANNEL_COLORS_LIGHT, FFT_WINDOW_POINTS, MAX_POINTS, REFRESH_PRESETS,
    SAMPLE_RATE_HZ, TIME_WINDOW_PRESETS_MS,
};
use super::trigger_cursor::{
    compute_cursor_delta, find_trigger_window_start_transformed, TriggerMode,
};
use crate::i18n::{loc_text, Locale};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{
    div, prelude::*, Bounds, ClipboardItem, Context, Entity, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollWheelEvent, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    dsp::{compute_fft, measure_waveform},
    BackendEvent, DesktopBackend, SWD_ELF_SOURCE_PORT,
};
use std::collections::BTreeSet;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum YAxisMode {
    Auto,
    Locked,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum XAxisMode {
    ByPoints,
    ByTimeMs,
}

pub struct WaveformPlotterView {
    pub(super) backend: DesktopBackend,
    pub locale: Locale,
    pub(super) channels: Arc<Mutex<Vec<ChannelSeries>>>,
    pub(super) data_dirty: Arc<AtomicBool>,
    pub(super) paused: bool,
    pub(super) sim_running: bool,
    pub(super) sim_gen: u64,
    pub(super) is_visible: Arc<AtomicBool>,
    pub(super) sim_tick: u64,
    pub(super) y_axis_mode: YAxisMode,
    pub(super) y_locked_range: (f64, f64),
    pub(super) y_custom_range: (f64, f64),
    pub(super) last_auto_y_range: (f64, f64),
    pub(super) x_axis_mode: XAxisMode,
    pub(super) time_window_idx: usize,
    pub(super) show_fft_spectrum: bool,
    pub(super) fft_db_scale: bool,
    pub(super) fft_hover_nx: Option<f32>,
    pub(super) last_fft_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    pub(super) show_xy_mode: bool,
    pub(super) stacked_mode: bool,
    pub(super) stacked_scroll_offset: usize,
    pub(super) source_filter: Option<String>,
    pub(super) show_elf_panel: bool,
    pub(super) elf_filter_input: Entity<InputState>,
    pub(super) elf_write_input: Entity<InputState>,
    pub(super) last_live_watch_rev: u64,
    pub(super) show_quick_pad: bool,
    pub(super) quick_pad_port: Option<String>,
    pub(super) protocol_idx: usize,
    pub(super) selected_dsp_ch: usize,
    pub(super) window_points_idx: usize,
    pub(super) refresh_rate_idx: Arc<AtomicU8>,
    pub(super) x_zoom: f64,
    pub(super) y_zoom: f64,
    pub(super) pan_offset_pts: usize,
    pub(super) pan_offset_ms: u64,
    pub(super) dragging: bool,
    pub(super) drag_start_x: f32,
    pub(super) drag_start_pan: usize,
    pub(super) drag_start_pan_ms: u64,
    pub(super) hover_nx: Option<f32>,
    pub(super) cursor_mode: bool,
    pub(super) cursor_a_nx: Option<f32>,
    pub(super) cursor_b_nx: Option<f32>,
    pub(super) next_cursor_is_b: bool,
    pub(super) trigger_mode: TriggerMode,
    pub(super) trigger_level: f64,
    pub(super) trigger_armed: bool,
    pub(super) last_canvas_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    source_select: Entity<SelectState<Vec<String>>>,
    last_source_items: Vec<String>,
    pub(super) elf_interval_select: Entity<SelectState<Vec<String>>>,
    y_axis_select: Entity<SelectState<Vec<String>>>,
    y_min_input: Entity<InputState>,
    y_max_input: Entity<InputState>,
    x_axis_select: Entity<SelectState<Vec<String>>>,
    time_win_select: Entity<SelectState<Vec<String>>>,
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
    pub fn new(
        backend: DesktopBackend,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Start clean with no misleading fake `[SIM]` startup traces; real Serial/RTT/TCP/UDP/ELF
        // telemetry streams populate automatically, or user can opt into the 50Hz demo signal.
        let channels = Arc::new(Mutex::new(Vec::<ChannelSeries>::new()));

        let elf_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("筛选 ELF 变量名 / 结构体成员 / 地址...")
        });
        let elf_write_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("在线改值 (用于实时调参/激励波形)...")
        });
        let last_live_watch_rev = backend.live_watch.revision();

        let data_dirty = Arc::new(AtomicBool::new(false));
        let ch_ref = Arc::clone(&channels);
        let dirty_ref = Arc::clone(&data_dirty);
        let sub_id = backend.events.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                let mut chs = ch_ref.lock().unwrap();
                if ingest_waveform_points_event(&mut chs, wp) {
                    dirty_ref.store(true, Ordering::Release);
                }
            }
        });

        let refresh_rate_idx = Arc::new(AtomicU8::new(3)); // Default 60Hz (16ms)
        let rate_ref = Arc::clone(&refresh_rate_idx);

        let init_src_items: Vec<String> = vec!["数据源: 全部".into()];
        let source_select = cx.new(|cx| {
            SelectState::new(
                init_src_items.clone(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let elf_int_items: Vec<String> = hil_desktop_core::LIVE_WATCH_INTERVALS_MS
            .iter()
            .map(|ms| format!("{} ms", ms))
            .collect();
        let init_elf_int_row = hil_desktop_core::LIVE_WATCH_INTERVALS_MS
            .iter()
            .position(|&m| m == backend.live_watch.snapshot().interval_ms)
            .unwrap_or(2);
        let elf_interval_select = cx.new(|cx| {
            SelectState::new(
                elf_int_items,
                Some(IndexPath::default().row(init_elf_int_row)),
                window,
                cx,
            )
        });
        let y_axis_items: Vec<String> = vec![
            "自适应 Y".into(),
            "锁定当前 Y".into(),
            "自定义 Y".into(),
        ];
        let y_axis_select = cx.new(|cx| {
            SelectState::new(y_axis_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let y_min_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Y min");
            st.set_value("0", window, cx);
            st
        });
        let y_max_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Y max");
            st.set_value("4095", window, cx);
            st
        });
        let x_axis_items: Vec<String> = vec![
            "X: 按点数".into(),
            "X: 按时间(ms)".into(),
        ];
        let x_axis_select = cx.new(|cx| {
            SelectState::new(x_axis_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let time_win_items: Vec<String> = TIME_WINDOW_PRESETS_MS
            .iter()
            .map(|(l, _)| (*l).to_string())
            .collect();
        let time_win_select = cx.new(|cx| {
            SelectState::new(time_win_items, Some(IndexPath::default().row(2)), window, cx)
        });
        let win_items: Vec<String> = vec![
            "100 pts".into(),
            "300 pts".into(),
            "600 pts".into(),
            "1500 pts".into(),
            "3000 pts".into(),
        ];
        let win_select =
            cx.new(|cx| SelectState::new(win_items, Some(IndexPath::default().row(1)), window, cx));
        let fps_items: Vec<String> = REFRESH_PRESETS.iter().map(|(l, _)| (*l).to_string()).collect();
        let fps_select =
            cx.new(|cx| SelectState::new(fps_items, Some(IndexPath::default().row(3)), window, cx));
        let proto_items: Vec<String> = vec![
            "Auto (CSV/KV/JSON)".into(),
            "FireWater".into(),
            "JustFloat Binary".into(),
            "Custom Binary".into(),
        ];
        let proto_select = cx.new(|cx| {
            SelectState::new(proto_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let trig_items: Vec<String> = TriggerMode::ALL
            .iter()
            .map(|m| m.label().to_string())
            .collect();
        let trig_select = cx.new(|cx| {
            SelectState::new(trig_items, Some(IndexPath::default().row(0)), window, cx)
        });

        let source_sub = cx.subscribe_in(
            &source_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if chosen.starts_with("数据源: 全部") || chosen == "All" {
                        this.source_filter = None;
                        let row = this.backend.telemetry.global_mode() as usize;
                        this.protocol_idx = row;
                        this.proto_select.update(cx, |s, cx| {
                            s.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
                        });
                    } else {
                        this.source_filter = Some(chosen.clone());
                        let row = this.backend.telemetry.effective_config(chosen).mode as usize;
                        this.protocol_idx = row;
                        this.proto_select.update(cx, |s, cx| {
                            s.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
                        });
                    }
                    this.stacked_scroll_offset = 0;
                    this.last_dsp_eval = None;
                    cx.notify();
                }
            },
        );
        let elf_int_sub = cx.subscribe_in(
            &elf_interval_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(ms) = chosen
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        this.backend.live_watch.set_interval_ms(ms);
                        cx.notify();
                    }
                }
            },
        );
        let y_axis_sub = cx.subscribe_in(
            &y_axis_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    match chosen.as_str() {
                        "锁定当前 Y" => {
                            this.y_axis_mode = YAxisMode::Locked;
                            this.y_locked_range = this.last_auto_y_range;
                            this.y_zoom = 1.0;
                            this.backend.notify_info(format!(
                                "已锁定当前 Y 轴范围 [{:.2}, {:.2}]",
                                this.y_locked_range.0, this.y_locked_range.1
                            ));
                        }
                        "自定义 Y" => {
                            this.y_axis_mode = YAxisMode::Custom;
                            let (lo, hi) = this.last_auto_y_range;
                            if this.y_custom_range == (0.0, 4095.0) && (hi - lo).abs() > 1e-6 {
                                this.y_custom_range = (lo, hi);
                                this.y_min_input.update(cx, |s, cx| {
                                    s.set_value(format!("{:.2}", lo), window, cx);
                                });
                                this.y_max_input.update(cx, |s, cx| {
                                    s.set_value(format!("{:.2}", hi), window, cx);
                                });
                            }
                            this.y_zoom = 1.0;
                        }
                        _ => {
                            this.y_axis_mode = YAxisMode::Auto;
                            this.y_zoom = 1.0;
                        }
                    }
                    cx.notify();
                }
            },
        );
        let y_min_sub = cx.subscribe_in(
            &y_min_input,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_custom_y_range(cx);
                }
            },
        );
        let y_max_sub = cx.subscribe_in(
            &y_max_input,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_custom_y_range(cx);
                }
            },
        );
        let x_axis_sub = cx.subscribe_in(
            &x_axis_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.x_axis_mode = if chosen.contains("时间") {
                        XAxisMode::ByTimeMs
                    } else {
                        XAxisMode::ByPoints
                    };
                    this.x_zoom = 1.0;
                    this.pan_offset_pts = 0;
                    this.pan_offset_ms = 0;
                    this.last_dsp_eval = None;
                    cx.notify();
                }
            },
        );
        let time_win_sub = cx.subscribe_in(
            &time_win_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = TIME_WINDOW_PRESETS_MS
                        .iter()
                        .position(|(l, _)| *l == chosen.as_str())
                    {
                        this.time_window_idx = pos;
                        this.x_zoom = 1.0;
                        this.pan_offset_ms = 0;
                        cx.notify();
                    }
                }
            },
        );
        let win_sub = cx.subscribe_in(
            &win_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.window_points_idx = match chosen.as_str() {
                        "100 pts" => 0,
                        "300 pts" => 1,
                        "600 pts" => 2,
                        "1500 pts" => 3,
                        _ => 4,
                    };
                    this.last_dsp_eval = None;
                    cx.notify();
                }
            },
        );
        let fps_sub = cx.subscribe_in(
            &fps_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = REFRESH_PRESETS.iter().position(|(l, _)| *l == chosen.as_str())
                    {
                        this.refresh_rate_idx.store(pos as u8, Ordering::Relaxed);
                    }
                    cx.notify();
                }
            },
        );
        let proto_sub = cx.subscribe_in(
            &proto_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.protocol_idx = match chosen.as_str() {
                        "FireWater" => 1,
                        "JustFloat Binary" => 2,
                        "Custom Binary" => 3,
                        _ => 0,
                    };
                    let mode =
                        hil_desktop_core::TelemetryParserMode::from_u8(this.protocol_idx as u8);
                    // Scope protocol change to filtered stream source (Serial/RTT/TCP/UDP) if selected,
                    // otherwise update the unified global telemetry router default.
                    let has_custom_schema = if let Some(ref src) = this.source_filter {
                        if !src.eq_ignore_ascii_case(SWD_ELF_SOURCE_PORT)
                            && !src.eq_ignore_ascii_case("swd-live-watch")
                        {
                            this.backend.telemetry.set_source_mode(src, mode);
                            this.backend.notify_info(format!(
                                "{} [{}]: {}",
                                loc_text("数据源协议已切换", "資料源協定已切換", "Source parser"),
                                src,
                                chosen
                            ));
                        }
                        this.backend
                            .telemetry
                            .effective_config(src)
                            .custom_rx_schema
                            .is_some()
                    } else {
                        this.backend.telemetry.set_global_mode(mode);
                        this.backend.notify_info(format!(
                            "{}: {}",
                            loc_text("全局流式协议已切换", "全域串流協定已切換", "Stream parser"),
                            chosen
                        ));
                        this.backend
                            .telemetry
                            .effective_config("__global__")
                            .custom_rx_schema
                            .is_some()
                    };
                    if mode == hil_desktop_core::TelemetryParserMode::CustomBinary
                        && !has_custom_schema
                    {
                        this.backend.notify_warn(
                            "尚未配置自定义二进制协议帧头/字段，请先在「串口终端 → 协议」抽屉配置帧结构",
                        );
                    }
                    cx.notify();
                }
            },
        );
        let trig_sub = cx.subscribe_in(
            &trig_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.trigger_mode = TriggerMode::from_label(chosen);
                    this.trigger_armed = this.trigger_mode == TriggerMode::SingleRising;
                    if this.trigger_armed {
                        this.paused = false;
                    }
                    cx.notify();
                }
            },
        );

        let is_visible = Arc::new(AtomicBool::new(false));
        let vis_ref = Arc::clone(&is_visible);
        cx.spawn(async move |this, cx| loop {
            let idx = (rate_ref.load(Ordering::Relaxed) as usize) % REFRESH_PRESETS.len();
            let ms = if vis_ref.load(Ordering::Relaxed) {
                REFRESH_PRESETS[idx].1
            } else {
                250
            };
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let keep = this
                .update(cx, |view, cx| {
                    let vis = view.is_visible.load(Ordering::Relaxed);
                    let lw_rev = view.backend.live_watch.revision();
                    let lw_changed = lw_rev != view.last_live_watch_rev;
                    if lw_changed {
                        view.last_live_watch_rev = lw_rev;
                    }
                    let dirty = !view.paused && view.data_dirty.swap(false, Ordering::AcqRel);
                    if vis && (dirty || lw_changed) {
                        if dirty {
                            view.check_single_shot_trigger();
                        }
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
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
            y_axis_mode: YAxisMode::Auto,
            y_locked_range: (-15.0, 15.0),
            y_custom_range: (0.0, 4095.0),
            last_auto_y_range: (-12.0, 12.0),
            x_axis_mode: XAxisMode::ByPoints,
            time_window_idx: 2,
            show_fft_spectrum: false,
            fft_db_scale: false,
            fft_hover_nx: None,
            last_fft_bounds: Arc::new(Mutex::new(None)),
            show_xy_mode: false,
            stacked_mode: false,
            stacked_scroll_offset: 0,
            source_filter: None,
            show_elf_panel: false,
            elf_filter_input,
            elf_write_input,
            last_live_watch_rev,
            show_quick_pad: false,
            quick_pad_port: None,
            protocol_idx: 0,
            selected_dsp_ch: 0,
            window_points_idx: 1,
            refresh_rate_idx,
            x_zoom: 1.0,
            y_zoom: 1.0,
            pan_offset_pts: 0,
            pan_offset_ms: 0,
            dragging: false,
            drag_start_x: 0.0,
            drag_start_pan: 0,
            drag_start_pan_ms: 0,
            hover_nx: None,
            cursor_mode: false,
            cursor_a_nx: None,
            cursor_b_nx: None,
            next_cursor_is_b: false,
            trigger_mode: TriggerMode::Off,
            trigger_level: 0.0,
            trigger_armed: false,
            last_canvas_bounds: Arc::new(Mutex::new(None)),
            source_select,
            last_source_items: init_src_items,
            elf_interval_select,
            y_axis_select,
            y_min_input,
            y_max_input,
            x_axis_select,
            time_win_select,
            win_select,
            fps_select,
            proto_select,
            trig_select,
            cached_kpi: ("--".into(), "--".into(), "--".into(), "--".into()),
            cached_fft_bins: Vec::new(),
            last_dsp_eval: None,
            _sub_id: sub_id,
            _subscriptions: vec![
                source_sub,
                elf_int_sub,
                y_axis_sub,
                y_min_sub,
                y_max_sub,
                x_axis_sub,
                time_win_sub,
                win_sub,
                fps_sub,
                proto_sub,
                trig_sub,
            ],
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

    #[cfg(test)]
    pub fn test_channel_names(&self) -> Vec<String> {
        self.channels
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn test_exercise_batch2_ui(&mut self, cx: &mut Context<Self>) {
        self.show_elf_panel = true;
        self.x_axis_mode = XAxisMode::ByTimeMs;
        self.y_axis_mode = YAxisMode::Locked;
        self.y_locked_range = (0.0, 4095.0);
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_enable_custom_y_and_stacked(&mut self, lo: f64, hi: f64, cx: &mut Context<Self>) {
        self.y_axis_mode = YAxisMode::Custom;
        self.y_custom_range = (lo, hi);
        self.stacked_mode = true;
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_exercise_xy_fft_freeze_and_trigger(&mut self, cx: &mut Context<Self>) {
        self.stacked_mode = false;
        self.show_xy_mode = true;
        self.show_fft_spectrum = true;
        self.fft_db_scale = true;
        self.paused = true;
        self.trigger_mode = TriggerMode::Rising;
        self.trigger_armed = true;
        self.cursor_mode = true;
        self.cursor_a_nx = Some(0.25);
        self.cursor_b_nx = Some(0.75);
        cx.notify();
    }

    pub(super) fn effective_visible_pts(&self) -> usize {
        let window_sizes = [100usize, 300, 600, 1500, 3000];
        let base = window_sizes[self.window_points_idx % window_sizes.len()];
        ((base as f64) / self.x_zoom.clamp(0.5, 20.0))
            .round()
            .clamp(16.0, MAX_POINTS as f64) as usize
    }

    pub(super) fn effective_time_span_ms(&self) -> u64 {
        let base_ms = TIME_WINDOW_PRESETS_MS[self.time_window_idx % TIME_WINDOW_PRESETS_MS.len()].1;
        ((base_ms as f64) / self.x_zoom.clamp(0.25, 32.0))
            .round()
            .clamp(100.0, 300_000.0) as u64
    }

    fn apply_custom_y_range(&mut self, cx: &mut Context<Self>) {
        let lo = self.y_min_input.read(cx).value().trim().parse::<f64>();
        let hi = self.y_max_input.read(cx).value().trim().parse::<f64>();
        match (lo, hi) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() && b > a => {
                self.y_custom_range = (a, b);
                self.y_axis_mode = YAxisMode::Custom;
                self.y_zoom = 1.0;
                self.backend
                    .notify_success(format!("已应用自定义 Y 轴范围 [{:.2}, {:.2}]", a, b));
                cx.notify();
            }
            _ => {
                self.backend
                    .notify_warn("请输入合法的 Y 轴下限与上限，且上限必须大于下限");
            }
        }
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
                let prev = ch.transform(ch.values[n - 2]);
                let curr = ch.transform(ch.values[n - 1]);
                if prev < self.trigger_level
                    && curr >= self.trigger_level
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
                        "{} ({:+.2})",
                        loc_text("单次上升沿触发已捕获", "單次上升沿觸發已捕獲", "Single-shot rising trigger captured"),
                        self.trigger_level
                    ));
                }
            }
        }
    }

    pub(super) fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.x_zoom = 1.0;
        self.y_zoom = 1.0;
        self.pan_offset_pts = 0;
        self.pan_offset_ms = 0;
        self.stacked_scroll_offset = 0;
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

    pub(super) fn toggle_simulation(&mut self, cx: &mut Context<Self>) {
        self.sim_running = !self.sim_running;
        self.sim_gen = self.sim_gen.wrapping_add(1);
        let my_gen = self.sim_gen;
        if self.sim_running {
            // Seed an initial window immediately so clicking 50Hz Demo draws right away
            if !self.channels.lock().unwrap().iter().any(|c| c.is_simulated) {
                for _ in 0..80 {
                    self.step_simulation();
                }
            }
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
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

    pub(super) fn handle_canvas_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y) / 30.0,
        };
        if dy.abs() < 1e-4 {
            return;
        }
        if self.stacked_mode && ev.modifiers.control {
            if dy < 0.0 {
                let total_vis = self
                    .channels
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|c| c.visible && c.matches_source_filter(self.source_filter.as_deref()))
                    .count();
                let max_off = total_vis.saturating_sub(STACKED_LANES_PER_PAGE);
                self.stacked_scroll_offset = (self.stacked_scroll_offset + 1).min(max_off);
            } else {
                self.stacked_scroll_offset = self.stacked_scroll_offset.saturating_sub(1);
            }
            cx.notify();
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

    pub(super) fn handle_canvas_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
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
            self.drag_start_pan_ms = self.pan_offset_ms;
            self.paused = true;
            cx.notify();
        }
    }

    pub(super) fn handle_canvas_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let nx = self.map_pos_to_nx(ev.position.x);
        let mut changed = self.hover_nx != nx;
        self.hover_nx = nx;
        if self.dragging {
            if let Some(b) = *self.last_canvas_bounds.lock().unwrap() {
                let w = f32::from(b.size.width).max(1.0);
                let dx_px = f32::from(ev.position.x) - self.drag_start_x;
                match self.x_axis_mode {
                    XAxisMode::ByPoints => {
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
                        let next_pan = (self.drag_start_pan as isize + delta_pts)
                            .clamp(0, max_pan as isize) as usize;
                        if next_pan != self.pan_offset_pts {
                            self.pan_offset_pts = next_pan;
                            changed = true;
                        }
                    }
                    XAxisMode::ByTimeMs => {
                        let span_ms = self.effective_time_span_ms() as f64;
                        let delta_ms = ((dx_px as f64 / w as f64) * span_ms).round() as i64;
                        let next_pan = (self.drag_start_pan_ms as i64 + delta_ms)
                            .clamp(0, 3_600_000) as u64;
                        if next_pan != self.pan_offset_ms {
                            self.pan_offset_ms = next_pan;
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn handle_canvas_mouse_up(&mut self, _ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.dragging {
            self.dragging = false;
            cx.notify();
        }
    }

    fn filtered_channels_snapshot(&self) -> Vec<ChannelSeries> {
        let filter = self.source_filter.as_deref();
        self.channels
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.matches_source_filter(filter))
            .cloned()
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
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
        let viewing_elf_source = self.source_filter.as_deref().map_or(false, |s| {
            s.eq_ignore_ascii_case(SWD_ELF_SOURCE_PORT) || s.eq_ignore_ascii_case("swd-live-watch")
        });
        let lw_snap = self.backend.live_watch.snapshot();
        let elf_btn_lbl = if lw_snap.streaming {
            format!(
                "{} ({}·运行中)",
                loc_text("ELF 直采", "ELF 直採", "ELF Watch"),
                lw_snap.entries.len()
            )
        } else if !lw_snap.entries.is_empty() {
            format!(
                "{} ({})",
                loc_text("ELF 直采", "ELF 直採", "ELF Watch"),
                lw_snap.entries.len()
            )
        } else {
            loc_text("ELF 变量直采", "ELF 變數直採", "ELF Direct Watch").to_string()
        };

        v_flex()
            .w_full()
            .bg(card_bg)
            .border_b_1()
            .border_color(border)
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
                                let b = Button::new("wave-elf-panel-btn")
                                    .small()
                                    .label(elf_btn_lbl)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_elf_panel = !this.show_elf_panel;
                                        cx.notify();
                                    }));
                                if lw_snap.streaming || self.show_elf_panel {
                                    b.primary()
                                } else {
                                    b
                                }
                            })
                            .child(div().w(rem_px(142.)).child(Select::new(&self.source_select).small()))
                            .child({
                                let b = Button::new("wave-sim")
                                    .small()
                                    .label(if self.sim_running {
                                        loc_text("停止演示", "停止示範", "Stop Demo")
                                    } else {
                                        loc_text("50Hz 演示", "50Hz 示範", "50Hz Demo")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_simulation(cx)));
                                if self.sim_running { b.danger() } else { b.ghost() }
                            })
                            .child({
                                let b = Button::new("wave-pause")
                                    .small()
                                    .label(if self.paused {
                                        loc_text("继续采样", "繼續採樣", "Resume")
                                    } else {
                                        loc_text("暂停冻结", "暫停凍結", "Freeze")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.paused = !this.paused;
                                        if !this.paused {
                                            this.pan_offset_pts = 0;
                                            this.pan_offset_ms = 0;
                                        }
                                        cx.notify();
                                    }));
                                if self.paused { b.primary() } else { b }
                            })
                            .child(div().w(rem_px(108.)).child(Select::new(&self.y_axis_select).small()))
                            .when(self.y_axis_mode == YAxisMode::Locked, |this| {
                                this.child(
                                    Button::new("wave-y-relock")
                                        .small()
                                        .ghost()
                                        .label(loc_text("重抓Y", "重抓Y", "Re-Lock"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.y_locked_range = this.last_auto_y_range;
                                            this.y_zoom = 1.0;
                                            this.backend.notify_info(format!(
                                                "已重新锁定 Y 轴 [{:.2}, {:.2}]",
                                                this.y_locked_range.0, this.y_locked_range.1
                                            ));
                                            cx.notify();
                                        })),
                                )
                            })
                            .child({
                                let b = Button::new("wave-stacked")
                                    .small()
                                    .label(if self.stacked_mode {
                                        loc_text("分图模式", "分圖模式", "Stacked")
                                    } else {
                                        loc_text("叠加模式", "疊加模式", "Overlay")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stacked_mode = !this.stacked_mode;
                                        this.stacked_scroll_offset = 0;
                                        cx.notify();
                                    }));
                                if self.stacked_mode { b.primary() } else { b }
                            })
                            .child(div().w(rem_px(116.)).child(Select::new(&self.x_axis_select).small()))
                            .child(if self.x_axis_mode == XAxisMode::ByTimeMs {
                                div()
                                    .w(rem_px(82.))
                                    .child(Select::new(&self.time_win_select).small())
                                    .into_any_element()
                            } else {
                                div()
                                    .w(rem_px(102.))
                                    .child(Select::new(&self.win_select).small())
                                    .into_any_element()
                            })
                            .child(div().w(rem_px(96.)).child(Select::new(&self.fps_select).small()))
                            .child(if viewing_elf_source {
                                Tag::success()
                                    .small()
                                    .child(loc_text(
                                        "SWD 内存直读 · 免协议",
                                        "SWD 記憶體直讀 · 免協定",
                                        "SWD Direct · Zero-Proto",
                                    ))
                                    .into_any_element()
                            } else {
                                div()
                                    .w(rem_px(155.))
                                    .child(Select::new(&self.proto_select).small())
                                    .into_any_element()
                            })
                            .child({
                                let b = Button::new("wave-fft-mode")
                                    .small()
                                    .label(if self.show_fft_spectrum {
                                        loc_text("FFT 频谱", "FFT 頻譜", "FFT Spectrum")
                                    } else {
                                        loc_text("时域波形", "時域波形", "Time Domain")
                                    })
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
                                    .label(loc_text("XY 相位图", "XY 相位圖", "XY Phase"))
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
                                        let chs = this.filtered_channels_snapshot();
                                        let csv = build_aligned_csv(&chs);
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("CSV Waveform", &["csv"])
                                                        .set_file_name("waveform_capture.csv")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, csv)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "{}: {}",
                                                        loc_text("波形 CSV 已导出至", "波形 CSV 已匯出至", "CSV exported to"),
                                                        p.display()
                                                    )),
                                                    Err(e) => backend.notify_error(format!("CSV Error: {}", e)),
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
                                        let chs = this.filtered_channels_snapshot();
                                        let json_str = build_waveform_json(&chs, this.selected_dsp_ch);
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("JSON Waveform", &["json"])
                                                        .set_file_name("waveform_capture.json")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, json_str)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "{}: {}",
                                                        loc_text("波形 JSON 已导出至", "波形 JSON 已匯出至", "JSON exported to"),
                                                        p.display()
                                                    )),
                                                    Err(e) => backend.notify_error(format!("JSON Error: {}", e)),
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
                                        let chs = this.filtered_channels_snapshot();
                                        let Some(csv) = build_fft_csv(&chs, this.selected_dsp_ch, this.pan_offset_pts) else {
                                            this.backend.notify_warn(loc_text(
                                                "采样点不足，暂无 FFT 频谱可导出",
                                                "採樣點不足，暫無 FFT 頻譜可匯出",
                                                "Not enough samples for FFT export",
                                            ));
                                            return;
                                        };
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("FFT Spectrum CSV", &["csv"])
                                                        .set_file_name("fft_spectrum.csv")
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, csv)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "FFT -> {}",
                                                        p.display()
                                                    )),
                                                    Err(e) => backend.notify_error(format!("FFT Error: {}", e)),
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
                                    .label(loc_text("复制摘要", "複製摘要", "Copy KPI"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let chs = this.filtered_channels_snapshot();
                                        let md = build_kpi_markdown(&chs, this.selected_dsp_ch, this.pan_offset_pts);
                                        cx.write_to_clipboard(ClipboardItem::new_string(md));
                                        this.backend.notify_success(loc_text(
                                            "已复制全通道物理量纲 DSP/FFT 指标摘要 (Markdown)",
                                            "已複製全通道物理量綱 DSP/FFT 指標摘要 (Markdown)",
                                            "Copied scaled DSP/FFT summary (Markdown)",
                                        ));
                                    })),
                            )
                            .child(
                                Button::new("wave-clear")
                                    .small()
                                    .ghost()
                                    .label(loc_text("清空", "清空", "Clear"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        for ch in this.channels.lock().unwrap().iter_mut() {
                                            ch.values.clear();
                                            ch.timestamps_ms.clear();
                                        }
                                        this.pan_offset_pts = 0;
                                        this.last_dsp_eval = None;
                                        this.cached_fft_bins.clear();
                                        this.cached_kpi =
                                            ("--".into(), "--".into(), "--".into(), "--".into());
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when(self.sim_running || has_sim_only, |this| {
                                this.child(
                                    Tag::warning()
                                        .small()
                                        .child(loc_text("SIM 仿真数据", "SIM 模擬資料", "SIM Data")),
                                )
                            })
                            .child(Tag::info().small().child(format!(
                                "Fs: {:.1} Hz ({})",
                                eff_fs_hz,
                                if fs_measured {
                                    loc_text("实测", "實測", "Measured")
                                } else {
                                    loc_text("默认", "預設", "Default")
                                }
                            )))
                            .child(Tag::secondary().small().child(format!("DSP: {}", primary_name))),
                    ),
            )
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
                            .child(div().w(rem_px(142.)).child(Select::new(&self.trig_select).xsmall()))
                            .when(self.y_axis_mode == YAxisMode::Custom, |this| {
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(rem_px(10.5))
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Y:"),
                                        )
                                        .child(
                                            div()
                                                .w(rem_px(76.))
                                                .child(Input::new(&self.y_min_input).xsmall()),
                                        )
                                        .child(
                                            div()
                                                .text_size(rem_px(10.5))
                                                .text_color(cx.theme().muted_foreground)
                                                .child("~"),
                                        )
                                        .child(
                                            div()
                                                .w(rem_px(76.))
                                                .child(Input::new(&self.y_max_input).xsmall()),
                                        )
                                        .child(
                                            Button::new("wave-y-custom-apply")
                                                .xsmall()
                                                .primary()
                                                .label(loc_text("应用", "套用", "Apply"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_custom_y_range(cx);
                                                })),
                                        ),
                                )
                            })
                            .when(self.trigger_mode != TriggerMode::Off, |this| {
                                this.child(
                                    Button::new("trig-lvl-down")
                                        .xsmall()
                                        .ghost()
                                        .label(loc_text("-步进", "-步進", "-Step"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let step = this
                                                .channels
                                                .lock()
                                                .unwrap()
                                                .get(this.selected_dsp_ch)
                                                .map(|c| {
                                                    let (mn, mx) = c.min_max();
                                                    ((mx - mn) * 0.05).max(0.01)
                                                })
                                                .unwrap_or(1.0);
                                            this.trigger_level -= step;
                                            cx.notify();
                                        })),
                                )
                                .child(Tag::warning().xsmall().child(format!(
                                    "{} {:+.2}",
                                    loc_text("电平", "電平", "Lvl"),
                                    self.trigger_level
                                )))
                                .child(
                                    Button::new("trig-lvl-up")
                                        .xsmall()
                                        .ghost()
                                        .label(loc_text("+步进", "+步進", "+Step"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let step = this
                                                .channels
                                                .lock()
                                                .unwrap()
                                                .get(this.selected_dsp_ch)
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
                                        .label(loc_text("归零", "歸零", "Zero"))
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
                                        .label(if self.trigger_armed {
                                            loc_text("待触发...", "待觸發...", "Armed...")
                                        } else {
                                            loc_text("重新待命", "重新待命", "Re-Arm")
                                        })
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
                                    .label(if self.cursor_mode {
                                        loc_text("双游标 A/B (开)", "雙游標 A/B (開)", "Cursors A/B (On)")
                                    } else {
                                        loc_text("拖拽平移 / 游标", "拖拽平移 / 游標", "Pan / Cursors")
                                    })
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
                                    .label(format!(
                                        "{} ({:.1}x / Y:{:.1}x)",
                                        loc_text("复位", "復位", "Reset"),
                                        self.x_zoom,
                                        self.y_zoom
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| this.reset_view(cx))),
                            )
                            .child({
                                let b = Button::new("wave-quick-pad")
                                    .xsmall()
                                    .label(if self.show_quick_pad {
                                        loc_text("收起 VOFA+ 调参", "收起 VOFA+ 調參", "Hide Quick Pad")
                                    } else {
                                        loc_text("VOFA+ 快捷调参条", "VOFA+ 快捷調參條", "VOFA+ Quick Pad")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_quick_pad = !this.show_quick_pad;
                                        cx.notify();
                                    }));
                                if self.show_quick_pad { b.primary() } else { b }
                            }),
                    )
                    .child(
                        div()
                            .text_size(rem_px(10.5))
                            .text_color(cx.theme().muted_foreground)
                            .child(loc_text(
                                "滚轮缩放X · Shift+滚轮缩放Y · Ctrl+滚轮翻页分图 · 左键平移 · 右键置游标B · 双击复位",
                                "滾輪縮放X · Shift+滾輪縮放Y · Ctrl+滾輪翻頁分圖 · 左鍵平移 · 右鍵置游標B · 雙擊復位",
                                "Wheel: Zoom X · Shift+Wheel: Zoom Y · Ctrl+Wheel: Scroll Lanes · Drag: Pan · RClick: Cursor B",
                            )),
                    ),
            )
    }

    #[inline(never)]
    fn render_quick_control_bar(
        &self,
        card_bg: Hsla,
        border: Hsla,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
            Some(p) => format!("VOFA+ {}: {}", loc_text("串口", "序列埠", "Port"), p),
            None if active_ports.len() > 1 => format!(
                "{} ({})",
                loc_text("请选择目标串口", "請選擇目標序列埠", "Select Target Port"),
                active_ports.len()
            ),
            None => loc_text("未连接串口 (请先打开串口)", "未連線序列埠 (請先開啟)", "No Serial Connected").into(),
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
                                Some(cur) => match ports.iter().position(|p| p == cur) {
                                    Some(i) if i + 1 < ports.len() => Some(ports[i + 1].clone()),
                                    _ => Some(ports[0].clone()),
                                },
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
                                this.backend.notify_warn(loc_text(
                                    "当前打开了多个串口，请先点击左侧按钮选择目标串口",
                                    "目前開啟了多個序列埠，請先點擊左側按鈕選擇目標序列埠",
                                    "Multiple ports open; click left button to choose target port",
                                ));
                            } else {
                                this.backend.notify_warn(loc_text(
                                    "请先在串口终端打开物理串口或 VCOM0",
                                    "請先在序列埠終端開啟實體序列埠或 VCOM0",
                                    "Please open a serial port first",
                                ));
                            }
                            return;
                        };
                        match this.backend.serial.send(port, cmd.as_bytes()) {
                            Ok(_) => this
                                .backend
                                .notify_success(format!("TX {} → {}", cmd.trim(), port)),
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
            .w(rem_px(252.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .text_color(muted_fg)
                            .child(loc_text(
                                "信号通道 (点击选 DSP · 眼睛显隐)",
                                "訊號通道 (點擊選 DSP · 眼睛顯隱)",
                                "Channels (Click for DSP · Eye Toggle)",
                            )),
                    )
                    .children(summaries.iter().map(|ch| {
                        let idx = ch.index;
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
                            .bg(if is_dsp {
                                ch.color.opacity(0.09)
                            } else {
                                card_bg
                            })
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
                                            .child(
                                                div()
                                                    .w(rem_px(8.))
                                                    .h(rem_px(8.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(ch.color),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child(ch.display_name.clone()),
                                            )
                                            .when(ch.is_simulated, |this| {
                                                this.child(Tag::warning().xsmall().child("SIM"))
                                            })
                                            .when(is_dsp, |this| {
                                                this.child(Tag::info().xsmall().child("DSP"))
                                            }),
                                    )
                                    .child(
                                        Button::new(("ch-eye", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(if ch.visible {
                                                IconName::Eye
                                            } else {
                                                IconName::EyeOff
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(c) =
                                                    this.channels.lock().unwrap().get_mut(idx)
                                                {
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
                                                        if let Some(c) = this
                                                            .channels
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(idx)
                                                        {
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
                                                        if let Some(c) = this
                                                            .channels
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(idx)
                                                        {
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
                                                        if let Some(c) = this
                                                            .channels
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(idx)
                                                        {
                                                            c.y_scale =
                                                                (c.y_scale * 2.0).min(1000.0);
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
                                                        if let Some(c) = this
                                                            .channels
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(idx)
                                                        {
                                                            let (mn, mx) = c.min_max();
                                                            c.y_offset -=
                                                                ((mx - mn) * 0.1).max(0.5);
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
                                                        if let Some(c) = this
                                                            .channels
                                                            .lock()
                                                            .unwrap()
                                                            .get_mut(idx)
                                                        {
                                                            let (mn, mx) = c.min_max();
                                                            c.y_offset +=
                                                                ((mx - mn) * 0.1).max(0.5);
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
                                    .text_size(rem_px(10.0))
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(format!(
                                        "[{}] Min {:+.1} ~ Max {:+.1}{}{}",
                                        ch.source_port,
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        let vis_pts = self.effective_visible_pts();
        let src_filter = self.source_filter.clone();

        let active_stream_sources = self.backend.telemetry.active_sources();
        let lw_has_entries = !self.backend.live_watch.snapshot().entries.is_empty()
            || self.backend.live_watch.is_streaming();

        let time_span_ms = self.effective_time_span_ms();
        let (
            summaries,
            available_sources,
            primary_name,
            eff_fs_hz,
            fs_measured,
            has_sim_only,
            primary_slice,
            primary_fft_window,
            primary_ts,
            visible_slices,
            paint_traces,
            time_axis_labels,
        ) = {
            let chs = self.channels.lock().unwrap();
            let distinct_sources: BTreeSet<String> = chs
                .iter()
                .filter(|c| !c.is_simulated)
                .map(|c| c.source_port.clone())
                .collect();
            let collapse_prefix = src_filter.is_some() || distinct_sources.len() <= 1;
            let mut src_set: BTreeSet<String> = chs
                .iter()
                .map(|c| c.source_port.clone())
                .collect();
            for s in &active_stream_sources {
                src_set.insert(s.source_id.clone());
            }
            if lw_has_entries {
                src_set.insert(SWD_ELF_SOURCE_PORT.to_string());
            }
            let available_sources: Vec<String> = src_set.into_iter().collect();

            let summaries: Vec<ChannelSummary> = chs
                .iter()
                .enumerate()
                .filter(|(_, c)| c.matches_source_filter(src_filter.as_deref()))
                .map(|(idx, c)| {
                    let mut s = c.summary(idx, collapse_prefix);
                    if !is_dark {
                        s.color =
                            gpui::rgb(CHANNEL_COLORS_LIGHT[idx % CHANNEL_COLORS_LIGHT.len()]).into();
                    }
                    s
                })
                .collect();
            let has_sim_only = !chs.is_empty() && chs.iter().all(|c| c.is_simulated);
            let primary_ch = chs
                .get(self.selected_dsp_ch)
                .filter(|c| {
                    !c.values.is_empty() && c.matches_source_filter(src_filter.as_deref())
                })
                .or_else(|| {
                    chs.iter().find(|c| {
                        c.visible
                            && !c.values.is_empty()
                            && c.matches_source_filter(src_filter.as_deref())
                    })
                });
            let primary_name = primary_ch
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "--".to_string());
            let (eff_fs_hz, fs_measured) = primary_ch
                .map(|c| c.measured_sample_rate_hz())
                .unwrap_or((SAMPLE_RATE_HZ, false));

            let trig_start = if self.x_axis_mode == XAxisMode::ByPoints && self.pan_offset_pts == 0 {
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
                    .map(|&v| ch.transform(v))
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
            let primary_fft_window: Vec<f64> = primary_ch
                .map(|c| c.transformed_recent_window(self.pan_offset_pts, FFT_WINDOW_POINTS))
                .unwrap_or_default();

            let (visible_slices, paint_traces, time_axis_labels) =
                if self.x_axis_mode == XAxisMode::ByTimeMs {
                    let latest_ts = chs
                        .iter()
                        .filter(|c| c.visible && c.matches_source_filter(src_filter.as_deref()))
                        .filter_map(|c| c.timestamps_ms.back().copied())
                        .max()
                        .unwrap_or(0);
                    let t_end = latest_ts.saturating_sub(self.pan_offset_ms);
                    let t_start = t_end.saturating_sub(time_span_ms);
                    let mut vis_sl = Vec::new();
                    let mut traces = Vec::new();
                    for (idx, c) in chs.iter().enumerate() {
                        if !c.visible || !c.matches_source_filter(src_filter.as_deref()) {
                            continue;
                        }
                        let col = if is_dark {
                            c.color
                        } else {
                            gpui::rgb(CHANNEL_COLORS_LIGHT[idx % CHANNEL_COLORS_LIGHT.len()]).into()
                        };
                        let disp = if collapse_prefix && !c.raw_channel.is_empty() {
                            c.raw_channel.clone()
                        } else {
                            c.name.clone()
                        };
                        let timed = extract_time_window(
                            &c.values,
                            &c.timestamps_ms,
                            c.y_scale,
                            c.y_offset,
                            t_start,
                            t_end,
                        );
                        if timed.len() >= 2 {
                            let vals_only: Vec<f64> = timed.iter().map(|(_, v)| *v).collect();
                            let dec = decimate_minmax_timed(&timed, t_start, t_end, 600);
                            vis_sl.push((disp.clone(), col, vals_only));
                            traces.push((disp, col, dec));
                        }
                    }
                    let fmt_rel = |offset_ms: u64| -> String {
                        if offset_ms == 0 {
                            "0.0s".into()
                        } else if offset_ms >= 1000 {
                            format!("-{:.2}s", offset_ms as f64 / 1000.0)
                        } else {
                            format!("-{}ms", offset_ms)
                        }
                    };
                    let labels = Some((
                        fmt_rel(self.pan_offset_ms + time_span_ms),
                        fmt_rel(self.pan_offset_ms + time_span_ms / 2),
                        fmt_rel(self.pan_offset_ms),
                    ));
                    (vis_sl, traces, labels)
                } else {
                    let vis_sl: Vec<(String, Hsla, Vec<f64>)> = chs
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.visible && c.matches_source_filter(src_filter.as_deref()))
                        .map(|(idx, c)| {
                            let col = if is_dark {
                                c.color
                            } else {
                                gpui::rgb(CHANNEL_COLORS_LIGHT[idx % CHANNEL_COLORS_LIGHT.len()])
                                    .into()
                            };
                            let disp = if collapse_prefix && !c.raw_channel.is_empty() {
                                c.raw_channel.clone()
                            } else {
                                c.name.clone()
                            };
                            (disp, col, slice_for(c).0)
                        })
                        .filter(|(_, _, sl)| sl.len() >= 2)
                        .collect();
                    let traces: Vec<(String, Hsla, Vec<(f32, f64)>)> = vis_sl
                        .iter()
                        .map(|(n, col, sl)| (n.clone(), *col, decimate_minmax_indexed(sl, 600)))
                        .collect();
                    (vis_sl, traces, None)
                };

            (
                summaries,
                available_sources,
                primary_name,
                eff_fs_hz,
                fs_measured,
                has_sim_only,
                primary_slice,
                primary_fft_window,
                primary_ts,
                visible_slices,
                paint_traces,
                time_axis_labels,
            )
        };

        let auto_y_range = {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for (_, _, sl) in &visible_slices {
                for &v in sl {
                    if v < lo {
                        lo = v;
                    }
                    if v > hi {
                        hi = v;
                    }
                }
            }
            if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
                (-12.0, 12.0)
            } else {
                let pad = (hi - lo) * 0.12;
                (lo - pad, hi + pad)
            }
        };
        if !visible_slices.is_empty() {
            self.last_auto_y_range = auto_y_range;
        }
        let (raw_y_min, raw_y_max) = match self.y_axis_mode {
            YAxisMode::Auto => auto_y_range,
            YAxisMode::Locked => self.y_locked_range,
            YAxisMode::Custom => self.y_custom_range,
        };
        let y_mid = (raw_y_min + raw_y_max) * 0.5;
        let half_span =
            ((raw_y_max - raw_y_min) * 0.5 / self.y_zoom.clamp(0.25, 16.0)).max(1e-4);
        let (y_min, y_max) = (y_mid - half_span, y_mid + half_span);

        let should_eval_dsp = self
            .last_dsp_eval
            .map_or(true, |t| t.elapsed() >= Duration::from_millis(120));
        if should_eval_dsp {
            if !primary_slice.is_empty() {
                let stats = measure_waveform(&primary_slice);
                let fft_input = if primary_fft_window.len() >= 4 {
                    &primary_fft_window
                } else {
                    &primary_slice
                };
                let fft = compute_fft(fft_input, eff_fs_hz);
                self.cached_fft_bins = fft.as_ref().map(|f| f.bins.clone()).unwrap_or_default();
                self.cached_kpi = (
                    stats
                        .as_ref()
                        .map(|s| format!("{:.2}", s.peak_to_peak))
                        .unwrap_or_else(|| "--".into()),
                    stats
                        .as_ref()
                        .map(|s| format!("{:.2}", s.rms))
                        .unwrap_or_else(|| "--".into()),
                    stats
                        .as_ref()
                        .map(|s| format!("{:.2}", s.mean))
                        .unwrap_or_else(|| "--".into()),
                    fft.map(|f| format!("{:.2} Hz", f.peak_frequency_hz))
                        .unwrap_or_else(|| "--".into()),
                );
            } else {
                self.cached_fft_bins.clear();
                self.cached_kpi = ("--".into(), "--".into(), "--".into(), "--".into());
            }
            self.last_dsp_eval = Some(Instant::now());
        }
        let (vpp_str, rms_str, mean_str, fft_str) = self.cached_kpi.clone();
        let fft_bins_snapshot = self.cached_fft_bins.clone();

        let hover_readout: Option<String> = self.hover_nx.and_then(|nx| {
            if paint_traces.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if self.x_axis_mode == XAxisMode::ByTimeMs {
                let rel_ms =
                    self.pan_offset_ms as f64 + ((1.0 - nx as f64) * time_span_ms as f64);
                parts.push(format!("t=-{:.2}s", rel_ms / 1000.0));
            }
            for (name, _, tr) in paint_traces.iter().take(4) {
                if let Some(val) = sample_value_at_nx(tr, nx) {
                    parts.push(format!("{}={:+.2}", name, val));
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("  "))
            }
        });

        let cursor_delta_str: Option<String> = match (self.cursor_a_nx, self.cursor_b_nx) {
            (Some(a), Some(b)) if self.x_axis_mode == XAxisMode::ByTimeMs => {
                let dt_ms = ((b - a).abs() as f64) * (time_span_ms as f64);
                let freq_hz = if dt_ms > 1e-3 { 1000.0 / dt_ms } else { 0.0 };
                let primary_tr = paint_traces
                    .iter()
                    .find(|(n, _, _)| n == &primary_name || primary_name.ends_with(n))
                    .or_else(|| paint_traces.first());
                let dy_txt = primary_tr
                    .and_then(|(_, _, tr)| {
                        let va = sample_value_at_nx(tr, a)?;
                        let vb = sample_value_at_nx(tr, b)?;
                        Some(format!("{:+.3}", vb - va))
                    })
                    .unwrap_or_else(|| "--".into());
                Some(format!(
                    "{} A/B (时间轴)  |  Δt = {:.1} ms ({:.2} Hz)  |  ΔY({}) = {}",
                    loc_text("游标", "游標", "Cursors"),
                    dt_ms,
                    freq_hz,
                    primary_name,
                    dy_txt
                ))
            }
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
                        "{} A:#{}  B:#{}  |  Δt = {:.1} ms ({:.2} Hz)  |  ΔY({}) = {:+.3}",
                        loc_text("游标", "游標", "Cursors"),
                        ia,
                        ib,
                        dt_ms,
                        freq_hz,
                        primary_name,
                        dy
                    )
                },
            ),
            (Some(a), None) if !primary_slice.is_empty() => {
                let ia = ((a * (primary_slice.len() - 1) as f32).round() as usize)
                    .min(primary_slice.len() - 1);
                Some(format!(
                    "{} A:#{} ({:+.3}) — {}",
                    loc_text("游标", "游標", "Cursor"),
                    ia,
                    primary_slice[ia],
                    loc_text("请再点击或右键放置游标 B", "請再點擊或右鍵放置游标 B", "Click or RClick to place Cursor B")
                ))
            }
            _ => None,
        };

        let xy_pair: Option<(String, String, Vec<(f64, f64)>)> =
            if self.show_xy_mode && visible_slices.len() >= 2 {
                let (nx_name, _, x_vals) = &visible_slices[0];
                let (ny_name, _, y_vals) = &visible_slices[1];
                let len = x_vals.len().min(y_vals.len());
                let pts: Vec<(f64, f64)> = (0..len)
                    .map(|i| {
                        (
                            x_vals[x_vals.len() - len + i],
                            y_vals[y_vals.len() - len + i],
                        )
                    })
                    .collect();
                Some((nx_name.clone(), ny_name.clone(), pts))
            } else {
                None
            };

        // Keep source dropdown items dynamically synced with active Serial/RTT/TCP/UDP/ELF sources
        let mut desired_src_items = Vec::with_capacity(available_sources.len() + 1);
        desired_src_items.push(format!("数据源: 全部 ({})", available_sources.len()));
        desired_src_items.extend(available_sources.iter().cloned());
        if desired_src_items != self.last_source_items {
            let sel_row = self
                .source_filter
                .as_deref()
                .and_then(|cur| {
                    desired_src_items
                        .iter()
                        .position(|item| item.eq_ignore_ascii_case(cur))
                })
                .unwrap_or(0);
            self.last_source_items = desired_src_items.clone();
            self.source_select.update(cx, |s, cx| {
                s.set_items(desired_src_items, window, cx);
                s.set_selected_index(Some(IndexPath::default().row(sel_row)), window, cx);
            });
        }

        v_flex()
            .size_full()
            .bg(bg)
            .child(self.render_toolbar(
                &primary_name,
                eff_fs_hz,
                fs_measured,
                has_sim_only,
                card_bg,
                border,
                cx,
            ))
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .pt_2()
                    .gap_2()
                    .child(kpi_card(
                        loc_text("峰峰值 (Vpp)", "峰峰值 (Vpp)", "Peak-to-Peak (Vpp)"),
                        vpp_str,
                        sem.success,
                        card_bg,
                        border,
                        muted_fg,
                    ))
                    .child(kpi_card(
                        loc_text("有效值 (RMS)", "有效值 (RMS)", "RMS"),
                        rms_str,
                        sem.info,
                        card_bg,
                        border,
                        muted_fg,
                    ))
                    .child(kpi_card(
                        loc_text("均值 (Mean)", "均值 (Mean)", "Mean"),
                        mean_str,
                        sem.warning,
                        card_bg,
                        border,
                        muted_fg,
                    ))
                    .child(kpi_card(
                        loc_text("FFT 主频峰值", "FFT 主頻峰值", "FFT Peak Freq"),
                        fft_str.clone(),
                        sem.purple,
                        card_bg,
                        border,
                        muted_fg,
                    )),
            )
            .when_some(cursor_delta_str, |this, text| {
                this.child(
                    h_flex()
                        .mx_3()
                        .mt_2()
                        .px_3()
                        .py_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(sem.info.opacity(0.5))
                        .bg(sem.info.opacity(0.08))
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_xs()
                                .font_semibold()
                                .child(text),
                        )
                        .child(
                            Button::new("clear-cursors")
                                .xsmall()
                                .ghost()
                                .label(loc_text("清除游标", "清除游標", "Clear Cursors"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cursor_a_nx = None;
                                    this.cursor_b_nx = None;
                                    this.next_cursor_is_b = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .p_3()
                    .gap_3()
                    .overflow_hidden()
                    .when(self.show_elf_panel, |this| {
                        this.child(self.render_elf_watch_panel(
                            sem,
                            card_bg,
                            border,
                            muted_fg,
                            mono.clone(),
                            cx,
                        ))
                    })
                    .child(if summaries.is_empty() && paint_traces.is_empty() {
                        self.render_empty_source_guide(
                            &active_stream_sources,
                            sem,
                            card_bg,
                            border,
                            muted_fg,
                            mono.clone(),
                            cx,
                        )
                        .into_any_element()
                    } else if self.show_fft_spectrum {
                        self.render_fft_canvas(
                            fft_bins_snapshot,
                            fft_str,
                            sem,
                            card_bg,
                            border,
                            muted_fg,
                            mono.clone(),
                            cx,
                        )
                        .into_any_element()
                    } else if self.show_xy_mode {
                        self.render_xy_canvas(
                            xy_pair,
                            sem,
                            card_bg,
                            border,
                            muted_fg,
                            mono.clone(),
                        )
                        .into_any_element()
                    } else {
                        self.render_time_canvas(
                            paint_traces,
                            y_min,
                            y_mid,
                            y_max,
                            time_axis_labels,
                            hover_readout,
                            sem,
                            bg,
                            card_bg,
                            border,
                            muted_fg,
                            mono.clone(),
                            cx,
                        )
                        .into_any_element()
                    })
                    .when(!summaries.is_empty(), |this| {
                        this.child(self.render_channel_sidebar(
                            &summaries,
                            card_bg,
                            border,
                            muted_fg,
                            mono,
                            cx,
                        ))
                    }),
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
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(rem_px(10.5))
                .text_color(muted_fg)
                .child(title),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .text_sm()
                .font_bold()
                .text_color(accent)
                .child(val),
        )
}
