use super::common::{now_ms_u64, parse_hex_u32_strict};
use super::memory_inspector::MemoryInspectorView;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context, Hsla};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    event_bus::{WaveformPoint, WaveformPointsEvent},
    is_swd_paused_error, BackendEvent, PersistedWatchVar, WatchValue, WatchVarType,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const STREAM_INTERVALS_MS: [u64; 4] = [20, 50, 100, 250];

#[derive(Debug, Clone)]
pub struct LiveWatchEntry {
    pub name: String,
    pub address: u32,
    pub var_type: WatchVarType,
    pub enabled: bool,
    pub last_value: Option<f64>,
    pub last_typed: Option<WatchValue>,
}

/// Insert a watch entry deduplicated by `(name, address)`.
/// Returns `true` if newly added, `false` if an existing entry was updated/re-enabled in place.
pub fn add_watch_entry_dedup(
    entries: &mut Vec<LiveWatchEntry>,
    candidate: LiveWatchEntry,
) -> bool {
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.address == candidate.address && e.name == candidate.name)
    {
        existing.var_type = candidate.var_type;
        existing.enabled = true;
        return false;
    }
    entries.push(candidate);
    true
}

impl MemoryInspectorView {
    pub fn load_elf_file_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let p_owned = path.to_path_buf();
        let backend = self.backend.clone();
        self.backend
            .notify_info("正在后台解析并缓存 ELF/DWARF 符号与结构体成员...");
        cx.spawn(async move |view, cx| {
            let ws = Arc::clone(&backend.workspace);
            let res = cx
                .background_executor()
                .spawn(async move { ws.load_or_get_elf(&p_owned) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(art) => {
                        let total_ram = art.watch_summary.total_ram_symbols;
                        let has_dwarf = art.watch_summary.has_dwarf;
                        let expanded = art.watch_summary.expanded_members;
                        v.elf_file_path = Some(art.path.clone());
                        v.elf_file_mtime = art.mtime;
                        v.elf_has_dwarf = has_dwarf;
                        v.elf_symbols = art.watch_summary.symbols.clone();
                        v.show_live_watch = true;
                        v.backend
                            .config
                            .update(|cfg| cfg.memory_show_live_watch = true);
                        backend.notify_success(format!(
                            "已共享解析 {} 个 RAM 变量（DWARF={}，展开结构体/数组成员 {} 个；自动热重载已启用）",
                            total_ram,
                            if has_dwarf { "是" } else { "否" },
                            expanded
                        ));
                    }
                    Err(e) => {
                        backend.notify_error(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn persist_watch_vars(&self) {
        if cfg!(test) {
            return;
        }
        let vars: Vec<PersistedWatchVar> = self
            .watch_entries
            .iter()
            .map(|w| PersistedWatchVar {
                name: w.name.clone(),
                address: w.address as u64,
                var_type: w.var_type.config_key().into(),
                channel_name: w.name.clone(),
                enabled: w.enabled,
            })
            .collect();
        self.backend
            .config
            .update(move |cfg| cfg.live_watch_vars = vars);
    }

    pub(super) fn toggle_watch_stream(&mut self, cx: &mut Context<Self>) {
        self.watch_streaming = !self.watch_streaming;
        self.watch_gen = self.watch_gen.wrapping_add(1);
        self.watch_paused_notice = None;
        let my_gen = self.watch_gen;
        if !self.watch_streaming {
            if !self.is_streaming {
                self.backend.debug_probe.release_native_probe();
            }
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let (active, targets, interval_ms, swd_khz, probe_id, backend) =
                    match this.update(cx, |v, _| {
                        if v.watch_gen != my_gen {
                            return (false, Vec::new(), 100, 4000, None, v.backend.clone());
                        }
                        let targets: Vec<(usize, String, u32, WatchVarType)> = v
                            .watch_entries
                            .iter()
                            .enumerate()
                            .filter(|(_, w)| w.enabled)
                            .map(|(i, w)| (i, w.name.clone(), w.address, w.var_type))
                            .collect();
                        (
                            v.watch_streaming,
                            targets,
                            STREAM_INTERVALS_MS[v.interval_idx % STREAM_INTERVALS_MS.len()],
                            v.backend.workspace.swd_clock_khz(),
                            v.backend.workspace.selected_probe_id(),
                            v.backend.clone(),
                        )
                    }) {
                        Ok(t) => t,
                        Err(_) => break,
                    };
                if !active || targets.is_empty() {
                    let _ = this.update(cx, |v, cx| {
                        if targets.is_empty() && v.watch_streaming {
                            v.watch_streaming = false;
                            v.backend
                                .notify_warn("Live Watch 没有已启用的监控变量，请先勾选或添加变量");
                            cx.notify();
                        }
                    });
                    break;
                }

                // Politely yield SWD probe while Flash / HardFault / external MCP holds exclusive slot — NEVER self-abort!
                if backend.debug_probe.is_live_watch_paused() {
                    let _ = this.update(cx, |v, cx| {
                        let note = Some("独占操作挂起中…".to_string());
                        if v.watch_paused_notice != note {
                            v.watch_paused_notice = note;
                            cx.notify();
                        }
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                    continue;
                }

                let results = cx
                    .background_executor()
                    .spawn(async move {
                        let regions: Vec<(u32, usize)> = targets
                            .iter()
                            .map(|(_, _, addr, ty)| (*addr, ty.byte_len()))
                            .collect();
                        let ts = now_ms_u64();
                        match backend.debug_probe.read_memory_batch(
                            &regions,
                            swd_khz,
                            probe_id.as_deref(),
                        ) {
                            Ok(blobs) => {
                                let mut decoded = Vec::with_capacity(blobs.len());
                                for ((idx, name, _, ty), raw) in
                                    targets.into_iter().zip(blobs.into_iter())
                                {
                                    if let Some(wv) = ty.decode_typed(&raw) {
                                        decoded.push((idx, name, wv));
                                    }
                                }
                                (decoded, ts, None)
                            }
                            Err(e) => (Vec::new(), ts, Some(e)),
                        }
                    })
                    .await;

                let keep = this
                    .update(cx, |view, cx| {
                        if !view.watch_streaming || view.watch_gen != my_gen {
                            return false;
                        }
                        let (decoded, ts, err) = results;
                        if let Some(e) = err {
                            if is_swd_paused_error(&e) {
                                // Exclusive SWD lease in progress: pause gracefully without killing `watch_streaming`!
                                view.watch_paused_notice = Some("独占操作挂起中…".into());
                                cx.notify();
                                return true;
                            }
                            view.watch_streaming = false;
                            view.watch_paused_notice = None;
                            view.backend
                                .notify_warn(format!("SWD Live Watch 已停止: {}", e));
                            cx.notify();
                            return false;
                        }

                        view.watch_paused_notice = None;
                        if !decoded.is_empty() {
                            let mut pts = Vec::with_capacity(decoded.len());
                            for (idx, name, wv) in decoded {
                                let fval = wv.as_f64();
                                if let Some(entry) = view.watch_entries.get_mut(idx) {
                                    entry.last_typed = Some(wv);
                                    entry.last_value = Some(fval);
                                }
                                if fval.is_finite() {
                                    pts.push(WaveformPoint {
                                        channel: format!("SWD:{}", name),
                                        value: fval,
                                        timestamp_ms: ts,
                                    });
                                }
                            }
                            if !pts.is_empty() {
                                view.backend.events.emit(BackendEvent::WaveformPoints(
                                    WaveformPointsEvent {
                                        port: "swd-live-watch".into(),
                                        points: pts,
                                    },
                                ));
                            }
                        }
                        cx.notify();
                        view.watch_streaming
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn write_watch_var_online(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.watch_entries.get(idx).cloned() else {
            return;
        };
        let raw_text = self.watch_write_input.read(cx).value().trim().to_string();
        if raw_text.is_empty() {
            self.backend
                .notify_warn("请先在「在线改值」输入框中填入数值（支持 64-bit 整数 / 浮点 / 0x 十六进制）");
            return;
        }
        let parsed_wv = match WatchValue::parse_text(&raw_text, entry.var_type) {
            Ok(v) => v,
            Err(e) => {
                self.backend.notify_error(e);
                return;
            }
        };
        let bytes = match entry.var_type.encode_typed(parsed_wv) {
            Ok(b) => b,
            Err(e) => {
                self.backend.notify_error(e);
                return;
            }
        };
        let backend = self.backend.clone();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        let probe_id = self.backend.workspace.selected_probe_id();
        let prefer_hex = self.watch_prefer_hex;
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let addr = entry.address;
                    match bytes.len() {
                        2 if addr % 2 == 0 => backend.debug_probe.write_memory_u16_for_probe(
                            addr,
                            u16::from_le_bytes([bytes[0], bytes[1]]),
                            swd_khz,
                            probe_id.as_deref(),
                        ),
                        4 if addr % 4 == 0 => backend.debug_probe.write_memory_u32_for_probe(
                            addr,
                            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                            swd_khz,
                            probe_id.as_deref(),
                        ),
                        8 if addr % 4 == 0 => backend.debug_probe.write_memory_u64_for_probe(
                            addr,
                            u64::from_le_bytes([
                                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5],
                                bytes[6], bytes[7],
                            ]),
                            swd_khz,
                            probe_id.as_deref(),
                        ),
                        _ => backend.debug_probe.write_memory_bytes_for_probe(
                            addr,
                            &bytes,
                            swd_khz,
                            probe_id.as_deref(),
                        ),
                    }
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(used) => {
                        if let Some(e) = v.watch_entries.get_mut(idx) {
                            e.last_typed = Some(parsed_wv);
                            e.last_value = Some(parsed_wv.as_f64());
                        }
                        v.backend.notify_success(format!(
                            "原子在线改写 {} [0x{:08X}] = {} ({})",
                            entry.name,
                            entry.address,
                            parsed_wv.format_adaptive(prefer_hex),
                            used
                        ));
                    }
                    Err(e) => {
                        v.backend
                            .notify_error(format!("在线改写 {} 失败: {}", entry.name, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn push_demo_live_watch_to_waveform(&mut self, cx: &mut Context<Self>) {
        self.emit_demo_watch_sample(cx);
    }

    pub(super) fn emit_demo_watch_sample(&mut self, cx: &mut Context<Self>) {
        self.watch_sim_tick += 1;
        let t = self.watch_sim_tick as f64 * 0.25;
        let ts = now_ms_u64();
        let mut pts = Vec::new();
        for (i, w) in self.watch_entries.iter().enumerate() {
            if !w.enabled {
                continue;
            }
            let val = match i % 3 {
                0 => 1500.0 + (t * 1.4).sin() * 250.0,
                1 => 3300.0 + (t * 0.8).cos() * 45.0,
                _ => 25.0 + (t * 0.5).sin() * 4.5,
            };
            pts.push(WaveformPoint {
                channel: format!("[SIM] SWD:{}", w.name),
                value: val,
                timestamp_ms: ts,
            });
        }
        if pts.is_empty() {
            pts.push(WaveformPoint {
                channel: "[SIM] SWD:demo_rpm".into(),
                value: 1500.0 + (t * 1.4).sin() * 250.0,
                timestamp_ms: ts,
            });
            pts.push(WaveformPoint {
                channel: "[SIM] SWD:demo_vbat".into(),
                value: 3300.0 + (t * 0.8).cos() * 45.0,
                timestamp_ms: ts,
            });
        }
        self.backend
            .events
            .emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                port: "SIM".into(),
                points: pts,
            }));
        self.backend
            .notify_info("已向「实时波形」推送 1 帧 [SIM] 仿真测试样本");
        cx.notify();
    }

    #[inline(never)]
    pub(super) fn render_live_watch_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let cyan: Hsla = sem.info;
        let emerald: Hsla = sem.success;
        let mono = theme.mono_font_family.clone();
        let sym_q = self.elf_sym_filter.read(cx).value().to_lowercase();
        let cur_ty = WatchVarType::ALL[self.watch_type_idx % WatchVarType::ALL.len()];
        let prefer_hex = self.watch_prefer_hex;

        v_flex()
            .w(rem_px(355.))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_2()
            .rounded_xl()
            .border_1()
            .border_color(cyan.opacity(0.45))
            .bg(theme.secondary)
            .overflow_hidden()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(cyan)
                                    .child("SWD Live Watch → 实时波形"),
                            )
                            .when(self.elf_has_dwarf, |el| {
                                el.child(Tag::info().xsmall().child("DWARF"))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("lw-fmt-hex")
                                    .xsmall()
                                    .ghost()
                                    .label(if prefer_hex { "HEX" } else { "DEC" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.watch_prefer_hex = !this.watch_prefer_hex;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("lw-load-elf")
                                    .xsmall()
                                    .label("载入 ELF")
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter(
                                                            "ELF / AXF",
                                                            &["elf", "axf", "out"],
                                                        )
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    v.load_elf_file_path(&p, cx)
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("lw-stream")
                                    .xsmall()
                                    .label(if self.watch_streaming {
                                        "停止推送"
                                    } else {
                                        "高频推波形"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_watch_stream(cx)
                                    }));
                                if self.watch_streaming {
                                    b.danger()
                                } else {
                                    b.primary()
                                }
                            }),
                    ),
            )
            .when_some(self.watch_paused_notice.clone(), |this, note| {
                this.child(Tag::warning().xsmall().child(note))
            })
            // Manual add variable row
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.watch_name_input).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(96.))
                            .child(Input::new(&self.watch_addr_input).xsmall()),
                    )
                    .child(
                        Button::new("lw-ty")
                            .xsmall()
                            .label(cur_ty.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.watch_type_idx =
                                    (this.watch_type_idx + 1) % WatchVarType::ALL.len();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("lw-add")
                            .xsmall()
                            .primary()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let name =
                                    this.watch_name_input.read(cx).value().trim().to_string();
                                let raw_addr =
                                    this.watch_addr_input.read(cx).value().trim().to_string();
                                match (name.is_empty(), parse_hex_u32_strict(&raw_addr)) {
                                    (false, Ok(addr)) => {
                                        let ty = WatchVarType::ALL
                                            [this.watch_type_idx % WatchVarType::ALL.len()];
                                        let added = add_watch_entry_dedup(
                                            &mut this.watch_entries,
                                            LiveWatchEntry {
                                                name: name.clone(),
                                                address: addr,
                                                var_type: ty,
                                                enabled: true,
                                                last_value: None,
                                                last_typed: None,
                                            },
                                        );
                                        this.persist_watch_vars();
                                        if !added {
                                            this.backend.notify_info(format!(
                                                "变量 {} (0x{:08X}) 已存在，已更新类型并重新启用",
                                                name, addr
                                            ));
                                        }
                                        cx.notify();
                                    }
                                    _ => {
                                        this.backend.notify_warn(
                                            "请输入非空变量名与合法十六进制地址 (如 0x20000100)",
                                        );
                                    }
                                }
                            })),
                    ),
            )
            // Active Watch list
            .child(
                div()
                    .id("lw-vars-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        v_flex().gap_1().children(
                            self.watch_entries.iter().enumerate().map(|(idx, w)| {
                                let val_str = if let Some(tv) = w.last_typed {
                                    tv.format_adaptive(prefer_hex)
                                } else if let Some(fv) = w.last_value {
                                    WatchValue::Float(fv).format_adaptive(prefer_hex)
                                } else {
                                    "--".into()
                                };
                                h_flex()
                                    .p_1p5()
                                    .gap_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if w.enabled {
                                        emerald.opacity(0.45)
                                    } else {
                                        theme.border
                                    })
                                    .bg(theme.background)
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child(w.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .text_size(rem_px(10.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "0x{:08X} · {}",
                                                        w.address,
                                                        w.var_type.label()
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .font_bold()
                                            .text_color(emerald)
                                            .child(val_str),
                                    )
                                    .child(
                                        Button::new(("lw-en", idx))
                                            .xsmall()
                                            .ghost()
                                            .label(if w.enabled { "●" } else { "○" })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(entry) =
                                                    this.watch_entries.get_mut(idx)
                                                {
                                                    entry.enabled = !entry.enabled;
                                                    this.persist_watch_vars();
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new(("lw-wr", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("写")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.write_watch_var_online(idx, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("lw-del", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Close)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if idx < this.watch_entries.len() {
                                                    this.watch_entries.remove(idx);
                                                    this.persist_watch_vars();
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            }),
                        ),
                    ),
            )
            .child(Input::new(&self.watch_write_input).xsmall())
            .child(
                Button::new("lw-demo-push")
                    .xsmall()
                    .ghost()
                    .label("推送 1 帧 [SIM] 仿真样本到波形")
                    .on_click(cx.listener(|this, _, _, cx| this.emit_demo_watch_sample(cx))),
            )
            .when(!self.elf_symbols.is_empty(), |this| {
                this.child(
                    div()
                        .border_t_1()
                        .border_color(theme.border)
                        .pt_1()
                        .child(Input::new(&self.elf_sym_filter).xsmall()),
                )
                .child(
                    div()
                        .id("lw-elf-syms")
                        .h(rem_px(135.))
                        .overflow_y_scroll()
                        .child(
                            v_flex().gap_0p5().children(
                                self.elf_symbols
                                    .iter()
                                    .filter(|s| {
                                        sym_q.is_empty()
                                            || s.name.to_lowercase().contains(&sym_q)
                                    })
                                    .take(60)
                                    .enumerate()
                                    .map(|(i, sym)| {
                                        let s_clone = sym.clone();
                                        h_flex()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .hover(|s| s.bg(theme.background))
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .text_size(rem_px(10.5))
                                                    .child(format!(
                                                        "{} (0x{:08X})",
                                                        sym.name, sym.address
                                                    )),
                                            )
                                            .child(
                                                Button::new(("lw-sym-add", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("+Watch")
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let added = add_watch_entry_dedup(
                                                                &mut this.watch_entries,
                                                                LiveWatchEntry {
                                                                    name: s_clone.name.clone(),
                                                                    address: s_clone.address
                                                                        as u32,
                                                                    var_type: s_clone
                                                                        .suggested_var_type
                                                                        .unwrap_or_else(|| {
                                                                            WatchVarType::from_size_hint(
                                                                                s_clone.size,
                                                                            )
                                                                        }),
                                                                    enabled: true,
                                                                    last_value: None,
                                                                    last_typed: None,
                                                                },
                                                            );
                                                            this.persist_watch_vars();
                                                            if added {
                                                                this.backend.notify_success(
                                                                    format!(
                                                                        "已加入 Live Watch: {}",
                                                                        s_clone.name
                                                                    ),
                                                                );
                                                            } else {
                                                                this.backend.notify_info(format!(
                                                                    "{} 已在监控列表中（已跳过重复添加）",
                                                                    s_clone.name
                                                                ));
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                    }),
                            ),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_watch_entries_by_name_and_address() {
        let mut list = Vec::new();
        let e1 = LiveWatchEntry {
            name: "g_rpm".into(),
            address: 0x2000_0100,
            var_type: WatchVarType::U32Le,
            enabled: false,
            last_value: None,
            last_typed: None,
        };
        assert!(add_watch_entry_dedup(&mut list, e1.clone()));
        assert!(!add_watch_entry_dedup(
            &mut list,
            LiveWatchEntry {
                var_type: WatchVarType::F32Le,
                ..e1
            }
        ));
        assert_eq!(list.len(), 1);
        assert!(list[0].enabled);
        assert_eq!(list[0].var_type, WatchVarType::F32Le);
    }
}
