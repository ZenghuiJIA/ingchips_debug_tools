use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, relative, Context, Entity, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::json;

#[derive(Debug, Clone)]
pub(crate) struct MergeSegment {
    pub name: String,
    pub path: String,
    pub is_hex: bool,
    pub base_addr: u32,
    pub data_bytes: usize,
    pub span_bytes: usize,
    /// Half-open `[start, end)` occupied byte intervals in target address space.
    /// Sparse `.hex` files may contain multiple non-contiguous intervals with holes between them.
    pub sub_ranges: Vec<(u64, u64)>,
}

impl MergeSegment {
    pub fn new_bin(name: String, path: String, base_addr: u32, data_bytes: usize) -> Self {
        let start = base_addr as u64;
        let end = start.saturating_add(data_bytes as u64);
        let sub_ranges = if data_bytes > 0 {
            vec![(start, end)]
        } else {
            Vec::new()
        };
        Self {
            name,
            path,
            is_hex: false,
            base_addr,
            data_bytes,
            span_bytes: data_bytes,
            sub_ranges,
        }
    }

    pub fn set_bin_base_addr(&mut self, new_addr: u32) {
        if self.is_hex {
            return;
        }
        self.base_addr = new_addr;
        let start = new_addr as u64;
        let end = start.saturating_add(self.data_bytes as u64);
        self.sub_ranges = if self.data_bytes > 0 {
            vec![(start, end)]
        } else {
            Vec::new()
        };
    }

    pub fn min_start(&self) -> u64 {
        self.sub_ranges
            .iter()
            .map(|(s, _)| *s)
            .min()
            .unwrap_or(self.base_addr as u64)
    }

    pub fn max_end(&self) -> u64 {
        self.sub_ranges
            .iter()
            .map(|(_, e)| *e)
            .max()
            .unwrap_or((self.base_addr as u64).saturating_add(self.span_bytes as u64))
    }
}

pub(crate) fn is_hex_firmware_path(path: &str) -> bool {
    let low = path.trim().to_ascii_lowercase();
    low.ends_with(".hex") || low.ends_with(".ihex")
}

/// Exact interval-level overlap detection across `.bin` and sparse multi-segment `.hex` files.
pub(crate) fn detect_segment_overlaps(segments: &[MergeSegment]) -> Vec<String> {
    let mut intervals: Vec<(usize, u64, u64)> = Vec::new();
    for (idx, seg) in segments.iter().enumerate() {
        if seg.sub_ranges.is_empty() && seg.data_bytes > 0 {
            let s = seg.base_addr as u64;
            intervals.push((idx, s, s.saturating_add(seg.data_bytes as u64)));
        } else {
            for &(s, e) in &seg.sub_ranges {
                if e > s {
                    intervals.push((idx, s, e));
                }
            }
        }
    }
    intervals.sort_by_key(|&(idx, s, e)| (s, e, idx));

    let mut overlaps = Vec::new();
    let mut active: Option<(usize, u64, u64)> = None;
    for (idx, start, end) in intervals {
        if let Some((prev_idx, prev_start, prev_end)) = active {
            if start < prev_end && idx != prev_idx {
                let ov_end = end.min(prev_end);
                overlaps.push(format!(
                    "#{} [0x{:08X}..0x{:08X}) 与 #{} [0x{:08X}..0x{:08X}) 重叠 {} B",
                    prev_idx + 1,
                    prev_start,
                    prev_end,
                    idx + 1,
                    start,
                    end,
                    ov_end.saturating_sub(start)
                ));
            }
            if end > prev_end {
                active = Some((idx, start, end));
            }
        } else {
            active = Some((idx, start, end));
        }
    }
    overlaps
}

struct MemoryBarBlock {
    seg_idx: Option<usize>,
    start: u64,
    end: u64,
    width_share: f32,
}

fn build_proportional_memory_blocks(segments: &[MergeSegment]) -> Vec<MemoryBarBlock> {
    let mut intervals: Vec<(usize, u64, u64)> = Vec::new();
    for (idx, seg) in segments.iter().enumerate() {
        for &(s, e) in &seg.sub_ranges {
            if e > s {
                intervals.push((idx, s, e));
            }
        }
    }
    if intervals.is_empty() {
        return Vec::new();
    }
    intervals.sort_by_key(|&(idx, s, e)| (s, e, idx));

    let mut raw_blocks: Vec<(Option<usize>, u64, u64)> = Vec::new();
    let mut cursor = intervals[0].1;
    for (idx, start, end) in intervals {
        if start > cursor {
            raw_blocks.push((None, cursor, start));
        }
        let clamped_start = start.max(cursor);
        if end > clamped_start {
            raw_blocks.push((Some(idx), clamped_start, end));
            cursor = end;
        } else if raw_blocks.len() < 24 {
            // Overlapping range: still display a compact marker block
            raw_blocks.push((Some(idx), start, end));
        }
    }
    // Cap visual blocks to 24 so deeply fragmented sparse HEX files stay crisp
    if raw_blocks.len() > 24 {
        raw_blocks.truncate(24);
    }

    let total_bytes: f32 = raw_blocks
        .iter()
        .map(|(_, s, e)| e.saturating_sub(*s).max(1) as f32)
        .sum::<f32>()
        .max(1.0);
    let min_share = (0.045f32).min(0.8 / raw_blocks.len().max(1) as f32);
    let mut shares: Vec<f32> = raw_blocks
        .iter()
        .map(|(_, s, e)| ((e.saturating_sub(*s).max(1) as f32) / total_bytes).max(min_share))
        .collect();
    let share_sum: f32 = shares.iter().sum::<f32>().max(1e-6);
    for sh in &mut shares {
        *sh /= share_sum;
    }

    raw_blocks
        .into_iter()
        .zip(shares)
        .map(|((seg_idx, start, end), width_share)| MemoryBarBlock {
            seg_idx,
            start,
            end,
            width_share,
        })
        .collect()
}

pub struct FirmwareMergerView {
    backend: DesktopBackend,
    segments: Vec<MergeSegment>,
    selected_seg_idx: usize,
    addr_input: Entity<InputState>,
    pad_byte: u8,
    is_merging: bool,
    status_log: String,
}

impl FirmwareMergerView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let addr_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(loc_text(
                "选中 BIN 分区十六进制基址 (如 0x02004000)",
                "選中 BIN 分區十六進位基址 (如 0x02004000)",
                "Selected BIN hex base address (e.g. 0x02004000)",
            ))
        });
        Self {
            backend,
            segments: Vec::new(),
            selected_seg_idx: 0,
            addr_input,
            pad_byte: 0xFF,
            is_merging: false,
            status_log: loc_text(
                "点击「+ 添加分区 (.bin/.hex)」添加固件。BIN 支持直接输入基址或 ±4K/±64K 微调，HEX 自动锁定内置绝对地址并精确检测稀疏区间重叠。",
                "點擊「+ 添加分區 (.bin/.hex)」添加韌體。BIN 支援直接輸入基址或 ±4K/±64K 微調，HEX 自動鎖定內置絕對位址並精確檢測稀疏區間重疊。",
                "Add .bin/.hex segments. BIN base addresses are editable; HEX uses embedded absolute addresses with sparse overlap detection.",
            )
            .to_string(),
        }
    }

    fn sync_selected_addr_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(seg) = self.segments.get(self.selected_seg_idx) {
            let val = format!("0x{:08X}", seg.base_addr);
            self.addr_input
                .update(cx, |st, cx| st.set_value(val, window, cx));
        }
    }

    fn execute_merge(&mut self, cx: &mut Context<Self>) {
        if self.is_merging {
            return;
        }
        if self.segments.is_empty() {
            self.backend.notify_warn(loc_text(
                "请先添加至少 1 个固件文件 (.bin / .hex)",
                "請先添加至少 1 個韌體檔案 (.bin / .hex)",
                "Please add at least 1 firmware segment (.bin / .hex)",
            ));
            return;
        }
        let overlaps = detect_segment_overlaps(&self.segments);
        if !overlaps.is_empty() {
            let msg = format!(
                "{}: {}",
                loc_text(
                    "检测到固件地址区间冲突，请先调整 BIN 基址",
                    "檢測到韌體位址區間衝突，請先調整 BIN 基址",
                    "Address overlap detected, adjust BIN base addresses first"
                ),
                overlaps.join(" | ")
            );
            self.status_log = format!("[ERR] {}", msg);
            self.backend.notify_error(msg);
            cx.notify();
            return;
        }

        self.is_merging = true;
        cx.notify();

        let segs = self.segments.clone();
        let pad = self.pad_byte;
        let backend = self.backend.clone();
        let has_hex = segs.iter().any(|s| s.is_hex);

        cx.spawn(async move |view, cx| {
            let result: Result<String, String> = crate::file_dialog::spawn_sta_blocking(
                cx,
                move || {
                    let save_p = rfd::FileDialog::new()
                        .add_filter(
                            if has_hex {
                                "Intel HEX / Binary"
                            } else {
                                "Merged Binary / HEX"
                            },
                            if has_hex {
                                &["hex", "bin"]
                            } else {
                                &["bin", "hex"]
                            },
                        )
                        .set_file_name(if has_hex {
                            "merged_firmware.hex"
                        } else {
                            "merged_firmware.bin"
                        })
                        .save_file()
                        .ok_or_else(|| "CANCELLED".to_string())?;
                    let out_str = save_p.display().to_string();
                    let want_hex = is_hex_firmware_path(&out_str);

                    let files_json: Vec<serde_json::Value> = segs
                        .iter()
                        .map(|s| {
                            json!({
                                "file_path": s.path,
                                "file_type": if s.is_hex { "hex" } else { "bin" },
                                "offset": if s.is_hex { 0 } else { s.base_addr }
                            })
                        })
                        .collect();
                    let method = if want_hex {
                        "merge_hex_files"
                    } else {
                        "merge_bin_files"
                    };
                    let out = hil_runtime::image::dispatch(
                        method,
                        &json!({
                            "files": files_json,
                            "output_path": out_str,
                            "output_format": if want_hex { "hex" } else { "bin" },
                            "pad_byte": pad,
                            "overlap_strategy": "error"
                        }),
                    )?;
                    let data_bytes = out["data_bytes"].as_u64().unwrap_or(0);
                    let file_size = out["file_size"].as_u64().unwrap_or(0);
                    let min_addr = out["min_addr"].as_str().unwrap_or("0x00000000");
                    let max_addr = out["max_addr"].as_str().unwrap_or("0x00000000");
                    Ok(format!(
                        "已合并 {} 个分区 ({}..{}, 有效数据 {} B, 输出文件 {} B, 填充 0x{:02X}) → {}",
                        segs.len(),
                        min_addr,
                        max_addr,
                        data_bytes,
                        file_size,
                        pad,
                        save_p.display()
                    ))
                },
            )
            .await
            .unwrap_or_else(|| Err("无法启动独立 STA 文件保存对话框线程".into()));

            let _ = view.update(cx, |v, cx| {
                v.is_merging = false;
                match result {
                    Ok(msg) => {
                        v.status_log = msg;
                        backend.notify_success(loc_text(
                            "多段固件合并导出成功！",
                            "多段韌體合併匯出成功！",
                            "Multi-segment firmware merged successfully!",
                        ));
                    }
                    Err(e) if e != "CANCELLED" => {
                        v.status_log = format!("[ERR] {}", e);
                        backend.notify_error(e);
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_add_segments_check_overlap_and_merge(
        &mut self,
        seg1_path: &std::path::Path,
        seg2_path: &std::path::Path,
        out_bin: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(usize, Vec<String>, usize), String> {
        let s1 = MergeSegment::new_bin(
            "boot.bin".into(),
            seg1_path.display().to_string(),
            0x0200_0000,
            std::fs::metadata(seg1_path).map_err(|e| e.to_string())?.len() as usize,
        );
        // Deliberately overlap seg2 inside seg1 first to verify overlap detection!
        let s2_overlap = MergeSegment::new_bin(
            "app.bin".into(),
            seg2_path.display().to_string(),
            0x0200_0004,
            std::fs::metadata(seg2_path).map_err(|e| e.to_string())?.len() as usize,
        );
        self.segments = vec![s1, s2_overlap];
        self.selected_seg_idx = 1;
        self.sync_selected_addr_input(window, cx);
        let overlaps = detect_segment_overlaps(&self.segments);

        // Resolve overlap by moving seg2 to 0x0200_0100 (leaving 0xFF gap)
        self.segments[1].set_bin_base_addr(0x0200_0100);
        self.sync_selected_addr_input(window, cx);
        assert!(detect_segment_overlaps(&self.segments).is_empty());
        let blocks = build_proportional_memory_blocks(&self.segments);

        let files_json: Vec<serde_json::Value> = self
            .segments
            .iter()
            .map(|s| json!({ "file_path": s.path, "file_type": "bin", "offset": s.base_addr }))
            .collect();
        let out = hil_runtime::image::dispatch(
            "merge_bin_files",
            &json!({
                "files": files_json,
                "output_path": out_bin.display().to_string(),
                "output_format": "bin",
                "pad_byte": self.pad_byte,
                "overlap_strategy": "error"
            }),
        )?;
        let merged_size = out["file_size"].as_u64().unwrap_or(0) as usize;
        self.status_log = format!("Merged {} B across {} blocks", merged_size, blocks.len());
        cx.notify();
        Ok((blocks.len(), overlaps, merged_size))
    }
}

impl Render for FirmwareMergerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let accent: Hsla = sem.success;

        let clamped_sel = self
            .selected_seg_idx
            .min(self.segments.len().saturating_sub(1));
        let selected_seg = self.segments.get(clamped_sel);
        let sel_is_hex = selected_seg.map(|s| s.is_hex).unwrap_or(false);
        let overlaps = detect_segment_overlaps(&self.segments);
        let mem_blocks = build_proportional_memory_blocks(&self.segments);
        let palette: [Hsla; 5] = [sem.success, sem.info, sem.warning, sem.purple, sem.pink];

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
                                        Icon::new(IconName::FolderOpen).small().text_color(accent),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "多段固件合并器 (BIN / Intel HEX)",
                                        "多段韌體合併器 (BIN / Intel HEX)",
                                        "Multi-Segment Firmware Merger (BIN / Intel HEX)",
                                    )))
                                    .child(
                                        div()
                                            .text_size(rem_px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .child(loc_text(
                                                "支持 Bootloader + Platform + App 多分区地址对齐拼接、空洞填充与稀疏 HEX 冲突检测",
                                                "支援 Bootloader + Platform + App 多分區位址對齊拼接、空洞填充與稀疏 HEX 衝突檢測",
                                                "Bootloader + Platform + App multi-partition merge, gap padding & sparse HEX overlap check",
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("mg-pad")
                                    .small()
                                    .label(format!(
                                        "{}: 0x{:02X}",
                                        loc_text("填充字节", "填充位元組", "Pad Byte"),
                                        self.pad_byte
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pad_byte =
                                            if this.pad_byte == 0xFF { 0x00 } else { 0xFF };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("mg-add")
                                    .small()
                                    .label(loc_text(
                                        "+ 添加分区 (.bin/.hex)",
                                        "+ 添加分區 (.bin/.hex)",
                                        "+ Add Segment (.bin/.hex)",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next_base = this
                                            .segments
                                            .iter()
                                            .map(|s| s.max_end())
                                            .max()
                                            .map(|end_addr| {
                                                let aligned =
                                                    end_addr.saturating_add(0x0FFF) & !0x0FFF;
                                                aligned.min(0xFFFF_F000) as u32
                                            })
                                            .unwrap_or_else(|| {
                                                this.backend.workspace.default_flash_base()
                                            });
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let loaded = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Firmware",
                                                            &["bin", "hex", "ihex"],
                                                        )
                                                        .pick_file()?;
                                                    let name = p
                                                        .file_name()
                                                        .and_then(|s| s.to_str())
                                                        .unwrap_or("segment.bin")
                                                        .to_string();
                                                    let path = p.display().to_string();
                                                    if is_hex_firmware_path(&path) {
                                                        let res = hil_runtime::image::dispatch(
                                                            "inspect_firmware_file",
                                                            &json!({ "file_path": path }),
                                                        );
                                                        Some(res.map(|info| {
                                                            let min_a = info["raw_min_addr"]
                                                                .as_u64()
                                                                .unwrap_or(0)
                                                                as u32;
                                                            let max_a = info["raw_max_addr"]
                                                                .as_u64()
                                                                .unwrap_or(min_a as u64);
                                                            let dsz = info["data_size"]
                                                                .as_u64()
                                                                .unwrap_or(0)
                                                                as usize;
                                                            let sub_ranges: Vec<(u64, u64)> = info
                                                                ["segments"]
                                                                .as_array()
                                                                .map(|arr| {
                                                                    arr.iter()
                                                                        .filter_map(|seg| {
                                                                            let s = seg
                                                                                ["raw_start"]
                                                                                .as_u64()?;
                                                                            let e = seg["raw_end"]
                                                                                .as_u64()?;
                                                                            (e > s)
                                                                                .then_some((s, e))
                                                                        })
                                                                        .collect()
                                                                })
                                                                .unwrap_or_default();
                                                            let span_bytes = if dsz == 0 {
                                                                0
                                                            } else {
                                                                max_a
                                                                    .saturating_add(1)
                                                                    .saturating_sub(min_a as u64)
                                                                    as usize
                                                            };
                                                            MergeSegment {
                                                                name,
                                                                path,
                                                                is_hex: true,
                                                                base_addr: min_a,
                                                                data_bytes: dsz,
                                                                span_bytes,
                                                                sub_ranges,
                                                            }
                                                        }))
                                                    } else {
                                                        let res = std::fs::metadata(&p)
                                                            .map(|m| {
                                                                MergeSegment::new_bin(
                                                                    name,
                                                                    path,
                                                                    next_base,
                                                                    m.len() as usize,
                                                                )
                                                            })
                                                            .map_err(|e| {
                                                                format!(
                                                                    "读取 BIN 文件信息失败: {}",
                                                                    e
                                                                )
                                                            });
                                                        Some(res)
                                                    }
                                                },
                                            )
                                            .await;
                                            if let Some(seg_res) = loaded {
                                                let _ = view.update(cx, |v, cx| {
                                                    match seg_res {
                                                        Ok(seg) => {
                                                            v.status_log = format!(
                                                                "已加载分区 `{}` ({} @ 0x{:08X}..0x{:08X}, 有效数据 {} B)",
                                                                seg.name,
                                                                if seg.is_hex { "HEX" } else { "BIN" },
                                                                seg.min_start(),
                                                                seg.max_end(),
                                                                seg.data_bytes
                                                            );
                                                            v.segments.push(seg);
                                                            v.selected_seg_idx =
                                                                v.segments.len().saturating_sub(1);
                                                        }
                                                        Err(e) => {
                                                            v.status_log = format!("[ERR] {}", e);
                                                            backend.notify_error(e);
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("mg-run")
                                    .small()
                                    .primary()
                                    .disabled(self.is_merging || self.segments.is_empty())
                                    .label(if self.is_merging {
                                        loc_text("正在合并...", "正在合併...", "Merging...")
                                    } else {
                                        loc_text("合并并导出", "合併並匯出", "Merge & Export")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.execute_merge(cx))),
                            ),
                    ),
            )
            // Direct hex address input bar + Live Proportional Visual Memory Map / Overlap Bar
            .child(
                v_flex()
                    .p_2p5()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if let Some(s) = selected_seg {
                                        format!(
                                            "{} #{} ({}):",
                                            loc_text("当前选中", "目前選中", "Selected"),
                                            clamped_sel + 1,
                                            s.name
                                        )
                                    } else {
                                        loc_text(
                                            "添加 BIN 分区后可修改基址:",
                                            "添加 BIN 分區後可修改基址:",
                                            "Add a BIN segment to edit base address:",
                                        )
                                        .to_string()
                                    }),
                            )
                            .child(
                                div()
                                    .w(rem_px(220.0))
                                    .child(Input::new(&self.addr_input).xsmall().disabled(sel_is_hex)),
                            )
                            .child(
                                Button::new("mg-apply-addr")
                                    .xsmall()
                                    .primary()
                                    .disabled(sel_is_hex || self.segments.is_empty())
                                    .label(loc_text(
                                        "应用十六进制基址",
                                        "套用十六進位基址",
                                        "Apply Hex Base",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let idx = this
                                            .selected_seg_idx
                                            .min(this.segments.len().saturating_sub(1));
                                        let Some(seg_check) = this.segments.get(idx) else {
                                            this.backend.notify_warn(loc_text(
                                                "请先添加并选择一个 BIN 分区",
                                                "請先添加並選擇一個 BIN 分區",
                                                "Add and select a BIN segment first",
                                            ));
                                            return;
                                        };
                                        if seg_check.is_hex {
                                            this.backend.notify_warn(loc_text(
                                                "Intel HEX 文件包含内置绝对地址记录，基址只读锁定",
                                                "Intel HEX 檔案包含內置絕對位址記錄，基址唯讀鎖定",
                                                "Intel HEX uses embedded absolute addresses (read-only)",
                                            ));
                                            return;
                                        }
                                        let raw =
                                            this.addr_input.read(cx).value().trim().replace('_', "");
                                        let clean = raw
                                            .strip_prefix("0x")
                                            .or_else(|| raw.strip_prefix("0X"))
                                            .unwrap_or(&raw);
                                        let Ok(addr) = u32::from_str_radix(clean, 16) else {
                                            this.backend.notify_error(format!(
                                                "{}: {}",
                                                loc_text(
                                                    "无效十六进制地址",
                                                    "無效十六進位位址",
                                                    "Invalid hex address"
                                                ),
                                                raw
                                            ));
                                            return;
                                        };
                                        if let Some(s) = this.segments.get_mut(idx) {
                                            s.set_bin_base_addr(addr);
                                            this.status_log = format!(
                                                "已更新 BIN 分区 `{}` 基址 → 0x{:08X}",
                                                s.name, addr
                                            );
                                            cx.notify();
                                        }
                                    })),
                            )
                            .when(sel_is_hex, |row| {
                                row.child(Tag::warning().xsmall().child(loc_text(
                                    "HEX 内置绝对地址 (只读)",
                                    "HEX 內置絕對位址 (唯讀)",
                                    "HEX Embedded Address (Read-Only)",
                                )))
                            }),
                    )
                    .when(!mem_blocks.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .w_full()
                                        .h(rem_px(20.0))
                                        .gap_0p5()
                                        .children(mem_blocks.iter().map(|blk| {
                                            if let Some(orig_idx) = blk.seg_idx {
                                                let c = palette[orig_idx % palette.len()];
                                                div()
                                                    .w(relative(blk.width_share))
                                                    .min_w_0()
                                                    .h_full()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(c.opacity(0.22))
                                                    .border_1()
                                                    .border_color(c)
                                                    .flex()
                                                    .items_center()
                                                    .text_size(rem_px(9.5))
                                                    .font_family(theme.mono_font_family.clone())
                                                    .truncate()
                                                    .child(format!(
                                                        "#{} 0x{:08X}..0x{:08X}",
                                                        orig_idx + 1,
                                                        blk.start,
                                                        blk.end
                                                    ))
                                            } else {
                                                let gap_kb =
                                                    blk.end.saturating_sub(blk.start) as f64 / 1024.0;
                                                div()
                                                    .w(relative(blk.width_share))
                                                    .min_w_0()
                                                    .h_full()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(theme.background.opacity(0.55))
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .flex()
                                                    .items_center()
                                                    .text_size(rem_px(9.0))
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.muted_foreground)
                                                    .truncate()
                                                    .child(format!("GAP {:.1}K", gap_kb))
                                            }
                                        })),
                                )
                                .when(!overlaps.is_empty(), |box_el| {
                                    box_el.child(Tag::danger().xsmall().child(format!(
                                        "⚠ {}: {}",
                                        loc_text(
                                            "检测到地址重叠",
                                            "檢測到位址重疊",
                                            "Address Overlap"
                                        ),
                                        overlaps.join(" | ")
                                    )))
                                }),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("mg-segments-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .when(self.segments.is_empty(), |this| {
                        this.child(
                            div()
                                .p_6()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(loc_text(
                                    "尚未添加固件分区。点击右上角「+ 添加分区 (.bin/.hex)」开始配置。",
                                    "尚未添加韌體分區。點擊右上角「+ 添加分區 (.bin/.hex)」開始設定。",
                                    "No firmware segments added yet. Click '+ Add Segment (.bin/.hex)' above.",
                                )),
                        )
                    })
                    .children(self.segments.iter().enumerate().map(|(idx, seg)| {
                        let is_sel = idx == clamped_sel;
                        let is_hex = seg.is_hex;
                        let min_s = seg.min_start();
                        let max_e = seg.max_end();
                        let sub_count = seg.sub_ranges.len();
                        h_flex()
                            .id(("mg-seg-row", idx))
                            .p_2p5()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .rounded_lg()
                            .cursor_pointer()
                            .bg(if is_sel {
                                accent.opacity(0.08)
                            } else {
                                theme.background
                            })
                            .border_1()
                            .border_color(if is_sel { accent } else { theme.border })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected_seg_idx = idx;
                                this.sync_selected_addr_input(window, cx);
                                cx.notify();
                            }))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_bold()
                                                    .truncate()
                                                    .child(format!("#{} · {}", idx + 1, seg.name)),
                                            )
                                            .child(if is_hex {
                                                Tag::warning().xsmall().child(format!(
                                                    "HEX ({} {})",
                                                    sub_count.max(1),
                                                    loc_text("段", "段", "segs")
                                                ))
                                            } else {
                                                Tag::secondary().xsmall().child("BIN")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(10.5))
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(format!(
                                                "{} ({}: {:.1} KB, {}: 0x{:08X}..0x{:08X})",
                                                seg.path,
                                                loc_text("有效数据", "有效資料", "Data"),
                                                seg.data_bytes as f64 / 1024.0,
                                                loc_text("范围", "範圍", "Range"),
                                                min_s,
                                                max_e
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        Tag::info()
                                            .xsmall()
                                            .child(format!("@ 0x{:08X}", seg.base_addr)),
                                    )
                                    .when(!is_hex, |btns| {
                                        btns.child(
                                            Button::new(("mg-m64", idx))
                                                .xsmall()
                                                .ghost()
                                                .label("-64K")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    if let Some(s) = this.segments.get_mut(idx) {
                                                        s.set_bin_base_addr(
                                                            s.base_addr.saturating_sub(0x10000),
                                                        );
                                                    }
                                                    if this.selected_seg_idx == idx {
                                                        this.sync_selected_addr_input(window, cx);
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new(("mg-m4", idx))
                                                .xsmall()
                                                .ghost()
                                                .label("-4K")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    if let Some(s) = this.segments.get_mut(idx) {
                                                        s.set_bin_base_addr(
                                                            s.base_addr.saturating_sub(0x1000),
                                                        );
                                                    }
                                                    if this.selected_seg_idx == idx {
                                                        this.sync_selected_addr_input(window, cx);
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new(("mg-p4", idx))
                                                .xsmall()
                                                .ghost()
                                                .label("+4K")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    if let Some(s) = this.segments.get_mut(idx) {
                                                        s.set_bin_base_addr(
                                                            s.base_addr
                                                                .saturating_add(0x1000)
                                                                .min(0xFFFF_F000),
                                                        );
                                                    }
                                                    if this.selected_seg_idx == idx {
                                                        this.sync_selected_addr_input(window, cx);
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new(("mg-p64", idx))
                                                .xsmall()
                                                .ghost()
                                                .label("+64K")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    if let Some(s) = this.segments.get_mut(idx) {
                                                        s.set_bin_base_addr(
                                                            s.base_addr
                                                                .saturating_add(0x10000)
                                                                .min(0xFFFF_F000),
                                                        );
                                                    }
                                                    if this.selected_seg_idx == idx {
                                                        this.sync_selected_addr_input(window, cx);
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when(is_hex, |btns| {
                                        btns.child(Tag::secondary().xsmall().child(loc_text(
                                            "内置基址只读",
                                            "內置基址唯讀",
                                            "Embedded Addr",
                                        )))
                                    })
                                    .child(
                                        Button::new(("mg-del", idx))
                                            .xsmall()
                                            .danger()
                                            .label(loc_text("移除", "移除", "Remove"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if idx < this.segments.len() {
                                                    this.segments.remove(idx);
                                                    this.selected_seg_idx = this
                                                        .selected_seg_idx
                                                        .min(this.segments.len().saturating_sub(1));
                                                    this.sync_selected_addr_input(window, cx);
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                    })),
            )
            .child(
                div()
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(self.status_log.clone()),
            )
    }
}
