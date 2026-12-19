use crate::i18n::loc_text;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Hsla};
use gpui_component::{h_flex, tag::Tag, v_flex, Icon, IconName, Sizable as _, StyledExt as _};
use hil_desktop_core::DesktopBackend;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn parse_hex_u32_strict(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim().replace('_', "");
    if trimmed.is_empty() {
        return Err("地址或十六进制值不能为空".into());
    }
    let clean = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(&trimmed);
    u32::from_str_radix(clean, 16).map_err(|_| format!("非法 32 位十六进制值: `{}`", raw))
}

pub fn translate_swd_title(s: &'static str) -> &'static str {
    match s {
        "SVD 外设寄存器检视器" => loc_text(
            "SVD 外设寄存器检视器",
            "SVD 周邊暫存器檢視器",
            "SVD Peripheral Register Inspector",
        ),
        "RTOS 任务与栈水位追踪器" => loc_text(
            "RTOS 任务与栈水位追踪器",
            "RTOS 任務與堆疊水位追蹤器",
            "RTOS Task & Stack Watermark Tracer",
        ),
        "LCD 显存实时镜像" | "LCD Framebuffer 实时镜像" => loc_text(
            "LCD Framebuffer 实时镜像",
            "LCD 顯存即時鏡像",
            "LCD Framebuffer Screen Mirror",
        ),
        "Cortex-M HardFault 崩溃溯源诊断" | "ARM Cortex-M HardFault 智能现场诊断" => loc_text(
            "ARM Cortex-M HardFault 智能现场诊断",
            "ARM Cortex-M HardFault 崩潰溯源診斷",
            "ARM Cortex-M HardFault Root-Cause Analyzer",
        ),
        "SWD 实时内存检视器 (Hex / ASCII)" | "内存实时检视 · 写回 · Snapshot Diff" => loc_text(
            "内存实时检视 · 写回 · Snapshot Diff",
            "記憶體即時檢視 · 寫回 · Snapshot Diff",
            "Live SWD Memory Inspector & Diff",
        ),
        "MCU PC 采样热点剖析器" | "MCU PC 采样热点剖析" => loc_text(
            "MCU PC 采样热点剖析",
            "MCU PC 採樣熱點剖析",
            "MCU PC Sampling Distribution Profiler",
        ),
        other => other,
    }
}

pub fn section_header(
    icon: IconName,
    accent: Hsla,
    title: &'static str,
    subtitle: &'static str,
    card_bg: Hsla,
    border: Hsla,
    muted: Hsla,
) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_2p5()
        .items_center()
        .child(
            div()
                .w(rem_px(32.))
                .h(rem_px(32.))
                .flex_shrink_0()
                .rounded_lg()
                .bg(accent.opacity(0.14))
                .border_1()
                .border_color(accent.opacity(0.35))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).small().text_color(accent)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_0p5()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_sm()
                        .font_bold()
                        .child(translate_swd_title(title)),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(rem_px(11.))
                        .text_color(muted)
                        .child(subtitle),
                ),
        )
        .bg(card_bg)
        .border_color(border)
}

pub fn workspace_context_tags(backend: &DesktopBackend) -> impl IntoElement {
    let snap = backend.workspace.snapshot();
    let elf_name = snap
        .elf_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(|n| format!("ELF: {}", n));
    h_flex()
        .gap_1()
        .items_center()
        .child(Tag::secondary().xsmall().child(format!(
            "{} · {} kHz",
            snap.target_mcu, snap.swd_clock_khz
        )))
        .when_some(elf_name, |el, lbl| el.child(Tag::success().xsmall().child(lbl)))
}
