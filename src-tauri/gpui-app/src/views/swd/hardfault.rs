use super::common::{section_header, workspace_context_tags};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    decode_cortex_m_exception_frame, CortexMExceptionFrame, DesktopBackend,
};
use serde_json::{json, Value};
use std::path::PathBuf;

/// ARMv7-M (`0xFFFFFFxx`) and ARMv8-M TrustZone (`0xFFxxxxxx` / `0xFExxxxxx`, Cortex-M23/M33/ING20xx)
/// EXC_RETURN check matching `hil_desktop_core::decode_cortex_m_exception_frame`.
pub fn is_valid_cortex_m_exc_return(lr: u32) -> bool {
    (lr & 0xF000_0000) == 0xF000_0000
}

pub fn decode_scb_fault_flags(cfsr: u32, hfsr: u32) -> Vec<(&'static str, bool)> {
    vec![
        // BusFault (CFSR[15:8])
        ("PRECISERR", (cfsr & (1 << 9)) != 0),
        ("IMPRECISERR", (cfsr & (1 << 10)) != 0),
        ("BFARVALID", (cfsr & (1 << 15)) != 0),
        ("STKERR", (cfsr & (1 << 12)) != 0),
        ("UNSTKERR", (cfsr & (1 << 11)) != 0),
        ("IBUSERR", (cfsr & (1 << 8)) != 0),
        // MemManage (CFSR[7:0])
        ("MMARVALID", (cfsr & (1 << 7)) != 0),
        ("DACCVIOL", (cfsr & (1 << 1)) != 0),
        ("IACCVIOL", (cfsr & (1 << 0)) != 0),
        ("MSTKERR", (cfsr & (1 << 4)) != 0),
        // UsageFault (CFSR[31:16])
        ("UNDEFINSTR", (cfsr & (1 << 16)) != 0),
        ("INVSTATE", (cfsr & (1 << 17)) != 0),
        ("INVPC", (cfsr & (1 << 18)) != 0),
        ("NOCP", (cfsr & (1 << 19)) != 0),
        ("UNALIGNED", (cfsr & (1 << 24)) != 0),
        ("DIVBYZERO", (cfsr & (1 << 25)) != 0),
        // HardFault Status (HFSR)
        ("FORCED", (hfsr & (1 << 30)) != 0),
        ("VECTTBL", (hfsr & (1 << 1)) != 0),
    ]
}

pub struct HardFaultInspectorView {
    backend: DesktopBackend,
    report: String,
    core_regs: Vec<(String, String)>,
    scb_flags: Vec<(&'static str, bool)>,
    addr_summary_label: String,
    local_axf_override: Option<PathBuf>,
    unwound_frame: Option<CortexMExceptionFrame>,
    busy: bool,
}

impl HardFaultInspectorView {
    pub fn new(backend: DesktopBackend) -> Self {
        Self {
            backend,
            report: "尚未抓取目标 MCU 现场。点击右上角「一键抓取并诊断」将在同一把独占探针锁内挂起核心、读取真实 R0-R12/SP/LR/PC/xPSR 与完整 SCB CFSR/HFSR/BFAR/MMFAR，并复用全局共享 ELF 缓存执行 ARMv7-M/ARMv8-M 异常栈帧回溯与源码定位。".into(),
            core_regs: [
                "R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9", "R10", "R11", "R12",
                "SP", "LR", "PC", "xPSR", "MSP", "PSP",
            ]
            .into_iter()
            .map(|k| (k.to_string(), "--".to_string()))
            .collect(),
            scb_flags: decode_scb_fault_flags(0, 0),
            addr_summary_label: "BFAR: -- | MMFAR: -- | CFSR: 0x00000000".into(),
            local_axf_override: None,
            unwound_frame: None,
            busy: false,
        }
    }

    fn effective_elf_path(&self) -> Option<PathBuf> {
        self.local_axf_override
            .clone()
            .or_else(|| self.backend.workspace.elf_path())
    }

    fn parse_hex_u32(s: &str) -> Option<u32> {
        let clean = s.trim().trim_start_matches("0x").trim_start_matches("0X");
        u32::from_str_radix(clean, 16).ok()
    }

    fn extract_reg_section<'a>(
        v: &'a Value,
        key: &str,
    ) -> Option<&'a serde_json::Map<String, Value>> {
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
        let get_reg_u32 = |name: &str| -> u32 {
            fault_regs
                .and_then(|f| {
                    f.get(name).and_then(|x| {
                        x.as_str()
                            .and_then(Self::parse_hex_u32)
                            .or_else(|| x.as_u64().map(|n| n as u32))
                    })
                })
                .unwrap_or(0)
        };
        let get_reg_str = |name: &str| -> String {
            fault_regs
                .and_then(|f| {
                    f.get(name).and_then(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .or_else(|| x.as_u64().map(|n| format!("0x{:08X}", n as u32)))
                    })
                })
                .unwrap_or_else(|| "N/A".into())
        };

        let cfsr = get_reg_u32("CFSR");
        let hfsr = get_reg_u32("HFSR");
        let bfar_str = get_reg_str("BFAR");
        let mmfar_str = get_reg_str("MMFAR");
        self.addr_summary_label = format!(
            "BFAR: {} | MMFAR: {} | CFSR: 0x{:08X} | HFSR: 0x{:08X}",
            bfar_str, mmfar_str, cfsr, hfsr
        );
        self.scb_flags = decode_scb_fault_flags(cfsr, hfsr);
        self.unwound_frame = unwound;
    }

    fn run_capture(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let backend = self.backend.clone();
        let axf = self.effective_elf_path();
        let ws = self.backend.workspace.snapshot();
        self.report = "正在独占保护下通过 SWD 抓取 HardFault 现场与异常栈帧...".into();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let elf_artifact = axf
                        .as_ref()
                        .and_then(|p| backend.workspace.load_or_get_elf(p).ok());
                    let axf_str = axf.as_ref().map(|p| p.display().to_string());

                    // Hold ONE unified RAII exclusive guard across BOTH `diagnose_hardfault` AND stack readback!
                    let (diag, stack_read_res) = {
                        let _guard = backend
                            .debug_probe
                            .enter_exclusive_operation("HardFault 现场与异常栈抓取中");
                        let mut args = json!({
                            "frequency": (ws.swd_clock_khz as u64) * 1000,
                        });
                        if let Some(ref pid) = ws.selected_probe_id {
                            args["probe_id"] = json!(pid);
                        }
                        if !ws.target_mcu.trim().is_empty() {
                            args["target_override"] = json!(ws.target_mcu);
                        }
                        if let Some(ref pack) = ws.pack_path {
                            args["pack_path"] = json!(pack.display().to_string());
                        }
                        if let Some(ref p) = axf_str {
                            args["axf_path"] = json!(p);
                        }
                        let diag = backend.daemon.call_tool("diagnose_hardfault", args)?;

                        let mut stack_info: Option<(u32, u32, u32, Result<Vec<u8>, String>)> = None;
                        if let Some(regs) = Self::extract_reg_section(&diag, "core_registers") {
                            let lr = regs.get("LR").and_then(|x| {
                                x.as_str()
                                    .and_then(Self::parse_hex_u32)
                                    .or_else(|| x.as_u64().map(|n| n as u32))
                            });
                            let msp = regs.get("MSP").and_then(|x| {
                                x.as_str()
                                    .and_then(Self::parse_hex_u32)
                                    .or_else(|| x.as_u64().map(|n| n as u32))
                            });
                            let psp = regs.get("PSP").and_then(|x| {
                                x.as_str()
                                    .and_then(Self::parse_hex_u32)
                                    .or_else(|| x.as_u64().map(|n| n as u32))
                            });
                            if let (Some(lr_v), Some(msp_v), Some(psp_v)) = (lr, msp, psp) {
                                if is_valid_cortex_m_exc_return(lr_v) {
                                    let sp_to_read = if (lr_v & 0x04) != 0 { psp_v } else { msp_v };
                                    if sp_to_read % 4 == 0 && sp_to_read < 0xE000_0000 {
                                        // Read stack frame via same PyOCD daemon session inside the same exclusive lock!
                                        let mut r_args = json!({
                                            "address": format!("0x{:08X}", sp_to_read),
                                            "count": 32,
                                            "compact": true,
                                            "frequency": (ws.swd_clock_khz as u64) * 1000,
                                        });
                                        if let Some(ref pid) = ws.selected_probe_id {
                                            r_args["probe_id"] = json!(pid);
                                        }
                                        let s_bytes = backend
                                            .daemon
                                            .call_tool("read_memory", r_args)
                                            .and_then(|resp| {
                                                extract_daemon_mem_bytes(&resp, 32)
                                            });
                                        stack_info = Some((lr_v, msp_v, psp_v, s_bytes));
                                    }
                                }
                            }
                        }
                        (diag, stack_info)
                    };

                    let mut unwound: Option<CortexMExceptionFrame> = None;
                    let mut unwind_warn = String::new();
                    if let Some((lr_v, msp_v, psp_v, s_res)) = stack_read_res {
                        match s_res {
                            Ok(bytes) => {
                                let elf_slice = elf_artifact.as_ref().map(|a| a.raw_bytes.as_ref());
                                match decode_cortex_m_exception_frame(
                                    lr_v, msp_v, psp_v, &bytes, elf_slice,
                                ) {
                                    Ok(frame) => unwound = Some(frame),
                                    Err(e) => unwind_warn = format!("异常栈帧解码提示: {}\n", e),
                                }
                            }
                            Err(e) => {
                                unwind_warn = format!("读取异常栈帧 (SP) 失败: {}\n", e);
                            }
                        }
                    }

                    let mut extra_loc = unwind_warn;
                    if let (Some(art), Some(pc_u32)) = (
                        elf_artifact.as_ref(),
                        Self::extract_reg_section(&diag, "core_registers")
                            .and_then(|r| r.get("PC"))
                            .and_then(|x| {
                                x.as_str()
                                    .and_then(Self::parse_hex_u32)
                                    .or_else(|| x.as_u64().map(|n| n as u32))
                            }),
                    ) {
                        if let Ok(loc) = art.resolve_address(pc_u32 as u64) {
                            extra_loc.push_str(&format!(
                                "当前 PC 源码定位: {} @ {}:{}\n",
                                loc.function.unwrap_or_else(|| "unknown".into()),
                                loc.file.unwrap_or_else(|| "?".into()),
                                loc.line.map(|l| l.to_string()).unwrap_or_else(|| "?".into())
                            ));
                        }
                    }
                    Ok::<(Value, Option<CortexMExceptionFrame>, String), String>((
                        diag, unwound, extra_loc,
                    ))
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
                            let fmt_loc = |l: &hil_desktop_core::ElfAddressLocation| {
                                format!(
                                    "{} ({}:{})",
                                    l.function.as_deref().unwrap_or("?"),
                                    l.file.as_deref().unwrap_or("?"),
                                    l.line.unwrap_or(0)
                                )
                            };
                            let pc_src = f
                                .pc_location
                                .as_ref()
                                .map(fmt_loc)
                                .unwrap_or_else(|| "未关联 ELF 调试信息".into());
                            let lr_src = f
                                .lr_location
                                .as_ref()
                                .map(fmt_loc)
                                .unwrap_or_else(|| "未关联 ELF 调试信息".into());
                            text.push_str(&format!(
                                "=== Cortex-M 异常栈帧自动回溯 (EXC_RETURN=0x{:08X}, {}, FPU={}) ===\n\
                                 Stacked PC = 0x{:08X} -> {}\n\
                                 Stacked LR = 0x{:08X} -> {}\n\
                                 R0=0x{:08X} R1=0x{:08X} R2=0x{:08X} R3=0x{:08X} R12=0x{:08X} xPSR=0x{:08X}\n\n",
                                f.exc_return,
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
                        v.backend.notify_success("HardFault 现场抓取与异常栈解析完成");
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

    #[cfg(test)]
    pub fn test_apply_fault_and_verify(&mut self, cx: &mut Context<Self>) -> (usize, String) {
        let diag = json!({
            "raw_dump": {
                "core_registers": {
                    "R0": "0x00000001", "SP": "0x20003FC0",
                    "LR": "0xFFFFFFF9", "PC": "0x02001234", "xPSR": "0x61000000"
                },
                "fault_registers": {
                    "CFSR": "0x00018200",
                    "HFSR": "0x40000000",
                    "BFAR": "0xDEAD0004",
                    "MMFAR": "0x00000000"
                }
            }
        });
        let frame = CortexMExceptionFrame {
            exc_return: 0xFFFF_FFF9,
            used_psp: false,
            has_fpu_frame: false,
            frame_sp: 0x2000_3FC0,
            r0: 1,
            r1: 2,
            r2: 3,
            r3: 4,
            r12: 5,
            stacked_lr: 0x0200_1101,
            stacked_pc: 0x0200_1234,
            xpsr: 0x6100_0000,
            pc_location: Some(hil_desktop_core::ElfAddressLocation {
                address: 0x0200_1234,
                function: Some("ble_radio_isr".into()),
                file: Some("src/ble_radio.c".into()),
                line: Some(142),
            }),
            lr_location: Some(hil_desktop_core::ElfAddressLocation {
                address: 0x0200_1101,
                function: Some("main_loop".into()),
                file: Some("src/main.c".into()),
                line: Some(88),
            }),
        };
        self.apply_real_diagnosis(&diag, Some(frame));
        self.report = "HardFault BusFault PRECISERR @ 0x02001234 (BFAR=0xDEAD0004)".into();
        let active_flags = self.scb_flags.iter().filter(|(_, on)| *on).count();
        cx.notify();
        (active_flags, self.addr_summary_label.clone())
    }
}

fn extract_daemon_mem_bytes(resp: &Value, expected: usize) -> Result<Vec<u8>, String> {
    let obj = resp.get("result").unwrap_or(resp);
    if let Some(arr) = obj.get("bytes").and_then(|v| v.as_array()) {
        let mut out = Vec::with_capacity(arr.len());
        for b in arr {
            out.push(b.as_u64().ok_or("非法字节")? as u8);
        }
        return Ok(out);
    }
    if let Some(b64) = obj.get("bytes_b64").and_then(|v| v.as_str()) {
        return decode_base64_simple(b64);
    }
    Err(format!("未能从 read_memory 解出 {} 字节: {}", expected, resp))
}

fn decode_base64_simple(s: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        if chunk.len() < 4 {
            break;
        }
        let a = val(chunk[0]).ok_or("非法 Base64")?;
        let b = val(chunk[1]).ok_or("非法 Base64")?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).ok_or("非法 Base64")?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).ok_or("非法 Base64")?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

impl Render for HardFaultInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let rose = sem.danger;
        let amber = sem.warning;
        let eff_elf = self.effective_elf_path();
        let elf_label = eff_elf
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(|n| format!("ELF: {}", n))
            .unwrap_or_else(|| "关联 ELF 源码定位".into());

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(section_header(
                        IconName::TriangleAlert,
                        rose,
                        "ARM Cortex-M HardFault 智能现场诊断",
                        "支持 ARMv7-M & ARMv8-M 异常栈回溯 · 全套 CFSR/HFSR/MMFAR/BFAR 解码 · 共享 ELF 缓存",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(workspace_context_tags(&self.backend))
                            .child(
                                Button::new("hf-elf-pick")
                                    .small()
                                    .label(elf_label)
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter("ELF / AXF", &["elf", "axf", "out"])
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    let backend = v.backend.clone();
                                                    let p_c = p.clone();
                                                    v.local_axf_override = Some(p);
                                                    cx.background_executor()
                                                        .spawn(async move {
                                                            let _ = backend.workspace.load_or_get_elf(&p_c);
                                                        })
                                                        .detach();
                                                    v.backend.notify_success("已关联并共享 ELF/AXF 符号缓存");
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("hf-copy")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制报告")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            this.report.clone(),
                                        ));
                                        this.backend.notify_success("已复制 HardFault 诊断报告");
                                    })),
                            )
                            .child(
                                Button::new("hf-diag")
                                    .small()
                                    .danger()
                                    .disabled(self.busy)
                                    .label(if self.busy { "抓取中..." } else { "一键抓取并诊断" })
                                    .on_click(cx.listener(|this, _, _, cx| this.run_capture(cx))),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .child("SCB 故障状态位 (BusFault / MemManage / UsageFault / HardFault):"),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .when_some(self.unwound_frame.as_ref(), |el, f| {
                                        el.child(Tag::danger().xsmall().child(format!(
                                            "Stacked PC: 0x{:08X} ({})",
                                            f.stacked_pc,
                                            if f.used_psp { "PSP" } else { "MSP" }
                                        )))
                                    })
                                    .child(Tag::warning().xsmall().child(self.addr_summary_label.clone())),
                            ),
                    )
                    .child(
                        h_flex().gap_1p5().flex_wrap().children(
                            self.scb_flags.iter().map(|(flag, active)| {
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if *active { rose } else { theme.border })
                                    .bg(if *active {
                                        rose.opacity(0.18)
                                    } else {
                                        theme.background
                                    })
                                    .text_size(rem_px(10.5))
                                    .font_semibold()
                                    .text_color(if *active { rose } else { theme.muted_foreground })
                                    .child(*flag)
                            }),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(self.core_regs.iter().map(|(k, v)| {
                        let highlight = k == "PC" || k == "LR";
                        v_flex()
                            .w(rem_px(142.))
                            .p_2()
                            .gap_0p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(if highlight {
                                rose.opacity(0.6)
                            } else {
                                theme.border
                            })
                            .bg(theme.secondary)
                            .child(
                                div()
                                    .text_size(rem_px(10.5))
                                    .text_color(theme.muted_foreground)
                                    .child(k.clone()),
                            )
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .font_bold()
                                    .text_color(if highlight { rose } else { amber })
                                    .child(v.clone()),
                            )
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
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(rose)
                                    .child("崩溃现场与异常栈回溯报告"),
                            )
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .child(self.report.clone()),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_both_armv7m_and_armv8m_exc_return_and_decodes_fault_bits() {
        assert!(is_valid_cortex_m_exc_return(0xFFFF_FFFD)); // ARMv7-M Thread PSP
        assert!(is_valid_cortex_m_exc_return(0xFFFF_FFE9)); // ARMv7-M Handler MSP + FPU
        assert!(is_valid_cortex_m_exc_return(0xFF00_00BC)); // ARMv8-M Non-Secure TrustZone
        assert!(is_valid_cortex_m_exc_return(0xFEFF_FFFD)); // ARMv8-M Secure
        assert!(!is_valid_cortex_m_exc_return(0x0800_1235));

        let flags = decode_scb_fault_flags((1 << 16) | (1 << 19) | (1 << 12) | (1 << 7), 1 << 30);
        let is_on = |name: &str| flags.iter().find(|(n, _)| *n == name).unwrap().1;
        assert!(is_on("UNDEFINSTR"));
        assert!(is_on("NOCP"));
        assert!(is_on("STKERR"));
        assert!(is_on("MMARVALID"));
        assert!(is_on("FORCED"));
    }
}
