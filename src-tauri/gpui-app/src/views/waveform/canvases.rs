use super::plotter_view::{WaveformPlotterView, XAxisMode, YAxisMode};
use super::trigger_cursor::TriggerMode;
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{
    canvas, div, fill, point, prelude::*, px, size, Bounds, Context, Hsla, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, ScrollWheelEvent,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, Sizable as _, StyledExt as _,
};
use std::sync::{Arc, Mutex};

pub const STACKED_LANES_PER_PAGE: usize = 8;

impl WaveformPlotterView {
    pub(super) fn render_fft_canvas(
        &self,
        fft_bins_snapshot: Vec<(f64, f64)>,
        fft_str: String,
        sem: SemanticColors,
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: gpui::SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let grid_color = border.opacity(0.45);
        let max_freq = fft_bins_snapshot.last().map(|(f, _)| *f).unwrap_or(25.0);
        let fft_db = self.fft_db_scale;
        let fft_bounds_sink: Arc<Mutex<Option<Bounds<Pixels>>>> = Arc::clone(&self.last_fft_bounds);
        let fft_hover_idx: Option<usize> = self.fft_hover_nx.and_then(|nx| {
            if fft_bins_snapshot.is_empty() {
                None
            } else {
                Some(
                    ((nx.clamp(0.0, 1.0) * (fft_bins_snapshot.len() - 1) as f32).round() as usize)
                        .min(fft_bins_snapshot.len() - 1),
                )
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
                                sem.warning
                            } else if i == peak_idx {
                                sem.success
                            } else {
                                sem.purple.opacity(0.82)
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
                    .font_family(mono)
                    .text_size(rem_px(10.))
                    .text_color(muted_fg)
                    .child(if fft_db {
                        "0.0 Hz (-80..0 dB)"
                    } else {
                        "0.0 Hz (Linear)"
                    })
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
                            .label(if fft_db {
                                loc_text("刻度: dB", "刻度: dB", "Scale: dB")
                            } else {
                                loc_text("刻度: 线性", "刻度: 線性", "Scale: Lin")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fft_db_scale = !this.fft_db_scale;
                                cx.notify();
                            })),
                    )
                    .child(
                        Tag::primary()
                            .small()
                            .child(format!("1024-pt Radix-2 FFT · Peak {}", fft_str)),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_xy_canvas(
        &self,
        xy_pair: Option<(String, String, Vec<(f64, f64)>)>,
        sem: SemanticColors,
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: gpui::SharedString,
    ) -> gpui::AnyElement {
        let grid_color = border.opacity(0.45);
        let (x_label, y_label, pts) = xy_pair.unwrap_or_else(|| {
            (
                loc_text("X (需≥2可见通道)", "X (需≥2可見通道)", "X (need ≥2 visible)").into(),
                "Y".into(),
                Vec::new(),
            )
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
                        for i in 1..6 {
                            let fx = bounds.origin.x + w * (i as f32 / 6.0);
                            let fy = bounds.origin.y + h * (i as f32 / 6.0);
                            let mut pv = PathBuilder::stroke(px(1.0));
                            pv.move_to(point(fx, bounds.origin.y));
                            pv.line_to(point(fx, bounds.origin.y + h));
                            if let Ok(p) = pv.build() {
                                window.paint_path(p, grid_color);
                            }
                            let mut ph = PathBuilder::stroke(px(1.0));
                            ph.move_to(point(bounds.origin.x, fy));
                            ph.line_to(point(bounds.origin.x + w, fy));
                            if let Ok(p) = ph.build() {
                                window.paint_path(p, grid_color);
                            }
                        }
                        if pts.len() < 2 {
                            return;
                        }
                        let (mut x_lo, mut x_hi) = (f64::INFINITY, f64::NEG_INFINITY);
                        let (mut y_lo, mut y_hi) = (f64::INFINITY, f64::NEG_INFINITY);
                        for &(x, y) in &pts {
                            if x < x_lo {
                                x_lo = x;
                            }
                            if x > x_hi {
                                x_hi = x;
                            }
                            if y < y_lo {
                                y_lo = y;
                            }
                            if y > y_hi {
                                y_hi = y;
                            }
                        }
                        if (x_hi - x_lo).abs() < 1e-6 {
                            x_lo -= 1.0;
                            x_hi += 1.0;
                        }
                        if (y_hi - y_lo).abs() < 1e-6 {
                            y_lo -= 1.0;
                            y_hi += 1.0;
                        }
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
                            if i == 0 {
                                pb.move_to(pt);
                            } else {
                                pb.line_to(pt);
                            }
                            last_pt = Some(pt);
                        }
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, sem.info);
                        }
                        if let Some(lp) = last_pt {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(lp.x - px(4.), lp.y - px(4.)),
                                    size(px(8.), px(8.)),
                                ),
                                sem.success,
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
                    .font_family(mono)
                    .text_size(rem_px(10.5))
                    .text_color(muted_fg)
                    .child(format!("X: {}", x_label))
                    .child(format!("Y: {}", y_label)),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_time_canvas(
        &self,
        paint_traces: Vec<(String, Hsla, Vec<(f32, f64)>)>,
        y_min: f64,
        y_mid: f64,
        y_max: f64,
        time_axis_labels: Option<(String, String, String)>,
        hover_readout: Option<String>,
        sem: SemanticColors,
        bg: Hsla,
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: gpui::SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let grid_color = border.opacity(0.45);
        let zero_axis_color = muted_fg.opacity(0.45);
        let hover_nx = self.hover_nx;
        let cursor_a_nx = self.cursor_a_nx;
        let cursor_b_nx = self.cursor_b_nx;
        let stacked_mode = self.stacked_mode;
        let auto_scale = self.y_axis_mode == YAxisMode::Auto;
        let fixed_y_range = (y_min, y_max);
        let y_zoom = self.y_zoom.clamp(0.25, 16.0);
        let trig_mode = self.trigger_mode;
        let trig_level = self.trigger_level;
        let is_panned = (self.x_axis_mode == XAxisMode::ByPoints && self.pan_offset_pts > 0)
            || (self.x_axis_mode == XAxisMode::ByTimeMs && self.pan_offset_ms > 0);
        let bounds_sink = Arc::clone(&self.last_canvas_bounds);

        let total_visible_traces = paint_traces.len();
        let max_offset = total_visible_traces.saturating_sub(STACKED_LANES_PER_PAGE);
        let eff_page_offset = if stacked_mode {
            self.stacked_scroll_offset.min(max_offset)
        } else {
            0
        };
        let stacked_slice_names: Vec<(String, Hsla)> = if stacked_mode {
            paint_traces
                .iter()
                .skip(eff_page_offset)
                .take(STACKED_LANES_PER_PAGE)
                .map(|(n, c, _)| (n.clone(), *c))
                .collect()
        } else {
            Vec::new()
        };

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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.handle_canvas_mouse_down(ev, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.handle_canvas_mouse_down(ev, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.handle_canvas_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.handle_canvas_mouse_up(ev, cx);
                }),
            )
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
                            let visible_window: Vec<_> = paint_traces
                                .iter()
                                .skip(eff_page_offset)
                                .take(STACKED_LANES_PER_PAGE)
                                .collect();
                            let lanes = visible_window.len().max(1);
                            let lane_h = h / lanes as f32;
                            for (li, (_name, color, values)) in visible_window.into_iter().enumerate() {
                                let lane_top = bounds.origin.y + lane_h * li as f32;
                                if li > 0 {
                                    let mut sep = PathBuilder::stroke(px(1.2));
                                    sep.move_to(point(bounds.origin.x, lane_top));
                                    sep.line_to(point(bounds.origin.x + w, lane_top));
                                    if let Ok(path) = sep.build() {
                                        window.paint_path(path, border);
                                    }
                                }
                                // Stacked mode honors Auto per-lane scaling OR Locked/Custom Y range + y_zoom!
                                let (lmin, lspan) = if auto_scale {
                                    let mut lo = f64::INFINITY;
                                    let mut hi = f64::NEG_INFINITY;
                                    for &(_, v) in values {
                                        if v < lo {
                                            lo = v;
                                        }
                                        if v > hi {
                                            hi = v;
                                        }
                                    }
                                    let (raw_lo, raw_hi) = if !lo.is_finite() || (hi - lo).abs() < 1e-6 {
                                        (lo.min(0.0) - 1.0, hi.max(0.0) + 1.0)
                                    } else {
                                        let pad = (hi - lo) * 0.14;
                                        (lo - pad, hi + pad)
                                    };
                                    let mid = (raw_lo + raw_hi) * 0.5;
                                    let half = ((raw_hi - raw_lo) * 0.5 / y_zoom).max(1e-4);
                                    (mid - half, (half * 2.0).max(1e-6))
                                } else {
                                    (fixed_y_range.0, (fixed_y_range.1 - fixed_y_range.0).max(1e-6))
                                };
                                let mut pb = PathBuilder::stroke(px(2.0));
                                for (i, &(nx, val)) in values.iter().enumerate() {
                                    let ny = ((val - lmin) / lspan).clamp(0.0, 1.0) as f32;
                                    let pt = point(
                                        bounds.origin.x + w * nx,
                                        lane_top + lane_h * (1.0 - ny),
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
                        } else {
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
                            if trig_mode != TriggerMode::Off
                                && trig_level >= y_min
                                && trig_level <= y_max
                            {
                                let tny = ((trig_level - y_min) / span) as f32;
                                let ty = bounds.origin.y + h * (1.0 - tny);
                                let mut pb = PathBuilder::stroke(px(1.3));
                                pb.move_to(point(bounds.origin.x, ty));
                                pb.line_to(point(bounds.origin.x + w, ty));
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, sem.warning.opacity(0.8));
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
                        }

                        if let Some(nx) = hover_nx {
                            let cx_px = bounds.origin.x + w * nx;
                            let mut pb = PathBuilder::stroke(px(1.0));
                            pb.move_to(point(cx_px, bounds.origin.y));
                            pb.line_to(point(cx_px, bounds.origin.y + h));
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, muted_fg.opacity(0.65));
                            }
                        }
                        if let Some(ax) = cursor_a_nx {
                            let x = bounds.origin.x + w * ax;
                            let mut pb = PathBuilder::stroke(px(1.8));
                            pb.move_to(point(x, bounds.origin.y));
                            pb.line_to(point(x, bounds.origin.y + h));
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, sem.warning);
                            }
                        }
                        if let Some(bx) = cursor_b_nx {
                            let x = bounds.origin.x + w * bx;
                            let mut pb = PathBuilder::stroke(px(1.8));
                            pb.move_to(point(x, bounds.origin.y));
                            pb.line_to(point(x, bounds.origin.y + h));
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, sem.info);
                            }
                        }
                    },
                )
                .size_full(),
            )
            .when(!stacked_mode, |this| {
                this.child(
                    v_flex()
                        .absolute()
                        .top_2()
                        .bottom_2()
                        .left_2()
                        .justify_between()
                        .font_family(mono.clone())
                        .text_size(rem_px(10.))
                        .text_color(muted_fg)
                        .child(format!("{:+.1}", y_max))
                        .child(format!("{:+.1}", y_mid))
                        .child(format!("{:+.1}", y_min)),
                )
            })
            .when(stacked_mode && !stacked_slice_names.is_empty(), |this| {
                this.child(
                    v_flex()
                        .absolute()
                        .top_2()
                        .bottom_2()
                        .left_2()
                        .justify_around()
                        .children(stacked_slice_names.into_iter().map(|(nm, col)| {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(bg.opacity(0.82))
                                .font_family(mono.clone())
                                .text_size(rem_px(10.))
                                .font_semibold()
                                .text_color(col)
                                .child(nm)
                        })),
                )
            })
            .when(stacked_mode && total_visible_traces > STACKED_LANES_PER_PAGE, |this| {
                let end_idx = (eff_page_offset + STACKED_LANES_PER_PAGE).min(total_visible_traces);
                this.child(
                    h_flex()
                        .absolute()
                        .top_2()
                        .left_24()
                        .gap_1()
                        .items_center()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(bg.opacity(0.9))
                        .border_1()
                        .border_color(border)
                        .child(
                            Button::new("stk-up")
                                .xsmall()
                                .ghost()
                                .label("▲")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.stacked_scroll_offset =
                                        this.stacked_scroll_offset.saturating_sub(1);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_size(rem_px(10.))
                                .text_color(muted_fg)
                                .child(format!(
                                    "{} {}-{} / {}",
                                    loc_text("分图通道", "分圖通道", "Lanes"),
                                    eff_page_offset + 1,
                                    end_idx,
                                    total_visible_traces
                                )),
                        )
                        .child(
                            Button::new("stk-dn")
                                .xsmall()
                                .ghost()
                                .label("▼")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stacked_scroll_offset =
                                        (this.stacked_scroll_offset + 1).min(max_offset);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(time_axis_labels, |this, (t_left, t_mid, t_right)| {
                this.child(
                    h_flex()
                        .absolute()
                        .bottom_1()
                        .left_12()
                        .right_3()
                        .justify_between()
                        .font_family(mono.clone())
                        .text_size(rem_px(9.5))
                        .text_color(muted_fg.opacity(0.85))
                        .child(t_left)
                        .child(t_mid)
                        .child(t_right),
                )
            })
            .when_some(hover_readout, |this, text| {
                this.child(
                    div()
                        .absolute()
                        .bottom_6()
                        .right_3()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(bg.opacity(0.88))
                        .border_1()
                        .border_color(border)
                        .font_family(mono)
                        .text_size(rem_px(10.5))
                        .child(text),
                )
            })
            .when(self.paused || is_panned, |this| {
                this.child(
                    div().absolute().top_2().right_3().child(
                        Tag::warning().small().child(
                            if self.x_axis_mode == XAxisMode::ByTimeMs && self.pan_offset_ms > 0 {
                                format!(
                                    "HOLD · {} -{:.2}s",
                                    loc_text("回溯", "回溯", "Pan"),
                                    self.pan_offset_ms as f64 / 1000.0
                                )
                            } else if self.pan_offset_pts > 0 {
                                format!(
                                    "HOLD · {} -{} pts",
                                    loc_text("回溯", "回溯", "Pan"),
                                    self.pan_offset_pts
                                )
                            } else {
                                loc_text("HOLD / 已冻结", "HOLD / 已凍結", "HOLD / Frozen").into()
                            },
                        ),
                    ),
                )
            })
            .into_any_element()
    }
}
