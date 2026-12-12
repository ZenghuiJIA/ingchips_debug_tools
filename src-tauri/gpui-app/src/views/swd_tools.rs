use crate::i18n::loc_text;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, ClipboardItem, Context, Entity,
    Hsla, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::parse_hex_bytes,
    decode_cortex_m_exception_frame,
    event_bus::{WaveformPoint, WaveformPointsEvent},
    parse_elf_watch_variables, resolve_elf_address, search_bytes_in_memory, AppConfig,
    BackendEvent, CortexMExceptionFrame, DesktopBackend, ElfSymbolInfo, PersistedWatchVar,
    WatchVarType,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn translate_swd_title(s: &'static str) -> &'static str {
    match s {
        "SVD 外设寄存器检视器" => loc_text("SVD 外设寄存器检视器", "SVD 周邊暫存器檢視器", "SVD Peripheral Register Inspector"),
        "RTOS 任务与栈水位追踪器" => loc_text("RTOS 任务与栈水位追踪器", "RTOS 任務與堆疊水位追蹤器", "RTOS Task & Stack Tracer"),
        "LCD 显存实时镜像" | "LCD Framebuffer 实时镜像" => loc_text("LCD Framebuffer 实时镜像", "LCD 顯存即時鏡像", "LCD Framebuffer Screen Mirror"),
        "Cortex-M HardFault 崩溃溯源诊断" | "ARM Cortex-M HardFault 智能现场诊断" => loc_text("ARM Cortex-M HardFault 智能现场诊断", "ARM Cortex-M HardFault 崩潰溯源診斷", "ARM Cortex-M HardFault Root-Cause Analyzer"),
        "SWD 实时内存检视器 (Hex / ASCII)" | "内存实时检视 · 写回 · Snapshot Diff" => loc_text("内存实时检视 · 写回 · Snapshot Diff", "記憶體即時檢視 · 寫回 · Snapshot Diff", "Live SWD Memory Inspector & Diff"),
        "MCU PC 采样热点剖析器" | "MCU PC 采样热点剖析" => loc_text("MCU PC 采样热点剖析", "MCU PC 採樣熱點剖析", "MCU PC Sampling Distribution Profiler"),
        other => other,
    }
}

fn section_header(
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
                .w(px(32.))
                .h(px(32.))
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
                .child(div().w_full().truncate().text_sm().font_bold().child(translate_swd_title(title)))
                .child(div().w_full().truncate().text_size(px(11.)).text_color(muted).child(subtitle)),
        )
        .bg(card_bg)
        .border_color(border)
}

// ============================================================================
// 1. SVD Register Inspector (Search + Real SWD Read + Import .svd/.pack)
// ============================================================================
#[derive(Clone)]
struct SvdField {
    name: String,
    bit_offset: u8,
    bit_width: u8,
    access: String,
    modified_write: Option<String>,
}

#[derive(Clone)]
struct SvdReg {
    name: String,
    offset: u32,
    value: Option<u32>,
    access: String,
    read_action: Option<String>,
    desc: String,
    fields: Vec<SvdField>,
}

#[derive(Clone)]
struct SvdPeripheral {
    name: String,
    base_addr: u32,
    regs: Vec<SvdReg>,
}

pub struct SvdRegisterInspectorView {
    backend: DesktopBackend,
    peripherals: Vec<SvdPeripheral>,
    selected_idx: usize,
    selected_reg_idx: usize,
    svd_gen: u64,
    is_busy: bool,
    search_input: Entity<InputState>,
    write_reg_input: Entity<InputState>,
    loaded_svd_file: Option<String>,
}

impl SvdRegisterInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索外设或寄存器名称..."));
        let write_reg_input = cx.new(|cx| InputState::new(window, cx).placeholder("写入 32-bit 值如 0x00000301"));
        Self {
            backend,
            peripherals: vec![
                SvdPeripheral {
                    name: "UART0".into(),
                    base_addr: 0x4000_1000,
                    regs: vec![
                        SvdReg { name: "DATA".into(), offset: 0x00, value: None, access: "read-write".into(), read_action: Some("clear".into()), desc: "RW (readAction=clear) · TX/RX FIFO — 自动跳过防弹出".into(), fields: Vec::new() },
                        SvdReg { name: "FR".into(), offset: 0x18, value: None, access: "read-only".into(), read_action: None, desc: "RO · TXFE / RXFE / BUSY Flag Register".into(), fields: Vec::new() },
                        SvdReg { name: "IBRD".into(), offset: 0x24, value: None, access: "read-write".into(), read_action: None, desc: "RW · Integer Baud Rate Divisor".into(), fields: Vec::new() },
                        SvdReg { name: "LCR_H".into(), offset: 0x2C, value: None, access: "read-write".into(), read_action: None, desc: "RW · Line Control Register".into(), fields: Vec::new() },
                        SvdReg { name: "CR".into(), offset: 0x30, value: None, access: "read-write".into(), read_action: None, desc: "RW · UART Control Register".into(), fields: Vec::new() },
                    ],
                },
                SvdPeripheral {
                    name: "GPIO0".into(),
                    base_addr: 0x4001_5000,
                    regs: vec![
                        SvdReg { name: "DATA_IN".into(), offset: 0x00, value: None, access: "read-only".into(), read_action: None, desc: "RO · Pin Input Level".into(), fields: Vec::new() },
                        SvdReg { name: "DATA_OUT".into(), offset: 0x04, value: None, access: "read-write".into(), read_action: None, desc: "RW · Pin Output Latch".into(), fields: Vec::new() },
                        SvdReg { name: "OUT_EN".into(), offset: 0x08, value: None, access: "read-write".into(), read_action: None, desc: "RW · Output Direction Mask".into(), fields: Vec::new() },
                        SvdReg { name: "INT_EN".into(), offset: 0x10, value: None, access: "read-write".into(), read_action: None, desc: "RW · Edge Interrupt Enable".into(), fields: Vec::new() },
                    ],
                },
                SvdPeripheral {
                    name: "SYSCTRL".into(),
                    base_addr: 0x4000_0000,
                    regs: vec![
                        SvdReg { name: "PLL_CFG".into(), offset: 0x04, value: None, access: "read-write".into(), read_action: None, desc: "RW · PLL Configuration".into(), fields: Vec::new() },
                        SvdReg { name: "CLK_SEL".into(), offset: 0x08, value: None, access: "read-write".into(), read_action: None, desc: "RW · Clock Source Selector".into(), fields: Vec::new() },
                        SvdReg { name: "RST_STAT".into(), offset: 0x14, value: None, access: "read-only".into(), read_action: None, desc: "RO · Reset Status".into(), fields: Vec::new() },
                    ],
                },
            ],
            selected_idx: 0,
            selected_reg_idx: 0,
            svd_gen: 1,
            is_busy: false,
            search_input,
            write_reg_input,
            loaded_svd_file: None,
        }
    }

    fn parse_svd_file(path: &std::path::Path) -> Result<Vec<SvdPeripheral>, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > 32 * 1024 * 1024 {
            return Err("SVD 文件超过 32 MiB 限制".into());
        }
        let xml = std::fs::read_to_string(path).map_err(|e| format!("读取 SVD 失败: {}", e))?;
        let parsed = hil_runtime::svd::parse(&xml, None)?;
        let Some(p_arr) = parsed.get("peripherals").and_then(|v| v.as_array()) else {
            return Err("SVD 中未解析到 peripherals 节点".into());
        };
        let mut out = Vec::new();
        for p in p_arr {
            let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("PERIPH").to_string();
            let base = p
                .get("raw_address")
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    p.get("base_address")
                        .and_then(|v| v.as_str())
                        .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok())
                })
                .unwrap_or(0) as u32;
            let reg_parsed = hil_runtime::svd::parse(&xml, Some(&pname)).ok();
            let r_arr_opt = reg_parsed
                .as_ref()
                .and_then(|v| v.get("registers").and_then(|r| r.as_array()))
                .or_else(|| p.get("registers").and_then(|r| r.as_array()));
            let mut regs = Vec::new();
            if let Some(r_arr) = r_arr_opt {
                for r in r_arr {
                    let rname = r.get("name").and_then(|v| v.as_str()).unwrap_or("REG").to_string();
                    let raw_addr = r.get("raw_address").and_then(|v| v.as_u64()).unwrap_or(base as u64) as u32;
                    let off = raw_addr.wrapping_sub(base);
                    let access = r.get("access").and_then(|v| v.as_str()).unwrap_or("read-write").to_string();
                    let read_action = r.get("read_action").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                    let mut desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let mut parsed_fields = Vec::new();
                    if let Some(fields) = r.get("fields").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
                        let mut f_summary: Vec<String> = Vec::new();
                        for f in fields {
                            let Some(fnm) = f.get("name").and_then(|v| v.as_str()) else {
                                continue;
                            };
                            let bo = f.get("bit_offset").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                            let bw = f.get("bit_width").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                            let facc = f.get("access").and_then(|v| v.as_str()).unwrap_or(&access).to_string();
                            let fmw = f.get("modified_write").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                            if f_summary.len() < 6 {
                                f_summary.push(if bw == 1 { format!("{}[{}]", fnm, bo) } else { format!("{}[{}:{}]", fnm, bo + bw - 1, bo) });
                            }
                            parsed_fields.push(SvdField {
                                name: fnm.to_string(),
                                bit_offset: bo,
                                bit_width: bw,
                                access: facc,
                                modified_write: fmw,
                            });
                        }
                        if !f_summary.is_empty() {
                            if !desc.is_empty() {
                                desc.push_str(" | ");
                            }
                            desc.push_str(&f_summary.join(", "));
                        }
                    }
                    regs.push(SvdReg {
                        name: rname,
                        offset: off,
                        value: None,
                        access,
                        read_action,
                        desc,
                        fields: parsed_fields,
                    });
                }
            }
            if !regs.is_empty() {
                out.push(SvdPeripheral { name: pname, base_addr: base, regs });
            }
        }
        if out.is_empty() {
            return Err("未从 SVD 解析出有效寄存器定义".into());
        }
        Ok(out)
    }

    fn parse_pack_via_daemon(backend: &DesktopBackend, path: &std::path::Path) -> Result<(String, Vec<SvdPeripheral>), String> {
        let import_res = backend
            .daemon
            .call_tool("svd_import_pack", json!({ "pack_path": path.display().to_string() }))?;
        let devices = backend.daemon.call_tool("svd_get_devices", json!({}))?;
        let chosen_dev = import_res
            .get("devices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str().or_else(|| v.get("name").and_then(|n| n.as_str())))
            .or_else(|| {
                devices
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str().or_else(|| v.get("name").and_then(|n| n.as_str())))
            })
            .ok_or_else(|| "CMSIS-Pack 导入成功，但包内未发现可用 SVD 设备定义".to_string())?
            .to_string();
        let periphs_val = backend
            .daemon
            .call_tool("svd_get_peripherals", json!({ "device_name": chosen_dev }))?;
        let p_arr = periphs_val
            .as_array()
            .or_else(|| periphs_val.get("peripherals").and_then(|v| v.as_array()))
            .ok_or_else(|| format!("设备 {} 未返回外设列表", chosen_dev))?;
        let mut out = Vec::new();
        for p in p_arr.iter().take(64) {
            let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("PERIPH").to_string();
            let base = p.get("raw_address").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let regs_val = backend
                .daemon
                .call_tool("svd_get_registers", json!({ "device_name": chosen_dev, "peripheral_name": pname }))
                .unwrap_or(Value::Null);
            let mut regs = Vec::new();
            if let Some(r_arr) = regs_val.as_array().or_else(|| regs_val.get("registers").and_then(|v| v.as_array())) {
                for r in r_arr {
                    let rname = r.get("name").and_then(|v| v.as_str()).unwrap_or("REG").to_string();
                    let raw_addr = r.get("raw_address").and_then(|v| v.as_u64()).unwrap_or(base as u64) as u32;
                    let off = raw_addr.wrapping_sub(base);
                    let access = r.get("access").and_then(|v| v.as_str()).unwrap_or("read-write").to_string();
                    let read_action = r.get("read_action").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                    let desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let mut parsed_fields = Vec::new();
                    if let Some(fields) = r.get("fields").and_then(|v| v.as_array()) {
                        for f in fields {
                            if let Some(fnm) = f.get("name").and_then(|v| v.as_str()) {
                                parsed_fields.push(SvdField {
                                    name: fnm.to_string(),
                                    bit_offset: f.get("bit_offset").and_then(|v| v.as_u64()).unwrap_or(0) as u8,
                                    bit_width: f.get("bit_width").and_then(|v| v.as_u64()).unwrap_or(1) as u8,
                                    access: f.get("access").and_then(|v| v.as_str()).unwrap_or(&access).to_string(),
                                    modified_write: f.get("modified_write").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                                });
                            }
                        }
                    }
                    regs.push(SvdReg { name: rname, offset: off, value: None, access, read_action, desc, fields: parsed_fields });
                }
            }
            if !regs.is_empty() {
                out.push(SvdPeripheral { name: pname, base_addr: base, regs });
            }
        }
        if out.is_empty() {
            return Err(format!("Pack 设备 {} 未包含可解析的外设寄存器", chosen_dev));
        }
        Ok((chosen_dev, out))
    }

    pub fn load_svd_path(&mut self, p: std::path::PathBuf, cx: &mut Context<Self>) {
        let fname = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("device.svd")
            .to_string();
        let is_pack = p.extension().and_then(|s| s.to_str()).map(|e| e.eq_ignore_ascii_case("pack")).unwrap_or(false);
        let backend = self.backend.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let parsed_res = cx
                .background_executor()
                .spawn(async move {
                    if is_pack {
                        SvdRegisterInspectorView::parse_pack_via_daemon(&backend, &p)
                            .map(|(dev, periphs)| (format!("{} [{}]", fname, dev), periphs))
                    } else {
                        SvdRegisterInspectorView::parse_svd_file(&p).map(|periphs| (fname, periphs))
                    }
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                match parsed_res {
                    Ok((label, periphs)) => {
                        let p_cnt = periphs.len();
                        v.svd_gen = v.svd_gen.wrapping_add(1);
                        v.peripherals = periphs;
                        v.selected_idx = 0;
                        v.selected_reg_idx = 0;
                        v.loaded_svd_file = Some(label.clone());
                        v.backend.notify_success(format!("已真实加载 {}: {} 个外设", label, p_cnt));
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("加载 SVD/Pack 失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn read_selected_register(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let p_idx = self.selected_idx;
        let r_idx = self.selected_reg_idx;
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(p_idx) else { return; };
        let Some(reg) = periph.regs.get(r_idx) else { return; };
        if reg.access == "write-only" {
            self.backend.notify_error(format!("{}.{} 为只写寄存器 (WO)，禁止读取", periph.name, reg.name));
            return;
        }
        let addr = periph.base_addr.wrapping_add(reg.offset);
        let label = format!("{}.{}", periph.name, reg.name);
        let backend = self.backend.clone();
        let probe_id = self.backend.debug_probe.selected_probe_id();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = backend.debug_probe.read_memory_for_probe(addr, 4, 4000, probe_id.as_deref())?;
                    if r.bytes.len() < 4 {
                        return Err("读取寄存器返回字节数不足".into());
                    }
                    Ok::<u32, String>(u32::from_le_bytes([r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3]]))
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(val) => {
                        if let Some(reg) = v.peripherals.get_mut(p_idx).and_then(|p| p.regs.get_mut(r_idx)) {
                            reg.value = Some(val);
                        }
                        v.backend.notify_success(format!("读取 {} [0x{:08X}] = 0x{:08X}", label, addr, val));
                    }
                    Err(e) => v.backend.notify_warn(format!("读取 {} 失败: {}", label, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn read_active_peripheral(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let p_idx = self.selected_idx;
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(p_idx) else {
            return;
        };
        let base = periph.base_addr;
        // Skip write-only and read-side-effect (readAction) registers per AGENTS.md §6
        let targets: Vec<(usize, u32)> = periph
            .regs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.access != "write-only" && r.read_action.is_none())
            .map(|(i, r)| (i, r.offset))
            .collect();
        let skipped = periph.regs.len().saturating_sub(targets.len());
        let periph_name = periph.name.clone();
        let backend = self.backend.clone();
        let probe_id = self.backend.debug_probe.selected_probe_id();
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut values = Vec::with_capacity(targets.len());
                    for (idx, off) in targets {
                        let r = backend
                            .debug_probe
                            .read_memory_for_probe(base.wrapping_add(off), 4, 4000, probe_id.as_deref())?;
                        let v = if r.bytes.len() >= 4 {
                            u32::from_le_bytes([r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3]])
                        } else {
                            0
                        };
                        values.push((idx, v));
                    }
                    Ok::<Vec<(usize, u32)>, String>(values)
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(vals) => {
                        let count = vals.len();
                        if let Some(p) = v.peripherals.get_mut(p_idx) {
                            for (idx, val) in vals {
                                if let Some(reg) = p.regs.get_mut(idx) {
                                    reg.value = Some(val);
                                }
                            }
                        }
                        v.backend.notify_success(format!(
                            "已读取 {} 共 {} 个安全寄存器（自动跳过 {} 个 WO/读清零寄存器）",
                            periph_name, count, skipped
                        ));
                    }
                    Err(e) => {
                        v.backend.notify_warn(format!("读取 {} 失败: {}", periph_name, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn write_selected_register(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(self.selected_idx) else {
            return;
        };
        let Some(reg) = periph.regs.get(self.selected_reg_idx) else {
            return;
        };
        if reg.access == "read-only" {
            self.backend.notify_error(format!("寄存器 {}.{} 为只读 (RO)，拒绝写入", periph.name, reg.name));
            return;
        }
        let raw = self.write_reg_input.read(cx).value().trim().to_string();
        let clean = raw.trim_start_matches("0x").trim_start_matches("0X");
        let Ok(val) = u32::from_str_radix(clean, 16) else {
            self.backend.notify_warn("请输入合法的 32 位十六进制值 (如 0x00000301)");
            return;
        };
        let addr = periph.base_addr.wrapping_add(reg.offset);
        let reg_label = format!("{}.{}", periph.name, reg.name);
        let p_idx = self.selected_idx;
        let r_idx = self.selected_reg_idx;
        let backend = self.backend.clone();
        let probe_id = self.backend.debug_probe.selected_probe_id();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    backend
                        .debug_probe
                        .write_memory_u32_for_probe(addr, val, 4000, probe_id.as_deref())
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(used) => {
                        if let Some(reg) = v.peripherals.get_mut(p_idx).and_then(|p| p.regs.get_mut(r_idx)) {
                            reg.value = Some(val);
                        }
                        v.backend.notify_success(format!("写入 {} [0x{:08X}] = 0x{:08X} ({})", reg_label, addr, val, used));
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("写入 {} 失败: {}", reg_label, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SvdRegisterInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let indigo: Hsla = rgb(0x6366f1).into();
        let query = self.search_input.read(cx).value().to_lowercase();
        let cur = &self.peripherals[self.selected_idx];

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Settings2,
                        indigo,
                        "SVD 外设寄存器检视器",
                        "CMSIS-Pack / SVD 树状外设解析与 SWD 实时读取",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when_some(self.loaded_svd_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .child(Tag::info().small().child(format!("{} @ 0x{:08X}", cur.name, cur.base_addr)))
                            .child(
                                Button::new("svd-import")
                                    .small()
                                    .label("导入 .svd/.pack")
                                    .disabled(self.is_busy)
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("SVD / CMSIS-Pack", &["svd", "pack", "xml"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    v.load_svd_path(p, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("svd-read-all")
                                    .small()
                                    .primary()
                                    .disabled(self.is_busy)
                                    .label(if self.is_busy { "读取中..." } else { "SWD 读取全部" })
                                    .on_click(cx.listener(|this, _, _, cx| this.read_active_peripheral(cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Searchable Peripheral list
                    .child(
                        v_flex()
                            .w(px(235.))
                            .p_2p5()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(Input::new(&self.search_input).xsmall())
                            .child(
                                div()
                                    .id("svd-periph-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(self.peripherals.iter().enumerate().filter(|(_, p)| {
                                                query.is_empty()
                                                    || p.name.to_lowercase().contains(&query)
                                                    || p.regs.iter().any(|r| r.name.to_lowercase().contains(&query))
                                            }).map(|(i, p)| {
                                                let active = i == self.selected_idx;
                                                h_flex()
                                                    .id(("svd-p", i))
                                                    .px_2p5()
                                                    .py_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .rounded_lg()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if active { indigo } else { theme.transparent })
                                                    .bg(if active { indigo.opacity(0.14) } else { theme.background })
                                                    .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selected_idx = i;
                                                        this.selected_reg_idx = 0;
                                                        cx.notify();
                                                    }))
                                                    .child(div().text_xs().font_semibold().text_color(if active { indigo } else { theme.foreground }).child(p.name.clone()))
                                                    .child(div().font_family(theme.mono_font_family.clone()).text_size(px(10.5)).text_color(theme.muted_foreground).child(format!("0x{:08X}", p.base_addr)))
                                            })),
                                    ),
                            ),
                    )
                    // Right: Register table + live 32-bit binary breakdown
                    .child(
                        v_flex()
                            .flex_1()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .text_size(px(11.))
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(div().w(px(110.)).child("寄存器"))
                                    .child(div().w(px(70.)).child("偏移"))
                                    .child(div().w(px(120.)).child("当前值 (Hex)"))
                                    .child(div().flex_1().child("位域与说明")),
                            )
                            .child(
                                div()
                                    .id("svd-reg-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(cur.regs.iter().enumerate().map(|(ri, reg)| {
                                                let r_active = ri == self.selected_reg_idx;
                                                h_flex()
                                                    .id(("svd-reg-row", ri))
                                                    .px_2()
                                                    .py_2()
                                                    .items_center()
                                                    .rounded_md()
                                                    .cursor_pointer()
                                                    .bg(if r_active { indigo.opacity(0.12) } else { theme.background })
                                                    .border_1()
                                                    .border_color(if r_active { indigo } else { theme.border })
                                                    .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                    .text_xs()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selected_reg_idx = ri;
                                                        cx.notify();
                                                    }))
                                                    .child(div().w(px(110.)).font_family(theme.mono_font_family.clone()).font_semibold().child(reg.name.clone()))
                                                    .child(div().w(px(70.)).font_family(theme.mono_font_family.clone()).text_color(theme.muted_foreground).child(format!("0x{:02X}", reg.offset)))
                                                    .child(div().w(px(120.)).font_family(theme.mono_font_family.clone()).font_semibold().text_color(indigo).child(
                                                        reg.value.map(|v| format!("0x{:08X}", v)).unwrap_or_else(|| "-- (未读取)".into()),
                                                    ))
                                                    .child(div().flex_1().text_color(theme.muted_foreground).child(format!(
                                                        "[{}] {}",
                                                        reg.access, reg.desc
                                                    )))
                                            })),
                                    ),
                            )
                            .when_some(cur.regs.get(self.selected_reg_idx), |this, reg| {
                                let bin_grouped = match reg.value {
                                    Some(raw_u32) => format!(
                                        "{:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}",
                                        (raw_u32 >> 28) & 0xF,
                                        (raw_u32 >> 24) & 0xF,
                                        (raw_u32 >> 20) & 0xF,
                                        (raw_u32 >> 16) & 0xF,
                                        (raw_u32 >> 12) & 0xF,
                                        (raw_u32 >> 8) & 0xF,
                                        (raw_u32 >> 4) & 0xF,
                                        raw_u32 & 0xF
                                    ),
                                    None => "未读取 (点击右上角「SWD 读取全部」获取真实硬件值)".into(),
                                };
                                let is_ro = reg.access == "read-only";
                                let is_wo = reg.access == "write-only";
                                let cur_val = reg.value;
                                let reg_fields = reg.fields.clone();
                                this.child(
                                    v_flex()
                                        .px_3()
                                        .py_2()
                                        .gap_1p5()
                                        .rounded_lg()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(indigo.opacity(0.35))
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .gap_2()
                                                .child(div().text_xs().font_semibold().text_color(indigo).child(format!("{} (32-bit BIN)", reg.name)))
                                                .child(div().font_family(theme.mono_font_family.clone()).text_xs().truncate().child(bin_grouped))
                                                .child(
                                                    Button::new("svd-read-one")
                                                        .xsmall()
                                                        .disabled(self.is_busy || is_wo)
                                                        .label(if reg.read_action.is_some() { "单读(含副作用)" } else { "单读" })
                                                        .on_click(cx.listener(|this, _, _, cx| this.read_selected_register(cx))),
                                                ),
                                        )
                                        .when(!reg_fields.is_empty(), |box_el| {
                                            box_el.child(
                                                h_flex()
                                                    .gap_1()
                                                    .flex_wrap()
                                                    .children(reg_fields.iter().enumerate().map(|(fi, f)| {
                                                        let mask: u32 = if f.bit_width >= 32 { u32::MAX } else { (1u32 << f.bit_width) - 1 };
                                                        let fval = cur_val.map(|v| (v >> f.bit_offset) & mask);
                                                        let range_lbl = if f.bit_width == 1 {
                                                            format!("[{}]", f.bit_offset)
                                                        } else {
                                                            format!("[{}:{}]", f.bit_offset + f.bit_width - 1, f.bit_offset)
                                                        };
                                                        let lbl = match fval {
                                                            Some(fv) => format!("{}{}={:#X}", f.name, range_lbl, fv),
                                                            None => format!("{}{}=--", f.name, range_lbl),
                                                        };
                                                        let can_toggle = f.bit_width == 1
                                                            && f.access != "read-only"
                                                            && !is_ro
                                                            && f.modified_write.is_none()
                                                            && cur_val.is_some();
                                                        let bo = f.bit_offset;
                                                        Button::new(("svd-bf", fi))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(!can_toggle)
                                                            .label(lbl)
                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                if let Some(cur) = this
                                                                    .peripherals
                                                                    .get(this.selected_idx)
                                                                    .and_then(|p| p.regs.get(this.selected_reg_idx))
                                                                    .and_then(|r| r.value)
                                                                {
                                                                    let toggled = cur ^ (1u32 << bo);
                                                                    this.write_reg_input.update(cx, |st, cx| {
                                                                        st.set_value(format!("0x{:08X}", toggled), window, cx);
                                                                    });
                                                                    cx.notify();
                                                                }
                                                            }))
                                                    })),
                                            )
                                        })
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().flex_1().child(Input::new(&self.write_reg_input).xsmall()))
                                                .child(
                                                    Button::new("svd-write-reg")
                                                        .xsmall()
                                                        .danger()
                                                        .disabled(is_ro || self.is_busy)
                                                        .label(if is_ro { "只读不可写" } else { "写入寄存器" })
                                                        .on_click(cx.listener(|this, _, _, cx| this.write_selected_register(cx))),
                                                ),
                                        ),
                                )
                            }),
                    ),
            )
    }
}

// ============================================================================
// 2. RTOS Tracer (with rfd ELF picker)
// ============================================================================
// ============================================================================
// 2. RTOS Tracer (Real ELF Kernel Symbol Detection — Zero Hardcoded Fake Tasks)
// ============================================================================
pub struct RTOSTracerView {
    backend: DesktopBackend,
    elf_file: Option<String>,
    detected_kernel: Option<String>,
    detected_symbols: Vec<(String, String)>,
    status_note: String,
}

impl RTOSTracerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            elf_file: None,
            detected_kernel: None,
            detected_symbols: Vec::new(),
            status_note: "请加载固件 .elf/.axf 文件检测 RTOS 内核符号（FreeRTOS / RT-Thread / Zephyr / ThreadX）。实时 TCB 栈水位遍历依赖具体板级端口偏移，未校验前绝不伪造任务列表。".into(),
        }
    }
}

impl Render for RTOSTracerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let purple: Hsla = rgb(0xa855f7).into();
        let kernel_badge = self
            .detected_kernel
            .clone()
            .unwrap_or_else(|| "未检测 RTOS".into());

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Inspector,
                        purple,
                        "RTOS 任务与栈水位追踪器",
                        "基于 ELF/AXF 符号表真实识别 RTOS 内核与核心控制块地址（识别符号 ≠ 读取运行态 TCB）",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(self.elf_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .child(
                                Button::new("rtos-elf")
                                    .small()
                                    .primary()
                                    .label("选择 ELF/AXF 检测内核")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("firmware.elf").to_string();
                                                let p_str = p.display().to_string();
                                                let detected = cx
                                                    .background_executor()
                                                    .spawn(async move {
                                                        hil_runtime::symbols::dispatch(
                                                            "detect_rtos_kernel",
                                                            &json!({ "elf_path": p_str }),
                                                        )
                                                    })
                                                    .await;
                                                let _ = view.update(cx, |v, cx| {
                                                    v.elf_file = Some(name.clone());
                                                    match detected {
                                                        Ok(val) => {
                                                            let kernel = val
                                                                .get("rtos_type")
                                                                .or_else(|| val.get("rtos"))
                                                                .or_else(|| val.get("kernel"))
                                                                .and_then(|x| x.as_str())
                                                                .unwrap_or("Unknown / Bare-metal")
                                                                .to_string();
                                                            let mut syms = Vec::new();
                                                            if let Some(obj) = val
                                                                .get("matched_symbols")
                                                                .and_then(|x| x.as_object())
                                                                .or_else(|| val.get("symbols").and_then(|x| x.as_object()))
                                                            {
                                                                for (k, addr_v) in obj {
                                                                    let val_s = addr_v
                                                                        .as_str()
                                                                        .map(str::to_string)
                                                                        .unwrap_or_else(|| addr_v.to_string());
                                                                    syms.push((k.clone(), val_s));
                                                                }
                                                            } else if let Some(arr) = val.get("matched_symbols").and_then(|x| x.as_array()) {
                                                                for item in arr {
                                                                    syms.push((
                                                                        item.as_str().map(str::to_string).unwrap_or_else(|| item.to_string()),
                                                                        "matched".into(),
                                                                    ));
                                                                }
                                                            }
                                                            v.detected_kernel = Some(kernel.clone());
                                                            v.detected_symbols = syms;
                                                            v.status_note = format!(
                                                                "已从 {} 检测到内核类型: {}（共 {} 个内核符号）。在线 TCB 链表遍历需针对目标端口完成上板验证。",
                                                                name,
                                                                kernel,
                                                                v.detected_symbols.len()
                                                            );
                                                            backend.notify_success(format!("RTOS 符号检测完成: {}", kernel));
                                                        }
                                                        Err(e) => {
                                                            v.detected_kernel = None;
                                                            v.detected_symbols.clear();
                                                            v.status_note = format!("解析 {} 失败: {}", name, e);
                                                            backend.notify_error(format!("RTOS 解析失败: {}", e));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(Tag::info().small().child(kernel_badge)),
                    ),
            )
            .child(
                v_flex()
                    .id("rtos-sym-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().text_color(theme.muted_foreground).child(self.status_note.clone()))
                    .when(!self.detected_symbols.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1p5()
                                .children(self.detected_symbols.iter().map(|(sym, info)| {
                                    h_flex()
                                        .px_2p5()
                                        .py_1p5()
                                        .justify_between()
                                        .rounded_md()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .child(div().font_family(theme.mono_font_family.clone()).font_semibold().child(sym.clone()))
                                        .child(div().font_family(theme.mono_font_family.clone()).text_color(purple).child(info.clone()))
                                })),
                        )
                    }),
            )
    }
}

// ============================================================================
// 3. LCD Screen Mirror (Real GPU Canvas RGB565 / ARGB8888 / Mono 1-bit Decoder)
// ============================================================================
const LCD_RES_PRESETS: [(u16, u16); 3] = [(128, 64), (240, 240), (320, 240)];

pub struct LcdScreenMirrorView {
    backend: DesktopBackend,
    res_idx: usize,
    format_idx: usize,
    fb_addr_input: Entity<InputState>,
    fb_addr: u32,
    preview_grid: Vec<Hsla>,
    grid_w: usize,
    grid_h: usize,
    has_real_capture: bool,
    is_capturing: bool,
}

impl LcdScreenMirrorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fb_addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("显存地址如 0x20004000"));
        let mut this = Self {
            backend,
            res_idx: 1,
            format_idx: 0,
            fb_addr_input,
            fb_addr: 0x2000_4000,
            preview_grid: Vec::new(),
            grid_w: 48,
            grid_h: 48,
            has_real_capture: false,
            is_capturing: false,
        };
        this.generate_test_pattern();
        this
    }

    fn generate_test_pattern(&mut self) {
        let bars: [u32; 8] = [0xffffff, 0xfacc15, 0x06b6d4, 0x10b981, 0xd946ef, 0xf43f5e, 0x3b82f6, 0x18181b];
        let mut pixels = Vec::with_capacity(self.grid_w * self.grid_h);
        for y in 0..self.grid_h {
            for x in 0..self.grid_w {
                let color = if y < (self.grid_h * 3) / 4 {
                    bars[(x * 8) / self.grid_w]
                } else {
                    let shade = ((x * 255) / self.grid_w) as u32;
                    (shade << 16) | (shade << 8) | shade
                };
                pixels.push(rgb(color).into());
            }
        }
        self.preview_grid = pixels;
        self.has_real_capture = false;
    }

    fn capture_from_swd(&mut self, cx: &mut Context<Self>) {
        if self.is_capturing {
            return;
        }
        self.is_capturing = true;
        cx.notify();
        let raw = self.fb_addr_input.read(cx).value().trim().to_string();
        if !raw.is_empty() {
            let clean = raw.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(a) = u32::from_str_radix(clean, 16) {
                self.fb_addr = a & !3;
            }
        }
        let addr = self.fb_addr;
        let backend = self.backend.clone();
        let probe_id = self.backend.debug_probe.selected_probe_id();
        let (res_w, res_h) = LCD_RES_PRESETS[self.res_idx % LCD_RES_PRESETS.len()];
        // Match preview grid aspect ratio to selected resolution (max 64px wide for fast GPUI canvas paint)
        let (gw, gh) = match self.res_idx % LCD_RES_PRESETS.len() {
            0 => (64usize, 32usize), // 128x64 (2:1)
            1 => (48usize, 48usize), // 240x240 (1:1)
            _ => (64usize, 48usize), // 320x240 (4:3)
        };
        self.grid_w = gw;
        self.grid_h = gh;
        let fmt_idx = self.format_idx % 3;
        let bpp: usize = match fmt_idx {
            0 => 2, // RGB565
            1 => 4, // ARGB8888
            _ => 0, // Mono 1-bit
        };
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let t0 = Instant::now();
                    if fmt_idx == 2 {
                        // Mono 1-bit: read full framebuffer in 4KB chunks
                        let total_bytes = ((res_w as usize * res_h as usize) + 7) / 8;
                        let mut full = Vec::with_capacity(total_bytes);
                        let mut off = 0usize;
                        let mut backend_used = "PyOCD";
                        while off < total_bytes {
                            let chunk_n = (total_bytes - off).min(4096);
                            let r = backend.debug_probe.read_memory_for_probe(
                                addr.wrapping_add(off as u32),
                                chunk_n,
                                4000,
                                probe_id.as_deref(),
                            )?;
                            backend_used = r.backend_used;
                            full.extend_from_slice(&r.bytes);
                            off += chunk_n;
                        }
                        let mut pixels = Vec::with_capacity(gw * gh);
                        for gy in 0..gh {
                            let sy = (gy * res_h as usize) / gh;
                            for gx in 0..gw {
                                let sx = (gx * res_w as usize) / gw;
                                let bit_idx = sy * res_w as usize + sx;
                                let byte = full.get(bit_idx / 8).copied().unwrap_or(0);
                                let on = ((byte >> (bit_idx % 8)) & 1) != 0;
                                pixels.push(rgb(if on { 0xf8fafc } else { 0x0f172a }).into());
                            }
                        }
                        Ok::<(Vec<Hsla>, usize, f32, &'static str), String>((
                            pixels,
                            full.len(),
                            t0.elapsed().as_secs_f32() * 1000.0,
                            backend_used,
                        ))
                    } else {
                        // RGB565 / ARGB8888: sample `gh` evenly-spaced scanlines across the full `res_w x res_h` framebuffer!
                        let row_bytes = res_w as usize * bpp;
                        let mut pixels = Vec::with_capacity(gw * gh);
                        let mut total_read = 0usize;
                        let mut backend_used = "PyOCD";
                        for gy in 0..gh {
                            let sy = (gy * res_h as usize) / gh;
                            let row_addr = addr.wrapping_add((sy * row_bytes) as u32);
                            let r = backend.debug_probe.read_memory_for_probe(
                                row_addr,
                                row_bytes.min(4096),
                                4000,
                                probe_id.as_deref(),
                            )?;
                            backend_used = r.backend_used;
                            total_read += r.bytes.len();
                            for gx in 0..gw {
                                let sx = (gx * res_w as usize) / gw;
                                let bo = sx * bpp;
                                if fmt_idx == 0 && bo + 2 <= r.bytes.len() {
                                    let val = u16::from_le_bytes([r.bytes[bo], r.bytes[bo + 1]]);
                                    let red = (((val >> 11) & 0x1F) as u32) * 255 / 31;
                                    let grn = (((val >> 5) & 0x3F) as u32) * 255 / 63;
                                    let blu = ((val & 0x1F) as u32) * 255 / 31;
                                    pixels.push(rgb((red << 16) | (grn << 8) | blu).into());
                                } else if fmt_idx == 1 && bo + 4 <= r.bytes.len() {
                                    let c = ((r.bytes[bo + 2] as u32) << 16)
                                        | ((r.bytes[bo + 1] as u32) << 8)
                                        | (r.bytes[bo] as u32);
                                    pixels.push(rgb(c).into());
                                } else {
                                    pixels.push(rgb(0x0f172a).into());
                                }
                            }
                        }
                        Ok((pixels, total_read, t0.elapsed().as_secs_f32() * 1000.0, backend_used))
                    }
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_capturing = false;
                match res {
                    Ok((pixels, total_read, elapsed_ms, backend_used)) => {
                        if !pixels.is_empty() {
                            v.preview_grid = pixels;
                            v.has_real_capture = true;
                        }
                        v.backend.notify_success(format!(
                            "显存全屏采样完成 ({}×{} → {}×{} 网格, {} B · {:.1} ms · {})",
                            res_w, res_h, gw, gh, total_read, elapsed_ms, backend_used
                        ));
                    }
                    Err(e) => {
                        v.backend.notify_warn(format!("显存抓帧失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for LcdScreenMirrorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let fmts = ["RGB565 (16-bit)", "ARGB8888 (32-bit)", "Mono 1-bit"];
        let (w, h) = LCD_RES_PRESETS[self.res_idx];
        let pixels = self.preview_grid.clone();
        let gw = self.grid_w;
        let gh = self.grid_h;

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Frame,
                        cyan,
                        "LCD Framebuffer 实时镜像",
                        "通过 SWD 直接读取 MCU 显存并在 GPUI GPU 画布实时渲染",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().w(px(150.)).child(Input::new(&self.fb_addr_input).xsmall()))
                            .child(Button::new("lcd-res").xsmall().label(format!("{}×{}", w, h)).on_click(cx.listener(|this, _, _, cx| {
                                this.res_idx = (this.res_idx + 1) % LCD_RES_PRESETS.len();
                                cx.notify();
                            })))
                            .child(Button::new("lcd-fmt").xsmall().label(fmts[self.format_idx]).on_click(cx.listener(|this, _, _, cx| {
                                this.format_idx = (this.format_idx + 1) % 3;
                                cx.notify();
                            })))
                            .child(Button::new("lcd-test").xsmall().ghost().label("彩条测试").on_click(cx.listener(|this, _, _, cx| {
                                this.generate_test_pattern();
                                cx.notify();
                            })))
                            .child(Button::new("lcd-cap").xsmall().primary().disabled(self.is_capturing).label(if self.is_capturing { "抓帧中..." } else { "SWD 抓帧" }).on_click(cx.listener(|this, _, _, cx| {
                                this.capture_from_swd(cx);
                            }))),
                    ),
            )
            .child({
                let (box_w, box_h) = match self.res_idx % LCD_RES_PRESETS.len() {
                    0 => (384.0f32, 192.0f32), // 128x64 (2:1)
                    1 => (280.0f32, 280.0f32), // 240x240 (1:1)
                    _ => (360.0f32, 270.0f32), // 320x240 (4:3)
                };
                div()
                    .flex_1()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(box_w))
                            .h(px(box_h))
                            .rounded_lg()
                            .border_2()
                            .border_color(cyan.opacity(0.6))
                            .overflow_hidden()
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, _, window, _cx| {
                                        if pixels.is_empty() || gw == 0 || gh == 0 {
                                            return;
                                        }
                                        let cw = bounds.size.width / gw as f32;
                                        let ch = bounds.size.height / gh as f32;
                                        for y in 0..gh {
                                            for x in 0..gw {
                                                let idx = y * gw + x;
                                                if let Some(&col) = pixels.get(idx) {
                                                    let cell = Bounds::new(
                                                        point(bounds.origin.x + cw * x as f32, bounds.origin.y + ch * y as f32),
                                                        size(cw + px(0.5), ch + px(0.5)),
                                                    );
                                                    window.paint_quad(fill(cell, col));
                                                }
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(if self.has_real_capture {
                                Tag::success().xsmall().child("SWD LIVE")
                            } else {
                                Tag::warning().xsmall().child("TEST PATTERN (未抓取硬件)")
                            })
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "FB @ 0x{:08X} · {} × {} (预览网格 {}×{}) · {}",
                                        self.fb_addr, w, h, gw, gh, fmts[self.format_idx]
                                    )),
                            ),
                    )
            })
    }
}

// ============================================================================
// 4. HardFault Inspector (Real Async SWD Capture + Exception Stack Unwind + addr2line)
// ============================================================================
pub struct HardFaultInspectorView {
    backend: DesktopBackend,
    report: String,
    core_regs: Vec<(String, String)>,
    scb_flags: Vec<(&'static str, bool)>,
    bfar_label: String,
    axf_path: Option<PathBuf>,
    unwound_frame: Option<CortexMExceptionFrame>,
    busy: bool,
}

impl HardFaultInspectorView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            report: "尚未抓取目标 MCU 现场。点击右上角「一键抓取并诊断」将短暂挂起核心并读取真实 R0-R12/SP/LR/PC/xPSR 与 SCB CFSR/HFSR/BFAR/MMFAR，并结合可选 ELF/AXF 执行异常栈帧回溯与源码行定位。".into(),
            core_regs: [
                "R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9", "R10", "R11", "R12",
                "SP", "LR", "PC", "xPSR", "MSP", "PSP",
            ]
                .into_iter()
                .map(|k| (k.to_string(), "--".to_string()))
                .collect(),
            scb_flags: vec![
                ("PRECISERR", false),
                ("BFARVALID", false),
                ("FORCED", false),
                ("IMPRECISERR", false),
                ("INVSTATE", false),
                ("DIVBYZERO", false),
                ("UNALIGNED", false),
            ],
            bfar_label: "BFAR: 未抓取".into(),
            axf_path: None,
            unwound_frame: None,
            busy: false,
        }
    }

    fn parse_hex_u32(s: &str) -> Option<u32> {
        let clean = s.trim().trim_start_matches("0x").trim_start_matches("0X");
        u32::from_str_radix(clean, 16).ok()
    }

    fn extract_reg_section<'a>(v: &'a Value, key: &str) -> Option<&'a serde_json::Map<String, Value>> {
        v.get("raw_dump")
            .and_then(|rd| rd.get(key))
            .and_then(|x| x.as_object())
            .or_else(|| v.get(key).and_then(|x| x.as_object()))
    }

    fn apply_real_diagnosis(&mut self, v: &Value, unwound: Option<CortexMExceptionFrame>) {
        if let Some(regs) = Self::extract_reg_section(v, "core_registers") {
            for (k, val_str) in &mut self.core_regs {
                if let Some(s) = regs.get(k).and_then(|x| x.as_str()) {
                    *val_str = s.to_string();
                } else if let Some(n) = regs.get(k).and_then(|x| x.as_u64()) {
                    *val_str = format!("0x{:08X}", n as u32);
                }
            }
        }
        let fault_regs = Self::extract_reg_section(v, "fault_registers");
        let cfsr = fault_regs
            .and_then(|f| f.get("CFSR").and_then(|x| x.as_str().and_then(Self::parse_hex_u32).or_else(|| x.as_u64().map(|n| n as u32))))
            .unwrap_or(0);
        let hfsr = fault_regs
            .and_then(|f| f.get("HFSR").and_then(|x| x.as_str().and_then(Self::parse_hex_u32).or_else(|| x.as_u64().map(|n| n as u32))))
            .unwrap_or(0);
        let bfar_str = fault_regs
            .and_then(|f| f.get("BFAR").and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_u64().map(|n| format!("0x{:08X}", n as u32)))))
            .unwrap_or_else(|| "N/A".into());
        self.bfar_label = format!("BFAR: {} | CFSR: 0x{:08X}", bfar_str, cfsr);

        // Standard ARMv7-M CFSR / HFSR bit masks
        self.scb_flags = vec![
            ("PRECISERR", (cfsr & (1 << 9)) != 0),
            ("BFARVALID", (cfsr & (1 << 15)) != 0),
            ("FORCED", (hfsr & (1 << 30)) != 0),
            ("IMPRECISERR", (cfsr & (1 << 10)) != 0),
            ("INVSTATE", (cfsr & (1 << 17)) != 0),
            ("DIVBYZERO", (cfsr & (1 << 25)) != 0),
            ("UNALIGNED", (cfsr & (1 << 24)) != 0),
        ];
        self.unwound_frame = unwound;
    }

    fn run_capture(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let backend = self.backend.clone();
        let axf = self.axf_path.clone();
        self.report = "正在后台通过 SWD 抓取 HardFault 现场与异常栈帧...".into();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let axf_str = axf.as_ref().map(|p| p.display().to_string());
                    let diag = backend
                        .debug_probe
                        .diagnose_hardfault(None, None, axf_str.as_deref())?;

                    // Attempt Cortex-M exception stack unwind + Rust DWARF addr2line resolution
                    let mut unwound: Option<CortexMExceptionFrame> = None;
                    let core_regs_map = Self::extract_reg_section(&diag, "core_registers");
                    if let Some(regs) = core_regs_map {
                        let lr = regs
                            .get("LR")
                            .and_then(|x| x.as_str().and_then(Self::parse_hex_u32).or_else(|| x.as_u64().map(|n| n as u32)));
                        let msp = regs
                            .get("MSP")
                            .and_then(|x| x.as_str().and_then(Self::parse_hex_u32).or_else(|| x.as_u64().map(|n| n as u32)));
                        let psp = regs
                            .get("PSP")
                            .and_then(|x| x.as_str().and_then(Self::parse_hex_u32).or_else(|| x.as_u64().map(|n| n as u32)));
                        if let (Some(lr_v), Some(msp_v), Some(psp_v)) = (lr, msp, psp) {
                            if (lr_v & 0xFFFF_FFE0) == 0xFFFF_FFE0 {
                                let sp_to_read = if (lr_v & 0x04) != 0 { psp_v } else { msp_v };
                                if sp_to_read >= 0x1000_0000 && sp_to_read % 4 == 0 {
                                    if let Ok(mem) = backend.debug_probe.read_memory(sp_to_read, 32, 4000) {
                                        let elf_raw = axf.as_ref().and_then(|p| std::fs::read(p).ok());
                                        if let Ok(frame) = decode_cortex_m_exception_frame(
                                            lr_v,
                                            msp_v,
                                            psp_v,
                                            &mem.bytes,
                                            elf_raw.as_deref(),
                                        ) {
                                            unwound = Some(frame);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Also resolve current PC via addr2line if ELF loaded
                    let mut extra_loc = String::new();
                    if let (Some(p), Some(pc_u32)) = (
                        axf.as_ref(),
                        core_regs_map.and_then(|r| r.get("PC")).and_then(|x| {
                            x.as_str()
                                .and_then(Self::parse_hex_u32)
                                .or_else(|| x.as_u64().map(|n| n as u32))
                        }),
                    ) {
                        if let Ok(loc) = resolve_elf_address(p, pc_u32 as u64) {
                            extra_loc = format!(
                                "当前 PC 源码定位: {} @ {}:{}\n",
                                loc.function.unwrap_or_else(|| "unknown".into()),
                                loc.file.unwrap_or_else(|| "?".into()),
                                loc.line.map(|l| l.to_string()).unwrap_or_else(|| "?".into())
                            );
                        }
                    }
                    Ok::<(Value, Option<CortexMExceptionFrame>, String), String>((diag, unwound, extra_loc))
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok((val, unwound, extra_loc)) => {
                        v.apply_real_diagnosis(&val, unwound.clone());
                        let mut text = String::new();
                        if !extra_loc.is_empty() {
                            text.push_str(&extra_loc);
                        }
                        if let Some(ref f) = unwound {
                            let pc_src = f
                                .pc_location
                                .as_ref()
                                .map(|l| format!("{} ({}:{})", l.function.as_deref().unwrap_or("?"), l.file.as_deref().unwrap_or("?"), l.line.unwrap_or(0)))
                                .unwrap_or_else(|| "未关联 ELF 调试信息".into());
                            let lr_src = f
                                .lr_location
                                .as_ref()
                                .map(|l| format!("{} ({}:{})", l.function.as_deref().unwrap_or("?"), l.file.as_deref().unwrap_or("?"), l.line.unwrap_or(0)))
                                .unwrap_or_else(|| "未关联 ELF 调试信息".into());
                            text.push_str(&format!(
                                "=== Cortex-M 异常栈帧自动回溯 ({}, FPU={}) ===\n\
                                 Stacked PC = 0x{:08X} -> {}\n\
                                 Stacked LR = 0x{:08X} -> {}\n\
                                 R0=0x{:08X} R1=0x{:08X} R2=0x{:08X} R3=0x{:08X} R12=0x{:08X} xPSR=0x{:08X}\n\n",
                                if f.used_psp { "PSP" } else { "MSP" },
                                f.has_fpu_frame,
                                f.stacked_pc,
                                pc_src,
                                f.stacked_lr,
                                lr_src,
                                f.r0, f.r1, f.r2, f.r3, f.r12, f.xpsr
                            ));
                        }
                        text.push_str(&serde_json::to_string_pretty(&val).unwrap_or_default());
                        v.report = text;
                        v.backend.notify_success("HardFault 现场抓取与栈帧解析完成");
                    }
                    Err(e) => {
                        v.report = format!("诊断调用失败: {}", e);
                        v.backend.notify_warn(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for HardFaultInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rose: Hsla = rgb(0xf43f5e).into();
        let amber: Hsla = rgb(0xf59e0b).into();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::TriangleAlert,
                        rose,
                        "ARM Cortex-M HardFault 智能现场诊断",
                        "真实 SWD 核心寄存器 + SCB 故障位域 + 异常栈帧自动回溯 & addr2line 源码行定位",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("hf-elf-pick")
                                    .small()
                                    .label(
                                        self.axf_path
                                            .as_ref()
                                            .and_then(|p| p.file_name())
                                            .and_then(|s| s.to_str())
                                            .map(|n| format!("ELF: {}", n))
                                            .unwrap_or_else(|| "关联 ELF 源码定位".into()),
                                    )
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    v.axf_path = Some(p);
                                                    v.backend.notify_success("已关联 ELF/AXF，抓取 HardFault 时将自动反解源码行");
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(Button::new("hf-copy").small().ghost().icon(IconName::Copy).label("复制报告").on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(this.report.clone()));
                                this.backend.notify_success("已复制 HardFault 诊断报告");
                            })))
                            .child(Button::new("hf-diag").small().danger().disabled(self.busy).label(if self.busy { "抓取中..." } else { "一键抓取并诊断" }).on_click(cx.listener(|this, _, _, cx| {
                                this.run_capture(cx);
                            }))),
                    ),
            )
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("SCB 故障标志位:"))
                    .children(self.scb_flags.iter().map(|(flag, active)| {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(if *active { rose } else { theme.border })
                            .bg(if *active { rose.opacity(0.18) } else { theme.background })
                            .text_size(px(10.5))
                            .font_semibold()
                            .text_color(if *active { rose } else { theme.muted_foreground })
                            .child(*flag)
                    }))
                    .child(div().flex_1())
                    .child(Tag::warning().xsmall().child(self.bfar_label.clone())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(self.core_regs.iter().map(|(k, v)| {
                        let highlight = k == "PC" || k == "LR";
                        v_flex()
                            .w(px(145.))
                            .p_2()
                            .gap_0p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(if highlight { rose.opacity(0.6) } else { theme.border })
                            .bg(theme.secondary)
                            .child(div().text_size(px(10.5)).text_color(theme.muted_foreground).child(k.clone()))
                            .child(div().font_family(theme.mono_font_family.clone()).text_xs().font_bold().text_color(if highlight { rose } else { amber }).child(v.clone()))
                    })),
            )
            .child(
                div()
                    .id("hf-report-scroll")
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
                            .child(div().text_xs().font_bold().text_color(rose).child("崩溃现场与异常栈回溯报告"))
                            .child(div().font_family(theme.mono_font_family.clone()).text_xs().child(self.report.clone())),
                    ),
            )
    }
}

// ============================================================================
// 5. Memory Inspector (High-Speed Stream + Write 32-bit + Snapshot A/B Diff + Export .bin)
// ============================================================================
const STREAM_INTERVALS_MS: [u64; 4] = [20, 50, 100, 250];

#[derive(Debug, Clone)]
pub struct LiveWatchEntry {
    pub name: String,
    pub address: u32,
    pub var_type: WatchVarType,
    pub enabled: bool,
    pub last_value: Option<f64>,
}

#[derive(Debug, Clone)]
struct MemorySnapshot {
    base_addr: u32,
    bytes: Vec<u8>,
    #[allow(dead_code)]
    captured_ms: u64,
}

pub struct MemoryInspectorView {
    backend: DesktopBackend,
    base_addr: u32,
    write_addr: u32,
    sample_bytes: Vec<u8>,
    snapshot_a: Option<MemorySnapshot>,
    changed_mask: Vec<bool>,
    addr_input: Entity<InputState>,
    write_val_input: Entity<InputState>,
    mem_search_input: Entity<InputState>,
    mem_search_hex: bool,
    search_hits: Vec<usize>,
    show_live_watch: bool,
    elf_file_path: Option<PathBuf>,
    elf_file_mtime: Option<SystemTime>,
    elf_has_dwarf: bool,
    elf_symbols: Vec<ElfSymbolInfo>,
    elf_sym_filter: Entity<InputState>,
    watch_name_input: Entity<InputState>,
    watch_addr_input: Entity<InputState>,
    watch_write_input: Entity<InputState>,
    watch_type_idx: usize,
    watch_entries: Vec<LiveWatchEntry>,
    watch_streaming: bool,
    watch_gen: u64,
    watch_sim_tick: u64,
    is_streaming: bool,
    stream_gen: u64,
    interval_idx: usize,
    last_elapsed_ms: Option<f32>,
    last_backend: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl MemoryInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = AppConfig::load();
        // Start empty until a genuine SWD read succeeds (never fabricate 0x00 memory rows)
        let sample_bytes: Vec<u8> = Vec::new();
        let addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("基址/写地址 如 0x20000004"));
        let write_val_input = cx.new(|cx| InputState::new(window, cx).placeholder("写入值如 0x12345678"));
        let mem_search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索字节 (HEX 如 0A 0B 或 ASCII)..."));
        let elf_sym_filter = cx.new(|cx| InputState::new(window, cx).placeholder("筛选 ELF/DWARF 全局变量与结构体成员..."));
        let watch_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("变量名 (如 g_motor.rpm)"));
        let watch_addr_input = cx.new(|cx| InputState::new(window, cx).placeholder("地址 (如 0x20000100)"));
        let watch_write_input = cx.new(|cx| InputState::new(window, cx).placeholder("在线改值 (如 1500.0 或 0x10)"));

        let watch_entries: Vec<LiveWatchEntry> = cfg
            .live_watch_vars
            .iter()
            .map(|v| LiveWatchEntry {
                name: v.name.clone(),
                address: v.address as u32,
                var_type: WatchVarType::from_key(&v.var_type),
                enabled: v.enabled,
                last_value: None,
            })
            .collect();

        let sub = cx.subscribe_in(&addr_input, window, |this, input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = input.read(cx).value().to_string();
                let clean = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
                if let Ok(addr) = u32::from_str_radix(clean, 16) {
                    this.navigate_to_address(addr, window, cx);
                    this.backend.notify_info(format!("已切换至 0x{:08X}（精确写址 0x{:08X}），旧数据已清空，请点击「单次读取」", this.base_addr, this.write_addr));
                } else if !raw.trim().is_empty() {
                    this.backend.notify_error(format!("无效的十六进制地址: {}", raw));
                }
            }
        });
        let search_sub = cx.subscribe_in(&mem_search_input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Change) {
                this.run_memory_search(cx);
            }
        });

        // Background ELF file mtime auto-reload watcher (Keil/GCC rebuild auto-syncs symbol addresses!)
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let info = view
                .update(cx, |v, _| v.elf_file_path.clone().map(|p| (p, v.elf_file_mtime)))
                .ok()
                .flatten();
            let Some((elf_path, prev_mtime)) = info else {
                continue;
            };
            let check = cx
                .background_executor()
                .spawn(async move {
                    let mtime = std::fs::metadata(&elf_path).and_then(|m| m.modified()).ok()?;
                    if prev_mtime.map(|p| mtime > p).unwrap_or(false) {
                        Some((mtime, parse_elf_watch_variables(&elf_path)))
                    } else {
                        None
                    }
                })
                .await;
            if let Some((new_mtime, Ok(summary))) = check {
                let _ = view.update(cx, |v, cx| {
                    v.elf_file_mtime = Some(new_mtime);
                    v.elf_has_dwarf = summary.has_dwarf;
                    let mut by_name: HashMap<&str, u64> = HashMap::new();
                    for s in &summary.symbols {
                        by_name.insert(s.name.as_str(), s.address);
                    }
                    let mut updated_cnt = 0usize;
                    for w in &mut v.watch_entries {
                        if let Some(&new_addr) = by_name.get(w.name.as_str()) {
                            if w.address != new_addr as u32 {
                                w.address = new_addr as u32;
                                updated_cnt += 1;
                            }
                        }
                    }
                    v.elf_symbols = summary.symbols;
                    if updated_cnt > 0 {
                        v.persist_watch_vars();
                    }
                    v.backend.notify_success(format!(
                        "检测到 ELF 重新编译，已自动热重载 {} 个符号（更新 {} 个监控变量地址）",
                        v.elf_symbols.len(),
                        updated_cnt
                    ));
                    cx.notify();
                });
            }
        })
        .detach();

        Self {
            backend,
            base_addr: 0x2000_0000,
            write_addr: 0x2000_0000,
            sample_bytes,
            snapshot_a: None,
            changed_mask: Vec::new(),
            addr_input,
            write_val_input,
            mem_search_input,
            mem_search_hex: true,
            search_hits: Vec::new(),
            show_live_watch: false,
            elf_file_path: None,
            elf_file_mtime: None,
            elf_has_dwarf: false,
            elf_symbols: Vec::new(),
            elf_sym_filter,
            watch_name_input,
            watch_addr_input,
            watch_write_input,
            watch_type_idx: 4, // u32
            watch_entries,
            watch_streaming: false,
            watch_gen: 0,
            watch_sim_tick: 0,
            is_streaming: false,
            stream_gen: 0,
            interval_idx: 1, // 50ms (20Hz)
            last_elapsed_ms: None,
            last_backend: "未读取",
            _subscriptions: vec![sub, search_sub],
        }
    }

    pub fn load_elf_file_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let p_owned = path.to_path_buf();
        let backend = self.backend.clone();
        self.backend.notify_info("正在后台解析 ELF/DWARF 符号与结构体成员...");
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mtime = std::fs::metadata(&p_owned).and_then(|m| m.modified()).ok();
                    let summary = parse_elf_watch_variables(&p_owned)?;
                    Ok::<_, String>((p_owned, mtime, summary))
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok((p, mtime, summary)) => {
                        v.elf_file_path = Some(p);
                        v.elf_file_mtime = mtime;
                        v.elf_has_dwarf = summary.has_dwarf;
                        v.elf_symbols = summary.symbols;
                        v.show_live_watch = true;
                        backend.notify_success(format!(
                            "已解析 {} 个 RAM 变量（DWARF={}，展开结构体/数组成员 {} 个；已开启自动热重载）",
                            summary.total_ram_symbols,
                            if summary.has_dwarf { "是" } else { "否" },
                            summary.expanded_members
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

    fn persist_watch_vars(&self) {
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
        std::thread::spawn(move || {
            let _ = AppConfig::update(|cfg| cfg.live_watch_vars = vars);
        });
    }

    fn run_memory_search(&mut self, cx: &mut Context<Self>) {
        let q = self.mem_search_input.read(cx).value().trim().to_string();
        if q.is_empty() {
            self.search_hits.clear();
            cx.notify();
            return;
        }
        let pat = if self.mem_search_hex {
            parse_hex_bytes(&q).unwrap_or_default()
        } else {
            q.into_bytes()
        };
        self.search_hits = search_bytes_in_memory(&self.sample_bytes, &pat);
        cx.notify();
    }

    fn toggle_watch_stream(&mut self, cx: &mut Context<Self>) {
        self.watch_streaming = !self.watch_streaming;
        self.watch_gen = self.watch_gen.wrapping_add(1);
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
                let (active, targets, interval_ms, backend) = match this.update(cx, |v, _| {
                    if v.watch_gen != my_gen {
                        return (false, Vec::new(), 100, v.backend.clone());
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
                        STREAM_INTERVALS_MS[v.interval_idx],
                        v.backend.clone(),
                    )
                }) {
                    Ok(t) => t,
                    Err(_) => break,
                };
                if !active || targets.is_empty() {
                    break;
                }
                // Politely yield SWD probe while Flash / HardFault / external MCP holds exclusive slot!
                if backend.debug_probe.is_live_watch_paused() {
                    cx.background_executor().timer(Duration::from_millis(80)).await;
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
                        let sel_probe = backend.debug_probe.selected_probe_id();
                        match backend.debug_probe.read_memory_batch(&regions, 4000, sel_probe.as_deref()) {
                            Ok(blobs) => {
                                let mut decoded = Vec::with_capacity(blobs.len());
                                for ((idx, name, _, ty), raw) in targets.into_iter().zip(blobs.into_iter()) {
                                    if let Some(val) = ty.decode(&raw) {
                                        decoded.push((idx, name, val));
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
                        if !view.watch_streaming {
                            return false;
                        }
                        let (decoded, ts, err) = results;
                        if decoded.is_empty() {
                            if let Some(e) = err {
                                view.watch_streaming = false;
                                view.backend.notify_warn(format!("SWD Live Watch 已停止: {}", e));
                                cx.notify();
                                return false;
                            }
                        } else {
                            let mut pts = Vec::with_capacity(decoded.len());
                            for (idx, name, val) in decoded {
                                if let Some(entry) = view.watch_entries.get_mut(idx) {
                                    entry.last_value = Some(val);
                                }
                                pts.push(WaveformPoint {
                                    channel: format!("SWD:{}", name),
                                    value: val,
                                    timestamp_ms: ts,
                                });
                            }
                            view.backend.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                port: "swd-live-watch".into(),
                                points: pts,
                            }));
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

    fn write_watch_var_online(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.watch_entries.get(idx).cloned() else {
            return;
        };
        let raw_text = self.watch_write_input.read(cx).value().trim().to_string();
        if raw_text.is_empty() {
            self.backend.notify_warn("请先在「在线改值」输入框中填入数值（十进制/浮点或 0x 十六进制）");
            return;
        }
        let parsed_f64 = if let Some(hex_s) = raw_text.strip_prefix("0x").or_else(|| raw_text.strip_prefix("0X")) {
            u32::from_str_radix(hex_s, 16).ok().map(|v| v as f64)
        } else {
            raw_text.parse::<f64>().ok()
        };
        let Some(num) = parsed_f64 else {
            self.backend.notify_error(format!("无法解析写入值: {}", raw_text));
            return;
        };
        let bytes = match entry.var_type.encode(num) {
            Ok(b) => b,
            Err(e) => {
                self.backend.notify_error(e);
                return;
            }
        };
        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let sel_probe = backend.debug_probe.selected_probe_id();
                    backend
                        .debug_probe
                        .write_memory_bytes_for_probe(entry.address, &bytes, 4000, sel_probe.as_deref())
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                match res {
                    Ok(used) => {
                        if let Some(e) = v.watch_entries.get_mut(idx) {
                            e.last_value = Some(num);
                        }
                        v.backend.notify_success(format!(
                            "在线改写 {} [0x{:08X}] = {} ({})",
                            entry.name, entry.address, num, used
                        ));
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("在线改写 {} 失败: {}", entry.name, e));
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

    fn emit_demo_watch_sample(&mut self, cx: &mut Context<Self>) {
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
            // Explicitly prefix [SIM] so simulated samples never impersonate real SWD hardware readings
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
        self.backend.events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
            port: "SIM".into(),
            points: pts,
        }));
        self.backend.notify_info("已向「实时波形」推送 1 帧 [SIM] 仿真测试样本");
        cx.notify();
    }

    #[inline(never)]
    fn render_live_watch_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let emerald: Hsla = rgb(0x10b981).into();
        let mono = theme.mono_font_family.clone();
        let sym_q = self.elf_sym_filter.read(cx).value().to_lowercase();
        let cur_ty = WatchVarType::ALL[self.watch_type_idx % WatchVarType::ALL.len()];

        v_flex()
            .w(px(340.))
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
                    .child(div().text_xs().font_bold().text_color(cyan).child("SWD Live Watch → 实时波形"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("lw-load-elf")
                                    .xsmall()
                                    .label("载入 ELF")
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf", "out"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| v.load_elf_file_path(&p, cx));
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("lw-stream")
                                    .xsmall()
                                    .label(if self.watch_streaming { "停止推送" } else { "高频推波形" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_watch_stream(cx)));
                                if self.watch_streaming { b.danger() } else { b.primary() }
                            }),
                    ),
            )
            // Manual add variable row
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.watch_name_input).xsmall()))
                    .child(div().w(px(95.)).child(Input::new(&self.watch_addr_input).xsmall()))
                    .child(
                        Button::new("lw-ty")
                            .xsmall()
                            .label(cur_ty.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.watch_type_idx = (this.watch_type_idx + 1) % WatchVarType::ALL.len();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("lw-add")
                            .xsmall()
                            .primary()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let name = this.watch_name_input.read(cx).value().trim().to_string();
                                let raw_addr = this.watch_addr_input.read(cx).value().trim().to_string();
                                let clean = raw_addr.trim_start_matches("0x").trim_start_matches("0X");
                                if let (false, Ok(addr)) = (name.is_empty(), u32::from_str_radix(clean, 16)) {
                                    let ty = WatchVarType::ALL[this.watch_type_idx % WatchVarType::ALL.len()];
                                    this.watch_entries.push(LiveWatchEntry {
                                        name,
                                        address: addr,
                                        var_type: ty,
                                        enabled: true,
                                        last_value: None,
                                    });
                                    this.persist_watch_vars();
                                    cx.notify();
                                } else {
                                    this.backend.notify_warn("请输入变量名与十六进制地址 (如 0x20000100)");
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
                        v_flex()
                            .gap_1()
                            .children(self.watch_entries.iter().enumerate().map(|(idx, w)| {
                                h_flex()
                                    .p_1p5()
                                    .gap_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if w.enabled { emerald.opacity(0.45) } else { theme.border })
                                    .bg(theme.background)
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(div().truncate().text_xs().font_semibold().child(w.name.clone()))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .text_size(px(10.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("0x{:08X} · {}", w.address, w.var_type.label())),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .font_bold()
                                            .text_color(emerald)
                                            .child(
                                                w.last_value
                                                    .map(|v| format!("{:.2}", v))
                                                    .unwrap_or_else(|| "--".into()),
                                            ),
                                    )
                                    .child(
                                        Button::new(("lw-en", idx))
                                            .xsmall()
                                            .ghost()
                                            .label(if w.enabled { "●" } else { "○" })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(entry) = this.watch_entries.get_mut(idx) {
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
                            })),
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
            // ELF Symbol picker (when ELF loaded)
            .when(!self.elf_symbols.is_empty(), |this| {
                this.child(div().border_t_1().border_color(theme.border).pt_1().child(Input::new(&self.elf_sym_filter).xsmall()))
                    .child(
                        div()
                            .id("lw-elf-syms")
                            .h(px(130.))
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .children(
                                        self.elf_symbols
                                            .iter()
                                            .filter(|s| sym_q.is_empty() || s.name.to_lowercase().contains(&sym_q))
                                            .take(40)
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
                                                            .text_size(px(10.5))
                                                            .child(format!("{} (0x{:08X})", sym.name, sym.address)),
                                                    )
                                                    .child(
                                                        Button::new(("lw-sym-add", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("+Watch")
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.watch_entries.push(LiveWatchEntry {
                                                                    name: s_clone.name.clone(),
                                                                    address: s_clone.address as u32,
                                                                    var_type: s_clone
                                                                        .suggested_var_type
                                                                        .unwrap_or_else(|| WatchVarType::from_size_hint(s_clone.size)),
                                                                    enabled: true,
                                                                    last_value: None,
                                                                });
                                                                this.persist_watch_vars();
                                                                this.backend.notify_success(format!("已加入 Live Watch: {}", s_clone.name));
                                                                cx.notify();
                                                            })),
                                                    )
                                            }),
                                    ),
                            ),
                    )
            })
    }

    fn recompute_diff(&mut self, new_bytes: &[u8]) {
        // Only diff against snapshot_a when base_addr matches (AGENTS.md §6: never diff stale address snapshots)
        let baseline = match self.snapshot_a.as_ref() {
            Some(snap) if snap.base_addr == self.base_addr => snap.bytes.as_slice(),
            _ => &self.sample_bytes,
        };
        self.changed_mask = new_bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| baseline.get(i).copied() != Some(b))
            .collect();
    }

    fn trigger_single_read(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let addr = self.base_addr;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.debug_probe.read_memory(addr, 192, 4000) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(r) => {
                        view.recompute_diff(&r.bytes);
                        view.sample_bytes = r.bytes;
                        view.last_elapsed_ms = Some(r.elapsed_ms);
                        view.last_backend = r.backend_used;
                        view.backend.notify_success(format!(
                            "读取成功 · {} ({:.1} ms)",
                            r.backend_used, r.elapsed_ms
                        ));
                    }
                    Err(e) => {
                        view.backend.notify_warn(format!("读取失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn navigate_to_address(&mut self, addr: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.write_addr = addr;
        self.base_addr = addr & !0xF;
        // Invalidate previous address snapshot so stale data is NEVER relabeled under the new address
        self.sample_bytes.clear();
        self.changed_mask.clear();
        self.last_elapsed_ms = None;
        self.search_hits.clear();
        let formatted = format!("0x{:08X}", addr);
        self.addr_input.update(cx, |inp, cx| {
            inp.set_value(formatted, window, cx);
        });
        cx.notify();
    }

    fn trigger_write_u32(&mut self, cx: &mut Context<Self>) {
        let raw_val = self.write_val_input.read(cx).value().trim().to_string();
        let clean = raw_val.trim_start_matches("0x").trim_start_matches("0X");
        let Ok(val) = u32::from_str_radix(clean, 16) else {
            self.backend.notify_warn("请输入合法的 32-bit 十六进制值 (如 0x12345678)");
            return;
        };
        // Honor exact 4-byte aligned address typed in addr_input (instead of forcing 16-byte alignment!)
        let raw_addr = self.addr_input.read(cx).value().trim().to_string();
        let addr = if !raw_addr.is_empty() {
            let clean_a = raw_addr.trim_start_matches("0x").trim_start_matches("0X");
            match u32::from_str_radix(clean_a, 16) {
                Ok(a) => {
                    self.write_addr = a;
                    self.base_addr = a & !0xF;
                    a
                }
                Err(_) => {
                    self.backend.notify_error(format!("无效的目标写入地址: {}", raw_addr));
                    return;
                }
            }
        } else {
            self.write_addr
        };
        if addr % 4 != 0 {
            self.backend.notify_error(format!("32-bit 写入要求 4 字节对齐（当前 0x{:08X} 未对齐）", addr));
            return;
        }
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.debug_probe.write_memory_u32(addr, val, 4000) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(used) => {
                        view.backend.notify_success(format!(
                            "写入成功: [0x{:08X}] = 0x{:08X} ({})",
                            addr, val, used
                        ));
                        view.trigger_single_read(cx);
                    }
                    Err(e) => {
                        view.backend.notify_error(format!("写入失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        self.watch_entries = cfg
            .live_watch_vars
            .iter()
            .map(|v| LiveWatchEntry {
                name: v.name.clone(),
                address: v.address as u32,
                var_type: WatchVarType::from_key(&v.var_type),
                enabled: v.enabled,
                last_value: None,
            })
            .collect();
        cx.notify();
    }

    fn toggle_stream(&mut self, cx: &mut Context<Self>) {
        self.is_streaming = !self.is_streaming;
        self.stream_gen = self.stream_gen.wrapping_add(1);
        let my_gen = self.stream_gen;
        if !self.is_streaming {
            if !self.watch_streaming {
                self.backend.debug_probe.release_native_probe();
            }
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let (active, addr, interval_ms, backend) = match this.update(cx, |v, _| {
                    if v.stream_gen != my_gen {
                        return (false, v.base_addr, 100, v.backend.clone());
                    }
                    (
                        v.is_streaming,
                        v.base_addr,
                        STREAM_INTERVALS_MS[v.interval_idx],
                        v.backend.clone(),
                    )
                }) {
                    Ok(tuple) => tuple,
                    Err(_) => break,
                };
                if !active {
                    break;
                }
                if backend.debug_probe.is_live_watch_paused() {
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    continue;
                }
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let sel_probe = backend.debug_probe.selected_probe_id();
                        backend
                            .debug_probe
                            .read_memory_for_probe(addr, 192, 4000, sel_probe.as_deref())
                    })
                    .await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.is_streaming {
                            return false;
                        }
                        match res {
                            Ok(r) => {
                                view.recompute_diff(&r.bytes);
                                view.sample_bytes = r.bytes;
                                view.last_elapsed_ms = Some(r.elapsed_ms);
                                view.last_backend = r.backend_used;
                            }
                            Err(e) => {
                                view.is_streaming = false;
                                view.backend.notify_warn(format!("连续监控已暂停: {}", e));
                            }
                        }
                        cx.notify();
                        view.is_streaming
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
}

impl Render for MemoryInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let emerald: Hsla = rgb(0x10b981).into();
        let cyan: Hsla = rgb(0x06b6d4).into();
        let amber: Hsla = rgb(0xf59e0b).into();
        let mono = theme.mono_font_family.clone();
        let interval_ms = STREAM_INTERVALS_MS[self.interval_idx];
        let hz = 1000 / interval_ms;
        let mode_badge = self.backend.debug_probe.mode().short_badge();
        let diff_count = self.changed_mask.iter().filter(|&&c| c).count();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_2p5()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::BookOpen,
                        emerald,
                        "内存实时检视 · 写回 · Snapshot Diff",
                        "支持 PyOCD 常驻 Session 与 probe-rs 原生 SWD 双后端（在「设置」中切换）",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Tag::info().xsmall().child(mode_badge))
                            .when_some(self.last_elapsed_ms, |this, ms| {
                                this.child(Tag::success().xsmall().child(format!("{:.1} ms ({})", ms, self.last_backend)))
                            })
                            .child(
                                Button::new("mem-read-once")
                                    .xsmall()
                                    .label("单次读取")
                                    .on_click(cx.listener(|this, _, _, cx| this.trigger_single_read(cx))),
                            )
                            .child({
                                let b = Button::new("mem-stream")
                                    .xsmall()
                                    .label(if self.is_streaming { "停止连续监控" } else { "连续监控" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_stream(cx)));
                                if self.is_streaming { b.danger() } else { b.primary() }
                            })
                            .child(
                                Button::new("mem-interval")
                                    .xsmall()
                                    .label(format!("{}ms ({}Hz)", interval_ms, hz))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.interval_idx = (this.interval_idx + 1) % STREAM_INTERVALS_MS.len();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Address navigation + Write 32-bit + Snapshot A/B + Export .bin
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .child(div().w(px(140.)).child(Input::new(&self.addr_input).xsmall()))
                    .child(Button::new("mem-jump").xsmall().primary().label("跳转").on_click(cx.listener(|this, _, window, cx| {
                        let raw = this.addr_input.read(cx).value().to_string();
                        let clean = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
                        if let Ok(addr) = u32::from_str_radix(clean, 16) {
                            this.navigate_to_address(addr, window, cx);
                            this.backend.notify_info(format!("已切换至 0x{:08X}（精确写址 0x{:08X}），请点击「单次读取」刷新", this.base_addr, this.write_addr));
                        } else {
                            this.backend.notify_error(format!("无效的十六进制地址: {}", raw));
                        }
                    })))
                    .child(Button::new("mem-sram").xsmall().label("SRAM").on_click(cx.listener(|this, _, window, cx| {
                        this.navigate_to_address(0x2000_0000, window, cx);
                    })))
                    .child(Button::new("mem-flash").xsmall().label("Flash").on_click(cx.listener(|this, _, window, cx| {
                        this.navigate_to_address(0x0200_0000, window, cx);
                    })))
                    .child(Button::new("mem-prev").xsmall().label("-128B").on_click(cx.listener(|this, _, window, cx| {
                        let next = this.base_addr.saturating_sub(128);
                        this.navigate_to_address(next, window, cx);
                    })))
                    .child(Button::new("mem-next").xsmall().label("+128B").on_click(cx.listener(|this, _, window, cx| {
                        let next = this.base_addr.saturating_add(128);
                        this.navigate_to_address(next, window, cx);
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(div().w(px(135.)).child(Input::new(&self.write_val_input).xsmall()))
                    .child(Button::new("mem-write32").xsmall().danger().label("写入 32-bit").on_click(cx.listener(|this, _, _, cx| {
                        this.trigger_write_u32(cx);
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child({
                        let has_snap = self.snapshot_a.is_some();
                        let snap_matches_addr = self
                            .snapshot_a
                            .as_ref()
                            .map(|s| s.base_addr == self.base_addr)
                            .unwrap_or(false);
                        let b = Button::new("mem-snap-a")
                            .xsmall()
                            .disabled(!has_snap && self.sample_bytes.is_empty())
                            .label(if has_snap {
                                if snap_matches_addr {
                                    format!("快照A (Diff:{})", diff_count)
                                } else {
                                    format!("快照A @0x{:08X} (地址不同)", self.snapshot_a.as_ref().unwrap().base_addr)
                                }
                            } else {
                                "锁定快照 A".into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.snapshot_a.is_some() {
                                    this.snapshot_a = None;
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_info("已清除快照 A");
                                } else {
                                    this.snapshot_a = Some(MemorySnapshot {
                                        base_addr: this.base_addr,
                                        bytes: this.sample_bytes.clone(),
                                        captured_ms: now_ms_u64(),
                                    });
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_success(format!(
                                        "已锁定 0x{:08X} 内存为快照 A（仅同地址读取时触发 Diff）",
                                        this.base_addr
                                    ));
                                }
                                cx.notify();
                            }));
                        if has_snap { b.primary() } else { b }
                    })
                    .child(Button::new("mem-copy-hex").xsmall().ghost().disabled(self.sample_bytes.is_empty()).icon(IconName::Copy).label("复制 Hex").on_click(cx.listener(|this, _, _, cx| {
                        if this.sample_bytes.is_empty() {
                            return;
                        }
                        let mut out = String::new();
                        for (row, chunk) in this.sample_bytes.chunks(16).enumerate() {
                            let addr = this.base_addr.wrapping_add((row * 16) as u32);
                            let hex: String = chunk.iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(" ");
                            let asc: String = chunk.iter().map(|&b| if (32..=126).contains(&b) { b as char } else { '.' }).collect();
                            out.push_str(&format!("0x{:08X}: {:<47} |{}|\n", addr, hex, asc));
                        }
                        cx.write_to_clipboard(ClipboardItem::new_string(out));
                        this.backend.notify_success("已复制 16 字节对齐 Hex/ASCII 内存视图");
                    })))
                    .child(Button::new("mem-export-bin").xsmall().ghost().disabled(self.sample_bytes.is_empty()).label("导出 .bin").on_click(cx.listener(|this, _, _, cx| {
                        if this.sample_bytes.is_empty() {
                            return;
                        }
                        let data = this.sample_bytes.clone();
                        let fname = format!("mem_0x{:08X}.bin", this.base_addr);
                        let backend = this.backend.clone();
                        cx.spawn(async move |_view, cx| {
                            let saved = cx
                                .background_executor()
                                .spawn(async move {
                                    let p = rfd::FileDialog::new()
                                        .add_filter("Binary Dump", &["bin"])
                                        .set_file_name(&fname)
                                        .save_file()?;
                                    Some((p.clone(), std::fs::write(&p, &data)))
                                })
                                .await;
                            if let Some((p, res)) = saved {
                                match res {
                                    Ok(()) => backend.notify_success(format!("内存已导出至 {}", p.display())),
                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                }
                            }
                        })
                        .detach();
                    })))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(div().w(px(165.)).child(Input::new(&self.mem_search_input).xsmall()))
                    .child({
                        let b = Button::new("mem-search-mode")
                            .xsmall()
                            .label(if self.mem_search_hex { "HEX搜" } else { "ASCII搜" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mem_search_hex = !this.mem_search_hex;
                                this.run_memory_search(cx);
                            }));
                        if !self.search_hits.is_empty() { b.primary() } else { b.ghost() }
                    })
                    .when(!self.search_hits.is_empty(), |this| {
                        this.child(Tag::info().xsmall().child(format!("命中 {} 处", self.search_hits.len())))
                    })
                    .child({
                        let b = Button::new("mem-live-watch-tog")
                            .xsmall()
                            .label(if self.show_live_watch { "收起 Live Watch" } else { "ELF Live Watch → 波形" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_live_watch = !this.show_live_watch;
                                cx.notify();
                            }));
                        if self.show_live_watch { b.primary() } else { b }
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_3()
                            .gap_1()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .font_family(mono.clone())
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .pb_1()
                                    .mb_1()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .text_size(px(11.))
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .child(div().w(px(110.)).child("Address"))
                                    .child(div().flex_1().child("00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F"))
                                    .child(div().w(px(160.)).child("ASCII")),
                            )
                            .child(
                                div()
                                    .id("mem-hex-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_0p5()
                                            .when(self.sample_bytes.is_empty(), |box_el| {
                                                box_el.child(
                                                    div()
                                                        .p_6()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(format!(
                                                            "尚未读取目标内存（当前目标地址 0x{:08X}）。请连接 SWD 探针并点击右上角「单次读取」或「连续监控」。",
                                                            self.base_addr
                                                        )),
                                                )
                                            })
                                            .children(self.sample_bytes.chunks(16).enumerate().map(|(i, chunk)| {
                                                let addr = self.base_addr.wrapping_add((i as u32) * 16);
                                                let row_start = i * 16;
                                                let row_end = row_start + chunk.len();
                                                let row_changed = (0..chunk.len())
                                                    .any(|j| self.changed_mask.get(row_start + j).copied().unwrap_or(false));
                                                let row_hit = self
                                                    .search_hits
                                                    .iter()
                                                    .any(|&off| off >= row_start && off < row_end);
                                                let hex: String = chunk
                                                    .iter()
                                                    .enumerate()
                                                    .map(|(j, b)| if j == 7 { format!("{:02X}  ", b) } else { format!("{:02X} ", b) })
                                                    .collect();
                                                let ascii: String = chunk
                                                    .iter()
                                                    .map(|&b| if b.is_ascii_graphic() { b as char } else { '.' })
                                                    .collect();
                                                let first_u32 = if chunk.len() >= 4 {
                                                    Some(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                                                } else {
                                                    None
                                                };
                                                h_flex()
                                                    .id(("mem-hex-row", i))
                                                    .px_1()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .cursor_pointer()
                                                    .bg(if row_hit {
                                                        cyan.opacity(0.18)
                                                    } else if row_changed {
                                                        amber.opacity(0.12)
                                                    } else {
                                                        theme.transparent
                                                    })
                                                    .hover(|s| s.bg(theme.background))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.write_addr = addr;
                                                        this.addr_input.update(cx, |st, cx| {
                                                            st.set_value(format!("0x{:08X}", addr), window, cx);
                                                        });
                                                        if let Some(w) = first_u32 {
                                                            this.write_val_input.update(cx, |st, cx| {
                                                                st.set_value(format!("0x{:08X}", w), window, cx);
                                                            });
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .text_xs()
                                                    .child(div().w(px(110.)).font_semibold().text_color(emerald).child(format!("0x{:08X}", addr)))
                                                    .child(div().flex_1().text_color(if row_hit { cyan } else if row_changed { amber } else { theme.foreground }).child(hex))
                                                    .child(div().w(px(160.)).text_color(cyan).child(ascii))
                                            })),
                                    ),
                            ),
                    )
                    .when(self.show_live_watch, |this| {
                        this.child(self.render_live_watch_panel(cx))
                    }),
            )
    }
}

// ============================================================================
// 6. MCU Profiler (with rfd ELF symbol picker)
// ============================================================================
// 6. MCU PC Sampling Distribution Profiler (Real DWT_PCSR Sampling — Zero Fake Hotspots)
// ============================================================================
#[derive(Debug, Clone)]
struct ElfFuncRange {
    name: String,
    start: u64,
    end: u64,
}

pub struct McuProfilerView {
    backend: DesktopBackend,
    elf_file: Option<String>,
    functions: Vec<ElfFuncRange>,
    sampling: bool,
    hotspots: Vec<(String, f32, u32)>,
    total_samples: u32,
    status_note: String,
}

impl McuProfilerView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            elf_file: None,
            functions: Vec::new(),
            sampling: false,
            hotspots: Vec::new(),
            total_samples: 0,
            status_note: "尚未采集数据。加载 ELF 符号表并连接 SWD 探针后，点击「采集 500 次 PC 分布」获取真实 DWT_PCSR 统计（注：PC 分布统计不等于真实函数耗时或调用次数）。".into(),
        }
    }

    fn run_pc_sample_batch(&mut self, cx: &mut Context<Self>) {
        if self.sampling {
            return;
        }
        self.sampling = true;
        self.status_note = "正在通过 SWD DWT_PCSR (0xE000101C) 采集 500 次运行态 PC 分布...".into();
        let backend = self.backend.clone();
        let funcs = self.functions.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    backend.debug_probe.pause_live_watch("MCU PC 采样中");
                    let mut args = json!({ "count": 500 });
                    if let Some(pid) = backend.debug_probe.selected_probe_id() {
                        args["probe_id"] = json!(pid);
                    }
                    let out = backend.daemon.call_tool("sample_pc_trace", args);
                    backend.debug_probe.resume_live_watch();
                    out
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.sampling = false;
                match res {
                    Ok(val) => {
                        let mut counts: HashMap<String, u32> = HashMap::new();
                        let mut total = 0u32;
                        if let Some(arr) = val.get("pc_samples").or_else(|| val.get("samples")).and_then(|x| x.as_array()) {
                            let parse_pc_val = |v: &Value| -> Option<u64> {
                                v.as_u64().or_else(|| {
                                    v.as_str().and_then(|s| {
                                        let trimmed = s.trim();
                                        if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                                            u64::from_str_radix(hex, 16).ok()
                                        } else {
                                            trimmed.parse::<u64>().ok().or_else(|| u64::from_str_radix(trimmed, 16).ok())
                                        }
                                    })
                                })
                            };
                            for item in arr {
                                let addr_opt = item
                                    .get("pc")
                                    .and_then(parse_pc_val)
                                    .or_else(|| parse_pc_val(item));
                                if let Some(pc) = addr_opt {
                                    total += 1;
                                    let clean_pc = pc & !1u64;
                                    let label = funcs
                                        .iter()
                                        .find(|f| clean_pc >= f.start && clean_pc < f.end)
                                        .map(|f| f.name.clone())
                                        .unwrap_or_else(|| format!("0x{:08X}", clean_pc));
                                    *counts.entry(label).or_insert(0) += 1;
                                }
                            }
                        }
                        if total == 0 {
                            v.hotspots.clear();
                            v.total_samples = 0;
                            v.status_note = format!("采样返回 0 个有效 PC 点（原始响应: {}）", val);
                        } else {
                            let mut rows: Vec<(String, f32, u32)> = counts
                                .into_iter()
                                .map(|(name, hits)| (name, (hits as f32 / total as f32) * 100.0, hits))
                                .collect();
                            rows.sort_by(|a, b| b.2.cmp(&a.2));
                            rows.truncate(25);
                            v.hotspots = rows;
                            v.total_samples = total;
                            v.status_note = format!("已完成 {} 次运行态 DWT_PCSR 采样（仅代表 PC 分布统计，非函数耗时）。", total);
                            v.backend.notify_success(format!("完成 {} 次真实 PC 分布采样", total));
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
}

impl Render for McuProfilerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let amber: Hsla = rgb(0xf59e0b).into();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(section_header(
                        IconName::Map,
                        amber,
                        "MCU PC 采样热点剖析",
                        "基于 SWD DWT_PCSR 的运行态 PC 采样分布统计（注：不等于精确函数耗时或调用次数）",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(self.elf_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(format!("{} ({} funcs)", f, self.functions.len())))
                            })
                            .child(
                                Button::new("prof-elf")
                                    .small()
                                    .label("加载 ELF 符号表")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf"])
                                                        .pick_file()
                                                })
                                                .await;
                                            if let Some(p) = picked {
                                                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("app.elf").to_string();
                                                let p_str = p.display().to_string();
                                                let parsed = cx
                                                    .background_executor()
                                                    .spawn(async move {
                                                        hil_runtime::symbols::dispatch(
                                                            "parse_firmware_functions",
                                                            &json!({ "file_path": p_str, "max_results": 2000 }),
                                                        )
                                                    })
                                                    .await;
                                                let _ = view.update(cx, |v, cx| {
                                                    match parsed {
                                                        Ok(val) => {
                                                            let mut funcs = Vec::new();
                                                            if let Some(arr) = val.get("functions").and_then(|x| x.as_array()) {
                                                                for f in arr {
                                                                    let fname = f.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                                                    let addr = f
                                                                        .get("raw_address")
                                                                        .and_then(|x| x.as_u64())
                                                                        .or_else(|| f.get("address").and_then(|x| x.as_u64()))
                                                                        .or_else(|| {
                                                                            f.get("address")
                                                                                .and_then(|x| x.as_str())
                                                                                .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok())
                                                                        })
                                                                        .unwrap_or(0)
                                                                        & !1u64;
                                                                    let sz = f.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
                                                                    if !fname.is_empty() && addr > 0 && sz > 0 {
                                                                        funcs.push(ElfFuncRange { name: fname, start: addr, end: addr + sz });
                                                                    }
                                                                }
                                                            }
                                                            v.elf_file = Some(name.clone());
                                                            v.functions = funcs;
                                                            backend.notify_success(format!("已真实解析 {} 共 {} 个函数符号", name, v.functions.len()));
                                                        }
                                                        Err(e) => {
                                                            backend.notify_error(format!("解析 ELF 函数表失败: {}", e));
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
                                Button::new("prof-toggle")
                                    .small()
                                    .primary()
                                    .disabled(self.sampling)
                                    .label(if self.sampling { "采集中..." } else { "采集 500 次 PC 分布" })
                                    .on_click(cx.listener(|this, _, _, cx| this.run_pc_sample_batch(cx))),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("prof-hotspots-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().text_xs().text_color(theme.muted_foreground).child(self.status_note.clone()))
                    .children(self.hotspots.iter().map(|(func, pct, hits)| {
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
                                    .text_xs()
                                    .child(div().font_family(theme.mono_font_family.clone()).font_semibold().child(func.clone()))
                                    .child(
                                        h_flex()
                                            .gap_3()
                                            .child(div().text_color(theme.muted_foreground).child(format!("{} samples", hits)))
                                            .child(div().font_bold().text_color(amber).child(format!("{:.1}%", pct))),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.border)
                                    .overflow_hidden()
                                    .child(div().h_full().w(gpui::relative(*pct / 100.0)).bg(amber)),
                            )
                    })),
            )
    }
}
