use super::plotter_view::WaveformPlotterView;
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context, Hsla, SharedString};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    select::Select,
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    ActiveTelemetrySource, TelemetrySourceKind, WatchVarType, SWD_ELF_SOURCE_PORT,
};
use std::path::PathBuf;
use std::sync::Arc;

impl WaveformPlotterView {
    pub(super) fn pick_and_load_elf(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let picked: Option<PathBuf> = crate::file_dialog::run_sta_file_dialog(cx, || {
                rfd::FileDialog::new()
                    .add_filter("ELF / AXF Firmware", &["elf", "axf", "out"])
                    .pick_file()
            })
            .await;
            let Some(path) = picked else {
                return;
            };
            let ws = Arc::clone(&backend.workspace);
            let p_clone = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move { ws.load_or_get_elf(&p_clone) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(art) => {
                        let rebound = v
                            .backend
                            .live_watch
                            .rebind_from_elf_symbols(&art.watch_summary.symbols);
                        v.show_elf_panel = true;
                        let msg = if rebound > 0 {
                            format!(
                                "已加载 ELF ({} 个 RAM 变量，自动更新 {} 个已监控变量地址)",
                                art.watch_summary.total_ram_symbols, rebound
                            )
                        } else {
                            format!(
                                "已加载 ELF ({} 个 RAM 变量，DWARF={}，可直接勾选采样 · 免协议)",
                                art.watch_summary.total_ram_symbols,
                                if art.watch_summary.has_dwarf { "是" } else { "否" }
                            )
                        };
                        v.backend.notify_success(msg);
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("解析 ELF 失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[inline(never)]
    pub(super) fn render_elf_watch_panel(
        &self,
        sem: SemanticColors,
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let snap = self.backend.live_watch.snapshot();
        let current_elf = self.backend.workspace.current_elf();
        let elf_name = current_elf
            .as_ref()
            .and_then(|a| a.path.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());
        let filter_q = self.elf_filter_input.read(cx).value().trim().to_lowercase();

        let watched_keys: Vec<(String, u32)> = snap
            .entries
            .iter()
            .map(|e| (e.name.clone(), e.address))
            .collect();

        let filtered_syms: Vec<_> = current_elf
            .as_ref()
            .map(|art| {
                art.watch_summary
                    .symbols
                    .iter()
                    .filter(|s| {
                        if filter_q.is_empty() {
                            true
                        } else {
                            let ty_lbl = s
                                .suggested_var_type
                                .unwrap_or_else(|| WatchVarType::from_size_hint(s.size))
                                .label()
                                .to_lowercase();
                            s.name.to_lowercase().contains(&filter_q)
                                || format!("0x{:08x}", s.address).contains(&filter_q)
                                || ty_lbl.contains(&filter_q)
                        }
                    })
                    .take(80)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let total_elf_syms = current_elf
            .as_ref()
            .map(|a| a.watch_summary.symbols.len())
            .unwrap_or(0);

        v_flex()
            .w(rem_px(312.))
            .flex_shrink_0()
            .h_full()
            .p_2p5()
            .gap_2()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(if snap.streaming {
                sem.success.opacity(0.6)
            } else {
                border
            })
            .overflow_hidden()
            // Panel Header
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .child(loc_text(
                                        "ELF 变量直采",
                                        "ELF 變數直採",
                                        "ELF Direct Watch",
                                    )),
                            )
                            .child(Tag::success().xsmall().child(loc_text(
                                "SWD 免协议",
                                "SWD 免協定",
                                "Zero-Proto",
                            ))),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("wave-elf-load")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::FolderOpen)
                                    .label(loc_text("加载 ELF", "載入 ELF", "Load ELF"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_and_load_elf(cx);
                                    })),
                            )
                            .child(
                                Button::new("wave-elf-close")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_elf_panel = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Current ELF + Sampling Controls
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .rounded_lg()
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .text_size(rem_px(10.5))
                                    .text_color(if elf_name.is_some() {
                                        sem.info
                                    } else {
                                        muted_fg
                                    })
                                    .child(match elf_name {
                                        Some(ref name) => {
                                            format!("ELF: {} ({} 符号)", name, total_elf_syms)
                                        }
                                        None => loc_text(
                                            "未加载 .elf（可点击右上角加载或在顶栏选择）",
                                            "未載入 .elf（可點擊右上角載入或在頂欄選擇）",
                                            "No .elf loaded yet",
                                        )
                                        .to_string(),
                                    }),
                            )
                            .when(snap.streaming && snap.actual_hz > 0.1, |this| {
                                this.child(
                                    Tag::info()
                                        .xsmall()
                                        .child(format!("{:.1} Hz", snap.actual_hz)),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .child({
                                let b = Button::new("wave-elf-toggle-stream")
                                    .xsmall()
                                    .label(if snap.streaming {
                                        loc_text("停止 SWD 采样", "停止 SWD 採樣", "Stop SWD")
                                    } else {
                                        loc_text("开始 SWD 采样", "開始 SWD 採樣", "Start SWD")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        match this.backend.live_watch.toggle() {
                                            Ok(true) => {
                                                this.backend.notify_success(
                                                    "已启动 SWD/ELF 内存合并直采（免协议直推波形）",
                                                );
                                            }
                                            Ok(false) => {
                                                this.backend.notify_info("已停止 SWD/ELF 变量采样");
                                            }
                                            Err(e) => {
                                                this.backend.notify_warn(e);
                                            }
                                        }
                                        cx.notify();
                                    }));
                                if snap.streaming {
                                    b.danger()
                                } else {
                                    b.primary()
                                }
                            })
                            .child(
                                div()
                                    .w(rem_px(88.))
                                    .child(Select::new(&self.elf_interval_select).xsmall()),
                            ),
                    )
                    .when_some(snap.paused_notice.clone(), |this, note| {
                        this.child(Tag::warning().xsmall().child(note))
                    })
                    .when_some(snap.last_error.clone(), |this, err| {
                        this.child(
                            div()
                                .text_size(rem_px(10.0))
                                .text_color(sem.danger)
                                .truncate()
                                .child(err),
                        )
                    }),
            )
            // Watched Variables List + Online Write Input
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .font_bold()
                                    .text_color(muted_fg)
                                    .child(format!(
                                        "{} ({})",
                                        loc_text("已订阅变量", "已訂閱變數", "Watched Vars"),
                                        snap.entries.len()
                                    )),
                            )
                            .when(!snap.entries.is_empty(), |this| {
                                this.child(
                                    Button::new("wave-elf-clear-vars")
                                        .xsmall()
                                        .ghost()
                                        .label(loc_text("清空", "清空", "Clear"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.backend.live_watch.clear_entries();
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(Input::new(&self.elf_write_input).xsmall())
                    .child(
                        div()
                            .id("wave-elf-watched-scroll")
                            .max_h(rem_px(168.))
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .when(snap.entries.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .p_2()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(border)
                                                .text_size(rem_px(10.5))
                                                .text_color(muted_fg)
                                                .child(loc_text(
                                                    "从下方 ELF 符号列表点击「+」即可直接通过 SWD 采集该变量波形，无需设备端串口打印。",
                                                    "從下方 ELF 符號列表點擊「+」即可直接透過 SWD 採集該變數波形，無需設備端序列埠列印。",
                                                    "Click '+' below on any ELF RAM symbol to plot directly over SWD.",
                                                )),
                                        )
                                    })
                                    .children(snap.entries.iter().enumerate().map(|(idx, e)| {
                                        let val_txt = e
                                            .last_typed
                                            .map(|v| v.format_adaptive(false))
                                            .unwrap_or_else(|| "--".into());
                                        h_flex()
                                            .id(("wave-elf-entry", idx))
                                            .px_1p5()
                                            .py_1()
                                            .gap_1()
                                            .items_center()
                                            .justify_between()
                                            .rounded_md()
                                            .bg(cx.theme().background)
                                            .border_1()
                                            .border_color(if e.enabled {
                                                sem.success.opacity(0.45)
                                            } else {
                                                border
                                            })
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(
                                                        Button::new(("wave-elf-en", idx))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(if e.enabled { "✓" } else { "○" })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.backend
                                                                        .live_watch
                                                                        .toggle_entry_enabled(idx);
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font_family(mono.clone())
                                                                    .text_size(rem_px(10.5))
                                                                    .font_semibold()
                                                                    .child(e.name.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font_family(mono.clone())
                                                                    .text_size(rem_px(9.5))
                                                                    .text_color(muted_fg)
                                                                    .child(format!(
                                                                        "{} · 0x{:08X} · {}",
                                                                        e.var_type.label(),
                                                                        e.address,
                                                                        val_txt
                                                                    )),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_0p5()
                                                    .child(
                                                        Button::new(("wave-elf-wr", idx))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(loc_text("改", "改", "W"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    let raw = this
                                                                        .elf_write_input
                                                                        .read(cx)
                                                                        .value()
                                                                        .to_string();
                                                                    let lw = Arc::clone(
                                                                        &this.backend.live_watch,
                                                                    );
                                                                    let backend =
                                                                        this.backend.clone();
                                                                    cx.spawn(async move |view, cx| {
                                                                        let res = cx
                                                                            .background_executor()
                                                                            .spawn(async move {
                                                                                lw.write_entry_online(
                                                                                    idx, &raw,
                                                                                )
                                                                            })
                                                                            .await;
                                                                        let _ = view.update(
                                                                            cx,
                                                                            |_, cx| {
                                                                                match res {
                                                                                    Ok((
                                                                                        nm,
                                                                                        addr,
                                                                                        wv,
                                                                                        used,
                                                                                    )) => backend
                                                                                        .notify_success(
                                                                                            format!(
                                                                                                "SWD 在线写入 {} [0x{:08X}] = {} ({})",
                                                                                                nm,
                                                                                                addr,
                                                                                                wv.format_adaptive(false),
                                                                                                used
                                                                                            ),
                                                                                        ),
                                                                                    Err(err) => backend
                                                                                        .notify_warn(err),
                                                                                }
                                                                                cx.notify();
                                                                            },
                                                                        );
                                                                    })
                                                                    .detach();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("wave-elf-rm", idx))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("×")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.backend
                                                                        .live_watch
                                                                        .remove_entry(idx);
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            )
                                    })),
                            ),
                    ),
            )
            // ELF Symbol Browser (searchable)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(
                        div()
                            .text_size(rem_px(10.5))
                            .font_bold()
                            .text_color(muted_fg)
                            .child(loc_text(
                                "ELF / DWARF 全局与结构体变量",
                                "ELF / DWARF 全域與結構體變數",
                                "ELF / DWARF RAM Symbols",
                            )),
                    )
                    .child(Input::new(&self.elf_filter_input).xsmall())
                    .child(
                        div()
                            .id("wave-elf-sym-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .when(filtered_syms.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .p_2()
                                                .text_size(rem_px(10.5))
                                                .text_color(muted_fg)
                                                .child(if current_elf.is_none() {
                                                    loc_text(
                                                        "点击上方「加载 ELF」选择编译产物 (.elf/.axf)",
                                                        "點擊上方「載入 ELF」選擇編譯產物 (.elf/.axf)",
                                                        "Click 'Load ELF' above to inspect RAM variables",
                                                    )
                                                } else {
                                                    loc_text(
                                                        "无匹配的 RAM 符号",
                                                        "無符合的 RAM 符號",
                                                        "No matching RAM symbols",
                                                    )
                                                }),
                                        )
                                    })
                                    .children(filtered_syms.into_iter().enumerate().map(
                                        |(i, sym)| {
                                            let sym_addr = sym.address as u32;
                                            let already = watched_keys
                                                .iter()
                                                .any(|(n, a)| n == &sym.name && *a == sym_addr);
                                            let sym_name = sym.name.clone();
                                            let sym_ty = sym.suggested_var_type.unwrap_or_else(|| {
                                                WatchVarType::from_size_hint(sym.size)
                                            });
                                            h_flex()
                                                .id(("wave-elf-sym", i))
                                                .px_1p5()
                                                .py_0p5()
                                                .gap_1()
                                                .items_center()
                                                .justify_between()
                                                .rounded_md()
                                                .bg(cx.theme().background)
                                                .border_1()
                                                .border_color(border)
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .font_family(mono.clone())
                                                                .text_size(rem_px(10.5))
                                                                .child(sym.name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .font_family(mono.clone())
                                                                .text_size(rem_px(9.5))
                                                                .text_color(muted_fg)
                                                                .child(format!(
                                                                    "0x{:08X} · {} · {}B",
                                                                    sym_addr,
                                                                    sym_ty.label(),
                                                                    sym.size
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    Button::new(("wave-elf-add", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label(if already { "✓" } else { "+" })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.backend.live_watch.add_entry(
                                                                    sym_name.clone(),
                                                                    sym_addr,
                                                                    sym_ty,
                                                                );
                                                                this.source_filter = Some(
                                                                    SWD_ELF_SOURCE_PORT.to_string(),
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                        },
                                    )),
                            ),
                    ),
            )
    }

    /// Clean empty-state onboarding shown instead of misleading fake `[SIM]` startup waveforms.
    #[inline(never)]
    pub(super) fn render_empty_source_guide(
        &self,
        active_stream_sources: &[ActiveTelemetrySource],
        sem: SemanticColors,
        card_bg: Hsla,
        border: Hsla,
        muted_fg: Hsla,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lw_snap = self.backend.live_watch.snapshot();
        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .items_center()
            .justify_center()
            .p_6()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(border)
            .child(
                v_flex()
                    .w_full()
                    .max_w(rem_px(900.))
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_bold()
                                    .child(loc_text(
                                        "接入实时波形数据源",
                                        "接入即時波形資料源",
                                        "Connect a Live Waveform Source",
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(loc_text(
                                        "支持五种真实硬件数据源：串口 / SEGGER RTT / TCP / UDP（走协议解析）以及 ELF 内存变量直采（SWD 直读 · 免协议）。",
                                        "支援五種真實硬體資料源：序列埠 / SEGGER RTT / TCP / UDP（走協定解析）以及 ELF 記憶體變數直採（SWD 直讀 · 免協定）。",
                                        "Supports 5 live sources: Serial, RTT, TCP, UDP (protocol-decoded) and SWD/ELF RAM variables (zero-protocol).",
                                    )),
                            ),
                    )
                    // Balanced 2-column widescreen cards (no redundant triple box-in-box nesting)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .gap_3()
                            // Left: Streaming Protocol Sources
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_4()
                                    .gap_2()
                                    .rounded_xl()
                                    .bg(cx.theme().background)
                                    .border_1()
                                    .border_color(border)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .child(loc_text(
                                                "1. 流式协议源（串口 / RTT / TCP / UDP）",
                                                "1. 串流協定源（序列埠 / RTT / TCP / UDP）",
                                                "1. Streaming Protocol Sources (Serial / RTT / TCP / UDP)",
                                            )),
                                    )
                                    .child(if active_stream_sources.is_empty() {
                                        div()
                                            .flex_1()
                                            .text_size(rem_px(11.0))
                                            .text_color(muted_fg)
                                            .child(loc_text(
                                                "当前暂无已连接会话。前往「串口终端」打开串口 / RTT / TCP / UDP 后，数据将自动推送至本页，并可在顶栏按源切换 Auto / FireWater / JustFloat / Custom Binary 协议。",
                                                "目前暫無已連線會話。前往「序列埠終端」開啟序列埠 / RTT / TCP / UDP 後，資料將自動推送至本頁，並可在頂欄按源切換協定。",
                                                "No active sessions yet. Open Serial, RTT, TCP, or UDP in Serial Terminal to stream here automatically.",
                                            ))
                                            .into_any_element()
                                    } else {
                                        h_flex()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .children(active_stream_sources.iter().map(|s| {
                                                let kind_lbl = match s.kind {
                                                    TelemetrySourceKind::Serial => "串口",
                                                    TelemetrySourceKind::Rtt => "RTT",
                                                    TelemetrySourceKind::Network => "TCP/UDP",
                                                    TelemetrySourceKind::SwdWatch => "SWD",
                                                    TelemetrySourceKind::Simulated => "SIM",
                                                };
                                                Tag::info().xsmall().child(format!(
                                                    "{} [{}] · {:?}",
                                                    s.source_id, kind_lbl, s.mode
                                                ))
                                            }))
                                            .into_any_element()
                                    }),
                            )
                            // Right: Zero-protocol ELF Watch card
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_4()
                                    .gap_2()
                                    .rounded_xl()
                                    .bg(sem.success.opacity(0.08))
                                    .border_1()
                                    .border_color(sem.success.opacity(0.4))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(sem.success)
                                                    .child(loc_text(
                                                        "2. ELF 变量直采（SWD 内存直读 · 免协议）",
                                                        "2. ELF 變數直採（SWD 記憶體直讀 · 免協定）",
                                                        "2. ELF Variable Direct Watch (SWD · Zero Protocol)",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono)
                                                    .text_size(rem_px(10.5))
                                                    .text_color(muted_fg)
                                                    .child(format!("已选 {} 变量", lw_snap.entries.len())),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(rem_px(11.0))
                                            .text_color(muted_fg)
                                            .child(loc_text(
                                                "加载编译生成的 .elf 文件后直接勾选全局变量或结构体成员，通过 DAPLink / J-Link 批量合并读取 SRAM，无需修改设备固件代码。",
                                                "載入編譯生成的 .elf 檔案後直接勾選全域變數或結構體成員，透過 DAPLink / J-Link 批次合併讀取 SRAM，無需修改設備韌體程式碼。",
                                                "Load your .elf file and pick global/struct variables to sample over SWD without adding any firmware protocol.",
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .pt_1()
                                            .child(
                                                Button::new("empty-open-elf-panel")
                                                    .small()
                                                    .primary()
                                                    .label(loc_text(
                                                        "打开 ELF 变量直采面板",
                                                        "開啟 ELF 變數直採面板",
                                                        "Open ELF Watch Panel",
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.show_elf_panel = true;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("empty-load-elf")
                                                    .small()
                                                    .ghost()
                                                    .icon(IconName::FolderOpen)
                                                    .label(loc_text("加载 .elf 文件", "載入 .elf 檔案", "Load .elf"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.pick_and_load_elf(cx);
                                                    })),
                                            ),
                                    ),
                            ),
                    )
                    // Clean footer strip for 50Hz demo
                    .child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_2()
                            .justify_between()
                            .items_center()
                            .rounded_lg()
                            .bg(cx.theme().background)
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .text_size(rem_px(11.))
                                    .text_color(muted_fg)
                                    .child(loc_text(
                                        "暂未连接硬件？可开启内置 50Hz 演示信号预览示波器、触发与 FFT 频谱分析：",
                                        "暫未連接硬體？可開啟內建 50Hz 示範訊號預覽示波器、觸發與 FFT 頻譜分析：",
                                        "No hardware attached? Preview oscilloscope, trigger & FFT with 50Hz demo signal:",
                                    )),
                            )
                            .child(
                                Button::new("empty-start-sim")
                                    .xsmall()
                                    .ghost()
                                    .label(loc_text("启动 50Hz 演示", "啟動 50Hz 示範", "50Hz Demo"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_simulation(cx);
                                    })),
                            ),
                    ),
            )
    }
}
