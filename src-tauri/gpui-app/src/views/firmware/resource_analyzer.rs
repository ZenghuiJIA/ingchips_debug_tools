use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, px, relative, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{BackendEvent, DesktopBackend, ElfSectionSummary};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const MAX_ANALYZER_ITEMS: usize = 200;

#[derive(Debug, Clone)]
pub(crate) struct AnalyzerRow {
    pub name: String,
    pub badge: String,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub sort_bytes: u64,
}

pub(crate) struct ParsedFirmwareResources {
    pub flash_used_kb: f32,
    pub ram_used_kb: f32,
    pub symbol_rows: Vec<AnalyzerRow>,
    pub section_rows: Vec<AnalyzerRow>,
    pub status_note: String,
}

/// Attribute an allocated ELF section's byte footprint to `(flash_bytes, ram_bytes)` using true ELF flags.
pub(crate) fn classify_elf_section_usage(sec: &ElfSectionSummary) -> (u64, u64) {
    if !sec.is_alloc || sec.size == 0 {
        return (0, 0);
    }
    let low = sec.name.to_ascii_lowercase();
    let is_init_data = sec.is_writable
        && !sec.is_nobits
        && (low == ".data" || low.starts_with(".data.") || low.starts_with("rw_"));
    if is_init_data {
        (sec.size, sec.size)
    } else if sec.is_writable || sec.is_nobits || low.contains("stack") || low.contains("heap") {
        (0, sec.size)
    } else {
        (sec.size, 0)
    }
}

pub struct FirmwareResourceAnalyzerView {
    backend: DesktopBackend,
    _ws_sub_id: u64,
    ws_elf_dirty: Arc<AtomicBool>,
    loaded_path: Option<PathBuf>,
    loaded_file: Option<String>,
    flash_used_kb: Option<f32>,
    flash_total_kb: f32,
    ram_used_kb: Option<f32>,
    ram_total_kb: f32,
    symbol_rows: Vec<AnalyzerRow>,
    section_rows: Vec<AnalyzerRow>,
    show_sections_mode: bool,
    filter_input: Option<Entity<InputState>>,
    _filter_sub: Option<Subscription>,
    is_loading: bool,
    status_note: String,
}

impl Drop for FirmwareResourceAnalyzerView {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._ws_sub_id);
    }
}

impl FirmwareResourceAnalyzerView {
    pub fn new(backend: DesktopBackend) -> Self {
        let ws_elf_dirty = Arc::new(AtomicBool::new(true));
        let dirty_ref = Arc::clone(&ws_elf_dirty);
        let ws_sub_id = backend.events.subscribe(move |ev| {
            if matches!(ev, BackendEvent::WorkspaceChanged) {
                dirty_ref.store(true, Ordering::Release);
            }
        });

        Self {
            backend,
            _ws_sub_id: ws_sub_id,
            ws_elf_dirty,
            loaded_path: None,
            loaded_file: None,
            flash_used_kb: None,
            flash_total_kb: 512.0,
            ram_used_kb: None,
            ram_total_kb: 64.0,
            symbol_rows: Vec::new(),
            section_rows: Vec::new(),
            show_sections_mode: false,
            filter_input: None,
            _filter_sub: None,
            is_loading: false,
            status_note: loc_text(
                "尚未加载固件文件。点击「打开 ELF / AXF / MAP」执行基于 ELF Section Flags 的真实静态占用解析。",
                "尚未載入韌體檔案。點擊「開啟 ELF / AXF / MAP」執行基於 ELF Section Flags 的真實靜態佔用解析。",
                "No firmware loaded yet. Click 'Open ELF / AXF / MAP' for flag-accurate Flash & SRAM analysis.",
            )
            .to_string(),
        }
    }

    fn parse_real_firmware_file(
        backend: &DesktopBackend,
        path: &Path,
    ) -> Result<ParsedFirmwareResources, String> {
        let p_str = path.display().to_string();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "elf" || ext == "axf" || ext == "out" {
            // Singleton `(path, mtime, len)`-cached ELF artifact shared across all views
            let artifact = backend.workspace.load_or_get_elf(path)?;

            let mut sec_attr_map: HashMap<String, (bool, bool)> = HashMap::new();
            let mut section_rows = Vec::new();
            for sec in &artifact.sections {
                let (fl, rm) = classify_elf_section_usage(sec);
                if fl == 0 && rm == 0 {
                    continue;
                }
                sec_attr_map.insert(sec.name.clone(), (fl > 0, rm > 0));
                let flag_tag = match (sec.is_executable, sec.is_writable, sec.is_nobits) {
                    (true, _, _) => "EXEC/RO",
                    (false, true, true) => "NOBITS/RW",
                    (false, true, false) => "DATA/RW",
                    (false, false, _) => "ALLOC/RO",
                };
                section_rows.push(AnalyzerRow {
                    name: sec.name.clone(),
                    badge: format!("0x{:08X} · {}", sec.address, flag_tag),
                    flash_bytes: fl,
                    ram_bytes: rm,
                    sort_bytes: fl.max(rm),
                });
            }
            section_rows.sort_by(|a, b| b.sort_bytes.cmp(&a.sort_bytes));

            let mut symbol_rows = Vec::with_capacity(artifact.top_symbols.len());
            for (sym_name, sec_name, sz) in artifact.top_symbols.iter().take(MAX_ANALYZER_ITEMS) {
                let (in_fl, in_rm) = sec_attr_map
                    .get(sec_name)
                    .copied()
                    .unwrap_or_else(|| {
                        let low = sec_name.to_ascii_lowercase();
                        let rm = low.contains("bss")
                            || low.contains("ram")
                            || low.contains("stack")
                            || low.contains("heap");
                        let dt = low == ".data" || low.starts_with(".data.");
                        if dt {
                            (true, true)
                        } else if rm {
                            (false, true)
                        } else {
                            (true, false)
                        }
                    });
                symbol_rows.push(AnalyzerRow {
                    name: sym_name.clone(),
                    badge: sec_name.clone(),
                    flash_bytes: if in_fl { *sz } else { 0 },
                    ram_bytes: if in_rm { *sz } else { 0 },
                    sort_bytes: *sz,
                });
            }

            let flash_used_kb = artifact.flash_used_bytes as f32 / 1024.0;
            let ram_used_kb = artifact.ram_used_bytes as f32 / 1024.0;
            return Ok(ParsedFirmwareResources {
                flash_used_kb,
                ram_used_kb,
                symbol_rows,
                section_rows,
                status_note: format!(
                    "共享 ELF 缓存解析完成（SHF_ALLOC/SHF_WRITE/SHT_NOBITS 精确段属性，{} 个段 / Top {} 符号）",
                    artifact.sections.len(),
                    artifact.top_symbols.len()
                ),
            });
        }

        // `.map` files -> prefer pure-Rust `hil_runtime::native_analyze`, fall back to Python daemon
        let map_args = json!({ "file_path": p_str });
        let res = hil_runtime::native_analyze::analyze_firmware_resources(&map_args)
            .or_else(|_| backend.daemon.call_tool("analyze_firmware_resources", map_args))?;
        let summary = res.get("summary");
        let flash_b = summary
            .and_then(|s| {
                s.get("rom_total_bytes")
                    .or_else(|| s.get("flash_used_bytes"))
            })
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let ram_b = summary
            .and_then(|s| s.get("ram_total_bytes").or_else(|| s.get("ram_used_bytes")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let mut symbol_rows = Vec::new();
        if let Some(mods) = res.get("modules").and_then(|v| v.as_array()) {
            for m in mods.iter().take(MAX_ANALYZER_ITEMS) {
                let name = m
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("module")
                    .to_string();
                let fsz = m
                    .get("rom_total")
                    .or_else(|| m.get("flash_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let rsz = m
                    .get("ram_total")
                    .or_else(|| m.get("ram_bytes"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if fsz == 0 && rsz == 0 {
                    continue;
                }
                symbol_rows.push(AnalyzerRow {
                    name,
                    badge: "MAP Module".into(),
                    flash_bytes: fsz,
                    ram_bytes: rsz,
                    sort_bytes: fsz.saturating_add(rsz),
                });
            }
        }
        symbol_rows.sort_by(|a, b| b.sort_bytes.cmp(&a.sort_bytes));
        let toolchain = res
            .get("toolchain")
            .and_then(|v| v.as_str())
            .unwrap_or("Linker MAP");
        Ok(ParsedFirmwareResources {
            flash_used_kb: flash_b as f32 / 1024.0,
            ram_used_kb: ram_b as f32 / 1024.0,
            symbol_rows,
            section_rows: Vec::new(),
            status_note: format!("{} 链接映射文件解析完成 (Top {} 模块)", toolchain, MAX_ANALYZER_ITEMS),
        })
    }

    pub fn load_file_path(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        let fname = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("firmware")
            .to_string();
        let full_display = p.display().to_string();
        let backend = self.backend.clone();
        self.is_loading = true;
        self.status_note = format!(
            "{} {}...",
            loc_text("正在后台解析", "正在背景解析", "Analyzing"),
            fname
        );
        cx.notify();

        cx.spawn(async move |view, cx| {
            let p_for_bg = p.clone();
            let res = cx
                .background_executor()
                .spawn(async move { Self::parse_real_firmware_file(&backend, &p_for_bg) })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_loading = false;
                match res {
                    Ok(parsed) => {
                        let f_kb = parsed.flash_used_kb;
                        let r_kb = parsed.ram_used_kb;
                        if parsed.section_rows.is_empty() {
                            v.show_sections_mode = false;
                        }
                        v.loaded_path = Some(p);
                        v.loaded_file = Some(full_display);
                        v.flash_used_kb = Some(f_kb);
                        v.ram_used_kb = Some(r_kb);
                        v.symbol_rows = parsed.symbol_rows;
                        v.section_rows = parsed.section_rows;
                        v.status_note = parsed.status_note;
                        v.backend.notify_success(format!(
                            "已分析 {}: Flash {:.1} KB / SRAM {:.1} KB",
                            fname, f_kb, r_kb
                        ));
                    }
                    Err(e) => {
                        v.status_note = format!("解析失败: {}", e);
                        v.backend.notify_error(format!("固件资源分析失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_load_elf_sync_and_toggle(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(f32, f32, usize, usize), String> {
        let parsed = Self::parse_real_firmware_file(&self.backend, path)?;
        let f_kb = parsed.flash_used_kb;
        let r_kb = parsed.ram_used_kb;
        let syms = parsed.symbol_rows.len();
        let secs = parsed.section_rows.len();
        self.loaded_path = Some(path.to_path_buf());
        self.loaded_file = path.file_name().and_then(|s| s.to_str()).map(str::to_string);
        self.flash_used_kb = Some(f_kb);
        self.ram_used_kb = Some(r_kb);
        self.symbol_rows = parsed.symbol_rows;
        self.section_rows = parsed.section_rows;
        self.show_sections_mode = !self.show_sections_mode;
        cx.notify();
        Ok((f_kb, r_kb, syms, secs))
    }
}

impl Render for FirmwareResourceAnalyzerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Lazy-init live search/filter input on first render
        if self.filter_input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(loc_text(
                    "筛选符号 / 段名 / 模块 (支持大小写不敏感匹配)...",
                    "篩選符號 / 段名 / 模組 (支援大小寫不敏感比對)...",
                    "Filter symbol / section / module (case-insensitive)...",
                ))
            });
            let sub = cx.subscribe_in(
                &input,
                window,
                |_this, _state, _ev: &InputEvent, _window, cx| {
                    cx.notify();
                },
            );
            self.filter_input = Some(input);
            self._filter_sub = Some(sub);
        }

        // Auto-sync from shared WorkspaceContext ELF when available (without clobbering an opened .map)
        if self.ws_elf_dirty.swap(false, Ordering::AcqRel) && !self.is_loading {
            let is_map_loaded = self
                .loaded_path
                .as_ref()
                .and_then(|p| p.extension())
                .and_then(|s| s.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("map"))
                .unwrap_or(false);
            if !is_map_loaded {
                if let Some(ws_elf) = self.backend.workspace.elf_path() {
                    if ws_elf.is_file() && self.loaded_path.as_deref() != Some(ws_elf.as_path()) {
                        self.load_file_path(ws_elf, cx);
                    }
                }
            }
        }

        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let accent: Hsla = sem.info;
        let flash_color: Hsla = sem.success;
        let ram_color: Hsla = sem.info;
        let danger_color: Hsla = sem.danger;

        let flash_used = self.flash_used_kb.unwrap_or(0.0);
        let ram_used = self.ram_used_kb.unwrap_or(0.0);
        let flash_pct = (flash_used / self.flash_total_kb.max(1.0)) * 100.0;
        let ram_pct = (ram_used / self.ram_total_kb.max(1.0)) * 100.0;

        let filter_query = self
            .filter_input
            .as_ref()
            .map(|inp| inp.read(cx).value().trim().to_ascii_lowercase())
            .unwrap_or_default();

        let active_rows = if self.show_sections_mode && !self.section_rows.is_empty() {
            &self.section_rows
        } else {
            &self.symbol_rows
        };
        let total_rows_count = active_rows.len();
        let filtered_rows: Vec<&AnalyzerRow> = active_rows
            .iter()
            .filter(|r| {
                filter_query.is_empty()
                    || r.name.to_ascii_lowercase().contains(&filter_query)
                    || r.badge.to_ascii_lowercase().contains(&filter_query)
            })
            .collect();

        let ws_elf_opt = self.backend.workspace.elf_path().filter(|p| p.is_file());
        let can_sync_ws_elf = ws_elf_opt
            .as_ref()
            .map(|wp| self.loaded_path.as_deref() != Some(wp.as_path()))
            .unwrap_or(false);
        let has_sections_toggle = !self.section_rows.is_empty();
        let filter_input_entity = self.filter_input.clone().unwrap();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(32.0))
                                    .h(rem_px(32.0))
                                    .rounded_lg()
                                    .bg(accent.opacity(0.14))
                                    .border_1()
                                    .border_color(accent.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(IconName::ChartPie).small().text_color(accent),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "固件 Flash / SRAM 静态资源分析器",
                                        "韌體 Flash / SRAM 靜態資源分析器",
                                        "Firmware Flash / SRAM Resource Analyzer",
                                    )))
                                    .child(
                                        div()
                                            .text_size(rem_px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .child(
                                                self.loaded_file
                                                    .clone()
                                                    .unwrap_or_else(|| self.status_note.clone()),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .when(can_sync_ws_elf, |bar| {
                                let ws_p = ws_elf_opt.clone().unwrap();
                                bar.child(
                                    Button::new("an-sync-ws")
                                        .xsmall()
                                        .ghost()
                                        .disabled(self.is_loading)
                                        .label(loc_text(
                                            "同步工作区 ELF",
                                            "同步工作區 ELF",
                                            "Sync Workspace ELF",
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.load_file_path(ws_p.clone(), cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("an-flash-cap")
                                    .xsmall()
                                    .label(format!(
                                        "{}: {:.0} KB",
                                        loc_text("Flash上限", "Flash上限", "Flash Cap"),
                                        self.flash_total_kb
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        const CAPS: &[f32] =
                                            &[64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0];
                                        let idx = CAPS
                                            .iter()
                                            .position(|&c| (c - this.flash_total_kb).abs() < 1.0)
                                            .unwrap_or(3);
                                        this.flash_total_kb = CAPS[(idx + 1) % CAPS.len()];
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("an-ram-cap")
                                    .xsmall()
                                    .label(format!(
                                        "{}: {:.0} KB",
                                        loc_text("RAM上限", "RAM上限", "SRAM Cap"),
                                        self.ram_total_kb
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        const CAPS: &[f32] =
                                            &[16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0];
                                        let idx = CAPS
                                            .iter()
                                            .position(|&c| (c - this.ram_total_kb).abs() < 1.0)
                                            .unwrap_or(2);
                                        this.ram_total_kb = CAPS[(idx + 1) % CAPS.len()];
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("an-pick")
                                    .small()
                                    .primary()
                                    .disabled(self.is_loading)
                                    .label(if self.is_loading {
                                        loc_text("正在解析...", "正在解析...", "Analyzing...")
                                    } else {
                                        loc_text(
                                            "打开 ELF / AXF / MAP",
                                            "開啟 ELF / AXF / MAP",
                                            "Open ELF / AXF / MAP",
                                        )
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.is_loading {
                                            return;
                                        }
                                        cx.spawn(async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Firmware / Map",
                                                            &["elf", "axf", "out", "map"],
                                                        )
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    v.load_file_path(p, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("an-export-md")
                                    .small()
                                    .disabled(self.loaded_file.is_none())
                                    .label(loc_text(
                                        "导出 Markdown 报告",
                                        "匯出 Markdown 報告",
                                        "Export Markdown",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.loaded_file.is_none() {
                                            this.backend.notify_warn(loc_text(
                                                "请先打开 ELF/AXF/MAP 文件后再导出报告",
                                                "請先開啟 ELF/AXF/MAP 檔案後再匯出報告",
                                                "Open an ELF/AXF/MAP file before exporting report",
                                            ));
                                            return;
                                        }
                                        let mut md = format!(
                                            "# Firmware Resource Report\n\n- Source: `{}`\n- Flash: {:.2} / {:.0} KB ({:.1}%)\n- SRAM: {:.2} / {:.0} KB ({:.1}%)\n\n",
                                            this.loaded_file.as_deref().unwrap_or(""),
                                            flash_used,
                                            this.flash_total_kb,
                                            flash_pct,
                                            ram_used,
                                            this.ram_total_kb,
                                            ram_pct
                                        );
                                        if !this.section_rows.is_empty() {
                                            md.push_str("## ELF Allocated Sections\n\n| Section | Attributes | Flash (KB) | SRAM (KB) |\n|---|---|---|---|\n");
                                            for r in &this.section_rows {
                                                md.push_str(&format!(
                                                    "| `{}` | {} | {:.2} | {:.2} |\n",
                                                    r.name,
                                                    r.badge,
                                                    r.flash_bytes as f64 / 1024.0,
                                                    r.ram_bytes as f64 / 1024.0
                                                ));
                                            }
                                            md.push('\n');
                                        }
                                        md.push_str("## Top Symbols / Modules\n\n| Symbol / Module | Section / Type | Flash (KB) | SRAM (KB) |\n|---|---|---|---|\n");
                                        for r in &this.symbol_rows {
                                            md.push_str(&format!(
                                                "| `{}` | {} | {:.2} | {:.2} |\n",
                                                r.name,
                                                r.badge,
                                                r.flash_bytes as f64 / 1024.0,
                                                r.ram_bytes as f64 / 1024.0
                                            ));
                                        }
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_view, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("Markdown", &["md"])
                                                        .set_file_name(
                                                            "firmware_resource_report.md",
                                                        )
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, md)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "报告已导出至 {}",
                                                        p.display()
                                                    )),
                                                    Err(e) => backend.notify_error(format!(
                                                        "导出失败: {}",
                                                        e
                                                    )),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(usage_bar_card(
                        loc_text("Flash 占用", "Flash 佔用", "Flash Usage").to_string(),
                        self.flash_used_kb,
                        self.flash_total_kb,
                        flash_pct,
                        flash_color,
                        danger_color,
                        theme.secondary,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(usage_bar_card(
                        loc_text("SRAM 占用", "SRAM 佔用", "SRAM Usage").to_string(),
                        self.ram_used_kb,
                        self.ram_total_kb,
                        ram_pct,
                        ram_color,
                        danger_color,
                        theme.secondary,
                        theme.border,
                        theme.muted_foreground,
                    )),
            )
            // Search & View Mode Switch Bar
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(220.0))
                            .child(Input::new(&filter_input_entity).xsmall().cleanable(true)),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when(has_sections_toggle, |bar| {
                                bar.child(
                                    Button::new("an-mode-syms")
                                        .xsmall()
                                        .when(!self.show_sections_mode, |b| b.primary())
                                        .when(self.show_sections_mode, |b| b.ghost())
                                        .label(format!(
                                            "{} ({})",
                                            loc_text("Top 符号", "Top 符號", "Top Symbols"),
                                            self.symbol_rows.len()
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_sections_mode = false;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("an-mode-secs")
                                        .xsmall()
                                        .when(self.show_sections_mode, |b| b.primary())
                                        .when(!self.show_sections_mode, |b| b.ghost())
                                        .label(format!(
                                            "{} ({})",
                                            loc_text("ELF 段分布", "ELF 段分佈", "ELF Sections"),
                                            self.section_rows.len()
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_sections_mode = true;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} {} / {}",
                                        loc_text("显示", "顯示", "Showing"),
                                        filtered_rows.len(),
                                        total_rows_count
                                    )),
                            ),
                    ),
            )
            .child(
                div()
                    .id("analyzer-sym-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(theme.muted_foreground)
                                            .child(self.status_note.clone()),
                                    ),
                            )
                            .when(filtered_rows.is_empty(), |this| {
                                this.child(
                                    div()
                                        .p_4()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(if total_rows_count == 0 {
                                            self.status_note.clone()
                                        } else {
                                            loc_text(
                                                "没有匹配当前筛选关键词的符号或段。",
                                                "沒有符合目前篩選關鍵字的符號或段。",
                                                "No symbols or sections match the current filter.",
                                            )
                                            .to_string()
                                        }),
                                )
                            })
                            .children(filtered_rows.into_iter().map(|row| {
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .font_family(theme.mono_font_family.clone())
                                            .font_semibold()
                                            .child(row.name.clone()),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(Tag::secondary().xsmall().child(row.badge.clone()))
                                            .when(row.flash_bytes > 0, |el| {
                                                el.child(
                                                    div()
                                                        .w(rem_px(98.0))
                                                        .font_family(theme.mono_font_family.clone())
                                                        .text_color(flash_color)
                                                        .font_semibold()
                                                        .child(format!(
                                                            "FL {:.2} KB",
                                                            row.flash_bytes as f64 / 1024.0
                                                        )),
                                                )
                                            })
                                            .when(row.ram_bytes > 0, |el| {
                                                el.child(
                                                    div()
                                                        .w(rem_px(98.0))
                                                        .font_family(theme.mono_font_family.clone())
                                                        .text_color(ram_color)
                                                        .font_semibold()
                                                        .child(format!(
                                                            "RAM {:.2} KB",
                                                            row.ram_bytes as f64 / 1024.0
                                                        )),
                                                )
                                            }),
                                    )
                            })),
                    ),
            )
    }
}

fn usage_bar_card(
    title: String,
    used: Option<f32>,
    total: f32,
    pct: f32,
    color: Hsla,
    danger_color: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    let overflow = used.is_some() && pct > 100.0;
    let bar_color: Hsla = if overflow { danger_color } else { color };
    let summary = match used {
        Some(u) if overflow => format!(
            "{:.1} / {:.0} KB ({:.1}% ⚠ {})",
            u,
            total,
            pct,
            loc_text("超限!", "超限!", "Overflow!")
        ),
        Some(u) => format!("{:.1} / {:.0} KB ({:.1}%)", u, total, pct),
        None => loc_text(
            "未测量 (请加载 ELF/AXF/MAP)",
            "未測量 (請載入 ELF/AXF/MAP)",
            "Not measured (load ELF/AXF/MAP)",
        )
        .to_string(),
    };
    v_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .p_3()
        .gap_2()
        .rounded_xl()
        .border_1()
        .border_color(if overflow { danger_color } else { border })
        .bg(card_bg)
        .child(
            h_flex()
                .justify_between()
                .gap_2()
                .child(div().text_xs().font_semibold().child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(if overflow { danger_color } else { muted })
                        .child(summary),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(8.0))
                .rounded_full()
                .bg(border)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(if used.is_some() {
                            (pct / 100.0).clamp(0.0, 1.0)
                        } else {
                            0.0
                        }))
                        .bg(bar_color),
                ),
        )
}
