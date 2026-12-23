use super::common::{section_header, workspace_context_tags};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, px, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{DesktopBackend, ParsedElfArtifact};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

const SAMPLE_COUNTS: [u32; 4] = [200, 500, 1000, 2000];

/// Parse a PC sample value returned by PyOCD / MCP JSON.
/// Fixes unprefixed 8-digit hex strings like `"08001234"` being misparsed as decimal `80,012,34`.
pub fn parse_pc_sample_value(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    let all_hex = s.chars().all(|c| c.is_ascii_hexdigit());
    let has_alpha_hex = s.chars().any(|c| matches!(c, 'a'..='f' | 'A'..='F'));
    if all_hex && (has_alpha_hex || s.len() == 8) {
        u64::from_str_radix(s, 16).ok()
    } else {
        s.parse::<u64>()
            .ok()
            .or_else(|| u64::from_str_radix(s, 16).ok())
    }
}

#[derive(Debug, Clone)]
pub struct HotspotRow {
    pub symbol: String,
    pub start_addr: Option<u64>,
    pub percentage: f32,
    pub hits: u32,
}

pub struct McuProfilerView {
    backend: DesktopBackend,
    elf_artifact: Option<Arc<ParsedElfArtifact>>,
    sample_count_idx: usize,
    sample_count_select: Entity<SelectState<Vec<String>>>,
    sampling: bool,
    hotspots: Vec<HotspotRow>,
    total_samples: u32,
    status_note: String,
    _subscriptions: Vec<Subscription>,
}

impl McuProfilerView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let elf_artifact = backend.workspace.current_elf();
        let status_note = if let Some(ref art) = elf_artifact {
            let fname = art
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("firmware.elf");
            format!(
                "已复用工作区 ELF `{}`（共 {} 个完整函数区间，无 2000 截断）。点击右侧按钮执行真实 SWD DWT_PCSR 采样。",
                fname,
                art.functions.len()
            )
        } else {
            "尚未采集数据。加载或复用工作区 ELF 符号表并连接 SWD 探针后，点击「采集 PC 分布」获取真实 DWT_PCSR 热点统计（注：代表 PC 采样分布，非函数精确耗时）。".into()
        };
        let cnt_items: Vec<String> = SAMPLE_COUNTS.iter().map(|n| format!("{} 样本", n)).collect();
        let sample_count_select = cx.new(|cx| {
            SelectState::new(cnt_items, Some(IndexPath::default().row(1)), window, cx)
        });
        let cnt_sub = cx.subscribe_in(
            &sample_count_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = SAMPLE_COUNTS
                        .iter()
                        .position(|n| format!("{} 样本", n) == chosen.as_str())
                    {
                        this.sample_count_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        Self {
            backend,
            elf_artifact,
            sample_count_idx: 1,
            sample_count_select,
            sampling: false,
            hotspots: Vec::new(),
            total_samples: 0,
            status_note,
            _subscriptions: vec![cnt_sub],
        }
    }

    fn ensure_latest_workspace_elf(&mut self) -> Option<Arc<ParsedElfArtifact>> {
        if let Some(art) = self.backend.workspace.current_elf() {
            self.elf_artifact = Some(Arc::clone(&art));
            Some(art)
        } else {
            self.elf_artifact.clone()
        }
    }

    fn pick_elf(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let picked = crate::file_dialog::run_sta_file_dialog(cx, move || {
                rfd::FileDialog::new()
                    .add_filter("ELF / AXF", &["elf", "axf"])
                    .pick_file()
            })
            .await;
            let Some(path) = picked else {
                return;
            };
            let ws = Arc::clone(&backend.workspace);
            let loaded = cx
                .background_executor()
                .spawn(async move { ws.load_or_get_elf(&path) })
                .await;
            let _ = view.update(cx, |v, cx| {
                match loaded {
                    Ok(art) => {
                        let name = art
                            .path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("app.elf")
                            .to_string();
                        let fn_cnt = art.functions.len();
                        v.elf_artifact = Some(art);
                        v.status_note = format!(
                            "已解析并缓存 {} 共 {} 个函数符号（二分查找无截断）。",
                            name, fn_cnt
                        );
                        v.backend
                            .notify_success(format!("已加载 {} ({} 个函数符号)", name, fn_cnt));
                    }
                    Err(e) => {
                        v.backend
                            .notify_error(format!("解析 ELF 函数符号表失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_pc_sample_batch(&mut self, cx: &mut Context<Self>) {
        if self.sampling {
            return;
        }
        let sample_n = SAMPLE_COUNTS[self.sample_count_idx % SAMPLE_COUNTS.len()];
        let elf_opt = self.ensure_latest_workspace_elf();
        self.sampling = true;
        self.status_note = format!(
            "正在通过独占 SWD 保护采集 {} 次运行态 DWT_PCSR (0xE000101C) PC 样本...",
            sample_n
        );
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut args = json!({
                        "count": sample_n,
                        "frequency": (backend.workspace.swd_clock_khz() as u64) * 1000,
                    });
                    if let Some(pid) = backend.workspace.selected_probe_id() {
                        args["probe_id"] = json!(pid);
                    }
                    Arc::clone(&backend.debug_probe).call_daemon_swd_tool(
                        "MCU PC 采样剖析中",
                        "sample_pc_trace",
                        args,
                    )
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                v.sampling = false;
                match res {
                    Ok(val) => {
                        let mut counts: HashMap<(String, Option<u64>), u32> = HashMap::new();
                        let mut total = 0u32;
                        let payload = val.get("result").unwrap_or(&val);
                        if let Some(arr) = payload
                            .get("pc_samples")
                            .or_else(|| payload.get("samples"))
                            .and_then(|x| x.as_array())
                        {
                            for item in arr {
                                let addr_opt = item
                                    .get("pc")
                                    .and_then(parse_pc_sample_value)
                                    .or_else(|| parse_pc_sample_value(item));
                                if let Some(pc) = addr_opt {
                                    total += 1;
                                    let clean_pc = pc & !1u64;
                                    let key = if let Some(f) =
                                        elf_opt.as_ref().and_then(|art| art.lookup_function(clean_pc))
                                    {
                                        (f.name.clone(), Some(f.start))
                                    } else {
                                        (format!("0x{:08X}", clean_pc), Some(clean_pc))
                                    };
                                    *counts.entry(key).or_insert(0) += 1;
                                }
                            }
                        }
                        if total == 0 {
                            v.hotspots.clear();
                            v.total_samples = 0;
                            v.status_note =
                                format!("采样返回 0 个有效 PC 点（原始响应: {}）", val);
                        } else {
                            let mut rows: Vec<HotspotRow> = counts
                                .into_iter()
                                .map(|((symbol, start_addr), hits)| HotspotRow {
                                    symbol,
                                    start_addr,
                                    percentage: (hits as f32 / total as f32) * 100.0,
                                    hits,
                                })
                                .collect();
                            rows.sort_by(|a, b| b.hits.cmp(&a.hits));
                            rows.truncate(100);
                            v.hotspots = rows;
                            v.total_samples = total;
                            v.status_note = format!(
                                "已完成 {} 次运行态 DWT_PCSR 采样，命中 {} 个热点符号（代表 PC 驻留分布统计）。",
                                total,
                                v.hotspots.len()
                            );
                            v.backend
                                .notify_success(format!("完成 {} 次真实 PC 分布采样", total));
                        }
                    }
                    Err(e) => {
                        v.status_note = format!("PC 采样失败: {}", e);
                        v.backend.notify_error(format!("PC 采样失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn format_markdown_report(&self) -> String {
        let elf_label = self
            .elf_artifact
            .as_ref()
            .map(|a| a.path.display().to_string())
            .unwrap_or_else(|| "未关联 ELF (纯地址)".into());
        let mut md = format!(
            "# MCU DWT_PCSR PC 采样热点报告\n\n- **总有效样本**: {}\n- **关联 ELF**: `{}`\n- **目标芯片**: `{}`\n\n| 排名 | 函数 / 地址 | 入口地址 | 命中样本 | 占比 (%) |\n|---:|---|---|---:|---:|\n",
            self.total_samples,
            elf_label,
            self.backend.workspace.target_mcu()
        );
        for (i, row) in self.hotspots.iter().enumerate() {
            let addr_s = row
                .start_addr
                .map(|a| format!("0x{:08X}", a))
                .unwrap_or_else(|| "--".into());
            md.push_str(&format!(
                "| {} | `{}` | `{}` | {} | {:.2}% |\n",
                i + 1,
                row.symbol,
                addr_s,
                row.hits,
                row.percentage
            ));
        }
        md
    }

    fn format_csv_report(&self) -> String {
        let mut csv = String::from("rank,symbol,entry_address,samples,percentage\n");
        for (i, row) in self.hotspots.iter().enumerate() {
            let addr_s = row
                .start_addr
                .map(|a| format!("0x{:08X}", a))
                .unwrap_or_default();
            let escaped = row.symbol.replace('"', "\"\"");
            csv.push_str(&format!(
                "{},\"{}\",{},{},{:.2}\n",
                i + 1,
                escaped,
                addr_s,
                row.hits,
                row.percentage
            ));
        }
        csv
    }

    fn export_report(&mut self, cx: &mut Context<Self>) {
        if self.hotspots.is_empty() {
            self.backend.notify_warn("当前尚无采样热点可导出");
            return;
        }
        let md = self.format_markdown_report();
        let csv = self.format_csv_report();
        let backend = self.backend.clone();
        cx.spawn(async move |_view, cx| {
            let res = crate::file_dialog::spawn_sta_blocking(cx, move || {
                let picked = rfd::FileDialog::new()
                    .set_file_name("mcu_pc_hotspots.md")
                    .add_filter("Markdown 报告 (.md)", &["md"])
                    .add_filter("CSV 表格 (.csv)", &["csv"])
                    .save_file();
                let Some(path) = picked else {
                    return Ok(None);
                };
                let is_csv = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("csv"))
                    .unwrap_or(false);
                let body = if is_csv { csv } else { md };
                fs::write(&path, body.as_bytes()).map_err(|e| format!("写入报告失败: {}", e))?;
                Ok::<Option<String>, String>(Some(path.display().to_string()))
            })
            .await
            .unwrap_or(Ok(None));
            match res {
                Ok(Some(p)) => backend.notify_success(format!("热点报告已导出: {}", p)),
                Ok(None) => {}
                Err(e) => backend.notify_error(e),
            }
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_ingest_hotspots_and_format_reports(&mut self, cx: &mut Context<Self>) -> (String, String) {
        assert_eq!(parse_pc_sample_value(&json!("02001234")), Some(0x0200_1234));
        assert_eq!(parse_pc_sample_value(&json!("0x20004000")), Some(0x2000_4000));
        self.total_samples = 200;
        self.hotspots = vec![
            HotspotRow {
                symbol: "ble_ll_isr".into(),
                start_addr: Some(0x0200_1200),
                percentage: 62.5,
                hits: 125,
            },
            HotspotRow {
                symbol: "adc_dma_process".into(),
                start_addr: Some(0x0200_2400),
                percentage: 37.5,
                hits: 75,
            },
        ];
        self.status_note = "PC hotspot batch completed (200 samples)".into();
        let md = self.format_markdown_report();
        let csv = self.format_csv_report();
        cx.notify();
        (md, csv)
    }
}

impl Render for McuProfilerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let amber: Hsla = sem.warning;
        let _sample_n = SAMPLE_COUNTS[self.sample_count_idx % SAMPLE_COUNTS.len()];
        let active_elf = self
            .elf_artifact
            .clone()
            .or_else(|| self.backend.workspace.current_elf());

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
                    .child(section_header(
                        IconName::Map,
                        amber,
                        "MCU PC 采样热点剖析",
                        "独占 SWD DWT_PCSR 采样 · 全量 ELF 二分符号定位 · Markdown/CSV 热点导出",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(workspace_context_tags(&self.backend)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(if let Some(ref art) = active_elf {
                        let fname = art
                            .path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("firmware.elf");
                        Tag::success()
                            .xsmall()
                            .child(format!("{} ({} funcs)", fname, art.functions.len()))
                    } else {
                        Tag::warning().xsmall().child("未加载 ELF (按地址聚合)")
                    })
                    .child(
                        Button::new("prof-elf")
                            .xsmall()
                            .label("加载 ELF 符号表")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_elf(cx))),
                    )
                    .child(
                        div()
                            .w(rem_px(96.))
                            .child(Select::new(&self.sample_count_select).xsmall()),
                    )
                    .child(
                        Button::new("prof-copy")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .disabled(self.hotspots.is_empty())
                            .label("复制报告")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.format_markdown_report(),
                                ));
                                this.backend.notify_success("已复制 Markdown 热点报告");
                            })),
                    )
                    .child(
                        Button::new("prof-export")
                            .xsmall()
                            .icon(IconName::ArrowDown)
                            .disabled(self.hotspots.is_empty())
                            .label("导出 MD/CSV")
                            .on_click(cx.listener(|this, _, _, cx| this.export_report(cx))),
                    )
                    .child(
                        Button::new("prof-run")
                            .small()
                            .primary()
                            .disabled(self.sampling)
                            .label(if self.sampling {
                                "采集中..."
                            } else {
                                "采集 PC 分布"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.run_pc_sample_batch(cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("prof-hotspots-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.status_note.clone()),
                    )
                    .children(self.hotspots.iter().enumerate().map(|(idx, row)| {
                        let addr_lbl = row
                            .start_addr
                            .map(|a| format!(" @ 0x{:08X}", a))
                            .unwrap_or_default();
                        v_flex()
                            .p_2()
                            .gap_1p5()
                            .rounded_lg()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .text_size(rem_px(11.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("#{}", idx + 1)),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .font_semibold()
                                                    .child(format!("{}{}", row.symbol, addr_lbl)),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_3()
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("{} samples", row.hits)),
                                            )
                                            .child(
                                                div()
                                                    .font_bold()
                                                    .text_color(amber)
                                                    .child(format!("{:.1}%", row.percentage)),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui::relative((row.percentage / 100.0).clamp(0.0, 1.0)))
                                            .bg(amber),
                                    ),
                            )
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprefixed_8_digit_hex_pc_is_not_misparsed_as_decimal() {
        assert_eq!(parse_pc_sample_value(&json!("08001234")), Some(0x0800_1234));
        assert_eq!(parse_pc_sample_value(&json!("020045a1")), Some(0x0200_45A1));
        assert_eq!(parse_pc_sample_value(&json!("0x08004000")), Some(0x0800_4000));
        assert_eq!(parse_pc_sample_value(&json!(0x0800_2000u64)), Some(0x0800_2000));
    }
}
