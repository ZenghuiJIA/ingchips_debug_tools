use super::common::parse_hex_u32_strict;
use super::memory_inspector::MemoryInspectorView;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context, Hsla};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    select::Select,
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
pub use hil_desktop_core::{add_watch_entry_dedup, LiveWatchEntry};
use hil_desktop_core::{WatchValue, WatchVarType};
use std::path::Path;
use std::sync::Arc;

pub const STREAM_INTERVALS_MS: [u64; 4] = [20, 50, 100, 250];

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
                        let rebound = v
                            .backend
                            .live_watch
                            .rebind_from_elf_symbols(&art.watch_summary.symbols);
                        v.elf_file_path = Some(art.path.clone());
                        v.elf_file_mtime = art.mtime;
                        v.elf_has_dwarf = has_dwarf;
                        v.elf_symbols = art.watch_summary.symbols.clone();
                        v.show_live_watch = true;
                        v.backend
                            .config
                            .update(|cfg| cfg.memory_show_live_watch = true);
                        backend.notify_success(format!(
                            "已共享解析 {} 个 RAM 变量（DWARF={}，展开结构体/数组成员 {} 个，同步 {} 个监控地址）",
                            total_ram,
                            if has_dwarf { "是" } else { "否" },
                            expanded,
                            rebound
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

    pub(super) fn toggle_watch_stream(&mut self, cx: &mut Context<Self>) {
        let ms = STREAM_INTERVALS_MS[self.interval_idx % STREAM_INTERVALS_MS.len()];
        self.backend.live_watch.set_interval_ms(ms);
        match self.backend.live_watch.toggle() {
            Ok(true) => {
                self.backend
                    .notify_success("已启动共享 SWD/ELF 合并直采（免协议直推实时波形）");
            }
            Ok(false) => {
                self.backend.notify_info("已停止 SWD Live Watch 采样");
            }
            Err(e) => {
                self.backend.notify_warn(e);
            }
        }
        cx.notify();
    }

    pub(super) fn write_watch_var_online(&mut self, idx: usize, cx: &mut Context<Self>) {
        let raw_text = self.watch_write_input.read(cx).value().trim().to_string();
        if raw_text.is_empty() {
            self.backend
                .notify_warn("请先在「在线改值」输入框中填入数值（支持 64-bit 整数 / 浮点 / 0x 十六进制）");
            return;
        }
        let lw = Arc::clone(&self.backend.live_watch);
        let backend = self.backend.clone();
        let prefer_hex = self.watch_prefer_hex;
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { lw.write_entry_online(idx, &raw_text) })
                .await;
            let _ = view.update(cx, |_, cx| {
                match res {
                    Ok((name, addr, parsed_wv, used)) => {
                        backend.notify_success(format!(
                            "原子在线改写 {} [0x{:08X}] = {} ({})",
                            name,
                            addr,
                            parsed_wv.format_adaptive(prefer_hex),
                            used
                        ));
                    }
                    Err(e) => {
                        backend.notify_error(format!("在线改写失败: {}", e));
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
        self.backend.live_watch.emit_demo_sample();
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
        let prefer_hex = self.watch_prefer_hex;
        let lw_snap = self.backend.live_watch.snapshot();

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
                                    .label(if lw_snap.streaming {
                                        "停止推送"
                                    } else {
                                        "高频推波形"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_watch_stream(cx)
                                    }));
                                if lw_snap.streaming {
                                    b.danger()
                                } else {
                                    b.primary()
                                }
                            }),
                    ),
            )
            .when_some(lw_snap.paused_notice.clone(), |this, note| {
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
                        div()
                            .w(rem_px(76.))
                            .child(Select::new(&self.watch_type_select).xsmall()),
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
                                        let added = this.backend.live_watch.add_entry(
                                            name.clone(),
                                            addr,
                                            ty,
                                        );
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
                            lw_snap.entries.iter().enumerate().map(|(idx, w)| {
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
                                                this.backend.live_watch.toggle_entry_enabled(idx);
                                                cx.notify();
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
                                                this.backend.live_watch.remove_entry(idx);
                                                cx.notify();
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
                                                            let ty = s_clone
                                                                .suggested_var_type
                                                                .unwrap_or_else(|| {
                                                                    WatchVarType::from_size_hint(
                                                                        s_clone.size,
                                                                    )
                                                                });
                                                            let added =
                                                                this.backend.live_watch.add_entry(
                                                                    s_clone.name.clone(),
                                                                    s_clone.address as u32,
                                                                    ty,
                                                                );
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
