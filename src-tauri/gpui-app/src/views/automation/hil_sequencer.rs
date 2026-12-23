use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _,
    StyledExt as _,
};
use hil_desktop_core::{checksum::parse_hex_bytes, DesktopBackend, SwdFlashOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

static YAML_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Ready,
    Running,
    Pass,
    Fail,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HilStep {
    pub title: String,
    pub action: String,
    #[serde(default)]
    pub param: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip)]
    status: Option<StepStatus>,
}

fn default_true() -> bool {
    true
}

impl HilStep {
    pub fn new(title: &str, action: &str, param: &str) -> Self {
        Self {
            title: title.to_string(),
            action: action.to_string(),
            param: param.to_string(),
            enabled: true,
            status: Some(StepStatus::Ready),
        }
    }

    fn effective_status(&self) -> StepStatus {
        self.status.unwrap_or(StepStatus::Ready)
    }
}

#[derive(Debug, Clone)]
pub struct ParsedHilPlan {
    pub name: Option<String>,
    pub stop_on_error: Option<bool>,
    pub steps: Vec<HilStep>,
}

const STEP_TEMPLATES: [(&str, &str, &str); 14] = [
    ("swd.list_probes", "扫描 SWD 调试探针", ""),
    ("swd.flash", "SWD 烧录固件镜像 (路径[@0x基址])", "firmware/app.bin"),
    ("swd.read_mem", "读取内存断言 (地址:长度[=期望HEX])", "0x20000000:4=0x20008000"),
    ("swd.write_mem", "原子写入内存 (地址=值[:1|2|4|8])", "0x20000000=0x12345678:4"),
    ("swd.check_hardfault", "断言 MCU 未触发 HardFault (CFSR/HFSR==0)", ""),
    ("swd.reset", "触发硬件复位 (Reset)", "halt=false"),
    ("serial.send", "发送串口指令 (需先打开串口)", "AT+VER\\r\\n"),
    ("serial.expect", "等待串口回复匹配 (文本|超时ms)", "OK|2000"),
    ("serial.send_and_expect", "原子发送并等待匹配 (命令|期望|超时ms)", "AT+VER\\r\\n|OK|2000"),
    ("ble.scan_assert", "BLE 无线广播扫描断言 (关键字|最低RSSI|超时ms)", "ING_BLE|-80|5000"),
    ("ble.gatt_write", "BLE GATT 写入特征 (SvcUUID|CharUUID|HEX[|no_rsp])", "6e400001-b5a3-f393-e0a9-e50e24dcca9e|6e400002-b5a3-f393-e0a9-e50e24dcca9e|01 02"),
    ("ble.gatt_expect_notify", "BLE 等待 GATT Notify (UUID片段|期望HEX或文本|超时ms)", "FFE1|OK|3000"),
    ("delay_ms", "硬件稳定等待延时", "200"),
    ("report.summary", "汇总自动化测试结果", "junit+md"),
];

const KNOWN_ACTIONS: &[&str] = &[
    "validate_hiltest",
    "swd.list_probes",
    "swd.flash",
    "flash_firmware",
    "swd.read_mem",
    "read_mem",
    "swd.write_mem",
    "write_mem",
    "swd.check_hardfault",
    "check_hardfault",
    "swd.reset",
    "reset_target",
    "serial.send",
    "serial.expect",
    "serial.send_and_expect",
    "ble.scan_assert",
    "ble.gatt_write",
    "ble.gatt_expect_notify",
    "delay_ms",
    "report.summary",
];

fn parse_hex_u32(s: &str) -> Result<u32, String> {
    let clean = s.trim().replace('_', "");
    let hex = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
        .unwrap_or(&clean);
    if hex.is_empty() {
        return Err("十六进制地址不能为空".into());
    }
    u32::from_str_radix(hex, 16).map_err(|_| format!("非法 32 位十六进制值: `{}`", s))
}

fn parse_u64_flexible(s: &str) -> Result<u64, String> {
    let clean = s.trim().replace('_', "");
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| format!("非法十六进制数值: `{}`", s))
    } else {
        clean
            .parse::<u64>()
            .map_err(|_| format!("非法整数数值: `{}`", s))
    }
}

/// Serialize plan using YAML 1.2 JSON-escaped scalars (100% round-trip safe with `serde_yaml` & `.hiltest.yaml`).
pub fn serialize_plan_yaml(plan_name: &str, stop_on_error: bool, steps: &[HilStep]) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    let mut out = format!(
        "schema_version: 1\nname: {}\nstop_on_error: {}\nsteps:\n",
        q(plan_name),
        stop_on_error
    );
    for s in steps {
        out.push_str(&format!(
            "  - title: {}\n    action: {}\n    param: {}\n    enabled: {}\n",
            q(&s.title),
            q(&s.action),
            q(&s.param),
            s.enabled
        ));
    }
    out
}

fn extract_plan_from_value(val: &Value) -> Result<ParsedHilPlan, String> {
    let (name, stop_on_error, arr) = if let Some(a) = val.as_array() {
        (None, None, a)
    } else if let Some(obj) = val.as_object() {
        let n = obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let soe = obj
            .get("stop_on_error")
            .or_else(|| obj.get("fail_fast"))
            .and_then(|v| v.as_bool());
        let a = obj
            .get("steps")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "YAML/JSON 计划缺少 `steps` 列表".to_string())?;
        (n, soe, a)
    } else {
        return Err("无效的 HIL 计划文档结构".into());
    };

    let mut steps = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("Step #{} 不是有效的键值对象", idx + 1))?;
        let title = obj
            .get("title")
            .or_else(|| obj.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("未命名步骤")
            .to_string();
        let action = obj
            .get("action")
            .or_else(|| obj.get("tool"))
            .or_else(|| obj.get("cmd"))
            .or_else(|| obj.get("type"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("Step #{} (`{}`) 缺少 `action` 字段", idx + 1, title))?
            .to_string();
        let param = match obj.get("param").or_else(|| obj.get("args")) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let enabled = obj
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        steps.push(HilStep {
            title,
            action,
            param,
            enabled,
            status: Some(StepStatus::Ready),
        });
    }
    if steps.is_empty() {
        return Err("HIL 测试计划中不包含任何步骤".into());
    }
    Ok(ParsedHilPlan {
        name,
        stop_on_error,
        steps,
    })
}

pub fn parse_plan_document_path(path: &Path) -> Result<ParsedHilPlan, String> {
    let val = hil_runtime::config::read_document(path)?;
    extract_plan_from_value(&val)
}

pub fn parse_plan_yaml_or_json_str(content: &str) -> Result<ParsedHilPlan, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("计划内容为空".into());
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<Value>(trimmed).is_ok()
    {
        let v: Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
        return extract_plan_from_value(&v);
    }
    let seq = YAML_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!(
        "ai_hil_plan_parse_{}_{}.yaml",
        std::process::id(),
        seq
    ));
    fs::write(&tmp, trimmed.as_bytes()).map_err(|e| format!("创建临时 YAML 失败: {}", e))?;
    let res = hil_runtime::config::read_document(&tmp);
    let _ = fs::remove_file(&tmp);
    extract_plan_from_value(&res?)
}

/// Adjust a step cursor (`next_cursor` or `editing_step_idx`) when two adjacent steps `(a, b)` swap.
pub fn sync_cursor_on_swap(cursor: usize, a: usize, b: usize) -> usize {
    if cursor == a {
        b
    } else if cursor == b {
        a
    } else {
        cursor
    }
}

pub struct HilTestSequencerView {
    backend: DesktopBackend,
    plan_name: String,
    stop_on_error: bool,
    steps: Vec<HilStep>,
    next_cursor: usize,
    editing_step_idx: Option<usize>,
    running: bool,
    stopping: bool,
    target_port: Option<String>,
    run_gen: u64,
    cancel_flag: Arc<AtomicBool>,
    new_title_input: Entity<InputState>,
    new_param_input: Entity<InputState>,
    selected_template_idx: usize,
    tpl_select: Entity<SelectState<Vec<String>>>,
    exec_logs: Vec<String>,
    _subscriptions: Vec<Subscription>,
}

impl HilTestSequencerView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let new_title_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("步骤名称 (如: 烧录并校验 Boot)"));
        let new_param_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("参数 (如: 0x20000000:4=0x20008000 或 app.bin)")
        });
        let tpl_items: Vec<String> = STEP_TEMPLATES
            .iter()
            .map(|(act, _, _)| (*act).to_string())
            .collect();
        let tpl_select = cx.new(|cx| {
            SelectState::new(tpl_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let tpl_sub = cx.subscribe_in(
            &tpl_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = STEP_TEMPLATES
                        .iter()
                        .position(|(act, _, _)| *act == chosen.as_str())
                    {
                        this.selected_template_idx = pos;
                        cx.notify();
                    }
                }
            },
        );

        Self {
            backend,
            plan_name: "ingchips_hil_default.hiltest.yaml".into(),
            stop_on_error: true,
            steps: vec![
                HilStep::new("校验 HIL 测试计划完整性", "validate_hiltest", "strict=true"),
                HilStep::new("扫描在线 DAPLink / J-Link 探针", "swd.list_probes", ""),
                HilStep::new("读取目标芯片 SRAM 起始字", "swd.read_mem", "0x20000000:16"),
                HilStep::new("检查 MCU 未触发 HardFault", "swd.check_hardfault", ""),
                HilStep::new("硬件稳定等待 150ms", "delay_ms", "150"),
                HilStep::new("汇总测试报告与通过率", "report.summary", "markdown"),
            ],
            next_cursor: 0,
            editing_step_idx: None,
            running: false,
            stopping: false,
            target_port: None,
            run_gen: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            new_title_input,
            new_param_input,
            selected_template_idx: 0,
            tpl_select,
            exec_logs: vec![
                "[READY] HIL 自动化编排器就绪。已升级标准 serde_yaml 解析、烧录/写内存/HardFault 断言、原地步骤编辑与 Fail-Fast。".into(),
            ],
            _subscriptions: vec![tpl_sub],
        }
    }

    pub fn load_plan_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.running {
            self.backend.notify_warn("序列正在运行，请先停止后再导入计划");
            return;
        }
        match parse_plan_document_path(path) {
            Ok(parsed) => {
                self.plan_name = parsed.name.unwrap_or_else(|| {
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("imported.hiltest.yaml")
                        .to_string()
                });
                if let Some(soe) = parsed.stop_on_error {
                    self.stop_on_error = soe;
                }
                self.steps = parsed.steps;
                self.next_cursor = 0;
                self.editing_step_idx = None;
                let msg = format!(
                    "已通过 serde_yaml 标准加载计划 `{}` ({} 步, Fail-Fast={})",
                    self.plan_name,
                    self.steps.len(),
                    self.stop_on_error
                );
                self.push_exec_log(format!("[LOAD] {}", msg));
                self.backend.notify_success(msg);
            }
            Err(e) => {
                self.push_exec_log(format!("[ERR] {}", e));
                self.backend.notify_error(e);
            }
        }
        cx.notify();
    }

    fn push_exec_log(&mut self, line: String) {
        self.exec_logs.push(line);
        if self.exec_logs.len() > 2000 {
            let drain = self.exec_logs.len() - 2000;
            self.exec_logs.drain(0..drain);
        }
    }

    fn begin_edit_step(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || idx >= self.steps.len() {
            return;
        }
        let step = self.steps[idx].clone();
        if let Some(tpl_pos) = STEP_TEMPLATES
            .iter()
            .position(|(act, _, _)| *act == step.action)
        {
            self.selected_template_idx = tpl_pos;
        }
        self.editing_step_idx = Some(idx);
        self.new_title_input
            .update(cx, |inp, cx| inp.set_value(step.title, window, cx));
        self.new_param_input
            .update(cx, |inp, cx| inp.set_value(step.param, window, cx));
        cx.notify();
    }

    fn cancel_edit_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_step_idx = None;
        self.new_title_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.new_param_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        cx.notify();
    }

    fn build_markdown_report(&self) -> String {
        let pass = self
            .steps
            .iter()
            .filter(|s| s.effective_status() == StepStatus::Pass)
            .count();
        let fail = self
            .steps
            .iter()
            .filter(|s| s.effective_status() == StepStatus::Fail)
            .count();
        let skip = self
            .steps
            .iter()
            .filter(|s| matches!(s.effective_status(), StepStatus::Skipped | StepStatus::Ready))
            .count();
        let mut out = format!(
            "# HIL Test Report: {}\n\n- Total: {}\n- Pass: {}\n- Fail: {}\n- Skipped/Not Run: {}\n- Fail-Fast: {}\n\n| # | Step | Action | Param | Status |\n|---|---|---|---|---|\n",
            self.plan_name,
            self.steps.len(),
            pass,
            fail,
            skip,
            self.stop_on_error
        );
        for (i, s) in self.steps.iter().enumerate() {
            let st = match s.effective_status() {
                StepStatus::Pass => "PASS",
                StepStatus::Fail => "FAIL",
                StepStatus::Running => "RUNNING",
                StepStatus::Skipped => "SKIPPED",
                StepStatus::Ready => "NOT_RUN",
            };
            out.push_str(&format!(
                "| {} | {} | `{}` | `{}` | {} |\n",
                i + 1,
                s.title.replace('|', "\\|"),
                s.action,
                s.param.replace('|', "\\|"),
                st
            ));
        }
        out.push_str("\n## Execution Log\n\n```\n");
        for l in &self.exec_logs {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str("```\n");
        out
    }

    fn build_junit_xml_report(&self) -> String {
        let total = self.steps.len();
        let failures = self
            .steps
            .iter()
            .filter(|s| s.effective_status() == StepStatus::Fail)
            .count();
        let skipped = self
            .steps
            .iter()
            .filter(|s| matches!(s.effective_status(), StepStatus::Skipped | StepStatus::Ready))
            .count();
        let esc = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
        };
        let mut xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" skipped=\"{}\">\n",
            esc(&self.plan_name),
            total,
            failures,
            skipped
        );
        for (i, s) in self.steps.iter().enumerate() {
            xml.push_str(&format!(
                "  <testcase classname=\"hil.{}\" name=\"Step {} - {}\">",
                esc(&s.action),
                i + 1,
                esc(&s.title)
            ));
            match s.effective_status() {
                StepStatus::Fail => xml.push_str("<failure message=\"Step failed\"/>"),
                StepStatus::Skipped | StepStatus::Ready => xml.push_str("<skipped/>"),
                _ => {}
            }
            xml.push_str("</testcase>\n");
        }
        xml.push_str("</testsuite>\n");
        xml
    }

    fn resolve_target_serial_port(
        backend: &DesktopBackend,
        target_port: Option<&str>,
    ) -> Result<String, String> {
        let active = backend.serial.active_ports();
        if let Some(tp) = target_port {
            if active.iter().any(|(p, _)| p.eq_ignore_ascii_case(tp)) {
                return Ok(tp.to_string());
            }
            return Err(format!(
                "指定目标串口 `{}` 未打开，请先在「串口终端」打开或在顶部切换目标串口",
                tp
            ));
        }
        match active.len() {
            0 => Err("未检测到已打开的串口会话，请先在「串口终端」打开目标串口".into()),
            1 => Ok(active[0].0.clone()),
            n => Err(format!(
                "当前同时打开了 {} 个串口，请在顶部显式指定目标端口",
                n
            )),
        }
    }

    fn execute_single_step(
        backend: &DesktopBackend,
        step: &HilStep,
        all_steps: &[HilStep],
        cancel: &Arc<AtomicBool>,
        target_port: Option<&str>,
    ) -> (bool, String) {
        if cancel.load(Ordering::Acquire) {
            return (false, "操作已被用户取消".into());
        }
        let swd_khz = backend.workspace.swd_clock_khz();
        let probe_id = backend.workspace.selected_probe_id();

        match step.action.as_str() {
            "validate_hiltest" => {
                let mut errs = Vec::new();
                for (i, s) in all_steps.iter().enumerate() {
                    if !KNOWN_ACTIONS.contains(&s.action.as_str()) {
                        errs.push(format!("Step #{} 不支持的动作 `{}`", i + 1, s.action));
                    }
                    if matches!(s.action.as_str(), "swd.read_mem" | "read_mem" | "swd.write_mem" | "write_mem") {
                        let addr_part = s
                            .param
                            .split('=')
                            .next()
                            .unwrap_or("")
                            .split(':')
                            .next()
                            .unwrap_or("")
                            .trim();
                        if parse_hex_u32(addr_part).is_err() {
                            errs.push(format!("Step #{} 非法十六进制地址 `{}`", i + 1, addr_part));
                        }
                    }
                    if matches!(s.action.as_str(), "swd.flash" | "flash_firmware")
                        && s.param.trim().is_empty()
                    {
                        errs.push(format!("Step #{} 烧录步骤缺少固件文件路径", i + 1));
                    }
                }
                if errs.is_empty() {
                    (
                        true,
                        format!("计划静态校验通过（{} 个步骤语法有效）", all_steps.len()),
                    )
                } else {
                    (false, format!("计划校验失败: {}", errs.join("; ")))
                }
            }
            "swd.list_probes" => match backend.debug_probe.list_probes() {
                Ok(probes) if !probes.is_empty() => (
                    true,
                    format!(
                        "探针扫描完成 ({})，发现 {} 个在线探针",
                        backend.debug_probe.mode().label(),
                        probes.len()
                    ),
                ),
                Ok(_) => (
                    false,
                    format!(
                        "探针扫描 ({}) 未发现任何在线 SWD 调试探针",
                        backend.debug_probe.mode().label()
                    ),
                ),
                Err(e) => (false, format!("探针扫描失败: {}", e)),
            },
            "swd.flash" | "flash_firmware" => {
                let raw = step.param.trim();
                if raw.is_empty() {
                    return (false, "烧录步骤缺少固件路径参数（格式: path/to/app.bin[@0x02000000]）".into());
                }
                let (file_str, base_override) = match raw.rsplit_once('@') {
                    Some((p, addr_s)) if addr_s.trim().starts_with("0x") || addr_s.trim().starts_with("0X") => {
                        match parse_hex_u32(addr_s) {
                            Ok(a) => (p.trim(), Some(a)),
                            Err(e) => return (false, e),
                        }
                    }
                    _ => (raw, None),
                };
                if !Path::new(file_str).exists() {
                    return (false, format!("固件文件不存在: `{}`", file_str));
                }
                let snap = backend.workspace.snapshot();
                let is_raw_bin = Path::new(file_str)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("bin"))
                    .unwrap_or(false);
                let opts = SwdFlashOptions {
                    probe_id: snap.selected_probe_id,
                    target_override: Some(snap.target_mcu),
                    swd_khz: Some(snap.swd_clock_khz),
                    pack_path: snap.pack_path.map(|p| p.display().to_string()),
                    after_flash: Some("reset".into()),
                    base_address: base_override.or_else(|| {
                        if is_raw_bin {
                            Some(backend.workspace.default_flash_base())
                        } else {
                            None
                        }
                    }),
                };
                match backend.debug_probe.flash_firmware_with_options(file_str, &opts) {
                    Ok(_) => (true, format!("固件 `{}` SWD 烧录并复位成功", file_str)),
                    Err(e) => (false, format!("固件 `{}` 烧录失败: {}", file_str, e)),
                }
            }
            "swd.write_mem" | "write_mem" => {
                // Format: 0x20000000=0x12345678[:1|2|4|8] or 0x20000000=AA BB CC DD
                let Some((addr_s, rhs)) = step.param.split_once('=') else {
                    return (false, "write_mem 参数格式: 0x地址=数值[:1|2|4|8]".into());
                };
                let addr = match parse_hex_u32(addr_s) {
                    Ok(a) => a,
                    Err(e) => return (false, e),
                };
                let (val_s, width_opt) = match rhs.rsplit_once(':') {
                    Some((v, w)) => (v.trim(), w.trim().parse::<usize>().ok()),
                    None => (rhs.trim(), None),
                };
                let bytes: Vec<u8> = if val_s.contains(' ') {
                    match parse_hex_bytes(val_s) {
                        Ok(b) if !b.is_empty() => b,
                        _ => return (false, format!("无法解析字节序列: `{}`", val_s)),
                    }
                } else {
                    let num = match parse_u64_flexible(val_s) {
                        Ok(n) => n,
                        Err(e) => return (false, e),
                    };
                    match width_opt.unwrap_or(4) {
                        1 => match u8::try_from(num) {
                            Ok(b) => vec![b],
                            Err(_) => return (false, format!("数值 {} 超出 1 字节范围", num)),
                        },
                        2 => match u16::try_from(num) {
                            Ok(hw) => hw.to_le_bytes().to_vec(),
                            Err(_) => return (false, format!("数值 {} 超出 2 字节范围", num)),
                        },
                        4 => match u32::try_from(num) {
                            Ok(w) => w.to_le_bytes().to_vec(),
                            Err(_) => return (false, format!("数值 {} 超出 4 字节范围", num)),
                        },
                        8 => num.to_le_bytes().to_vec(),
                        other => return (false, format!("不支持的位宽 {}（支持 1/2/4/8）", other)),
                    }
                };
                match backend.debug_probe.write_memory_bytes_for_probe(
                    addr,
                    &bytes,
                    swd_khz,
                    probe_id.as_deref(),
                ) {
                    Ok(used) => (
                        true,
                        format!("已向 0x{:08X} 原子写入 {} B ({})", addr, bytes.len(), used),
                    ),
                    Err(e) => (false, format!("写入 0x{:08X} 失败: {}", addr, e)),
                }
            }
            "swd.read_mem" | "read_mem" => {
                let mut eq_parts = step.param.splitn(2, '=');
                let addr_len_part = eq_parts.next().unwrap_or("").trim();
                let expected_part = eq_parts.next().map(str::trim).filter(|s| !s.is_empty());
                let parts: Vec<&str> = addr_len_part.split(':').collect();
                let addr = match parse_hex_u32(parts.first().copied().unwrap_or("")) {
                    Ok(a) => a,
                    Err(e) => return (false, e),
                };
                let len: usize = parts
                    .get(1)
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(4);
                if len == 0 || len > 4096 {
                    return (false, format!("非法读取长度 {}（需 1..=4096）", len));
                }
                match backend.debug_probe.read_memory_for_probe(
                    addr,
                    len,
                    swd_khz,
                    probe_id.as_deref(),
                ) {
                    Ok(res) => {
                        if let Some(exp_str) = expected_part {
                            if exp_str.contains(' ') {
                                let Ok(exp_bytes) = parse_hex_bytes(exp_str) else {
                                    return (false, format!("非法期望字节序列 `{}`", exp_str));
                                };
                                if res.bytes.starts_with(&exp_bytes) {
                                    return (
                                        true,
                                        format!("读取 0x{:08X} 字节序列断言通过 ({} B)", addr, exp_bytes.len()),
                                    );
                                }
                                return (
                                    false,
                                    format!("读取 0x{:08X} 字节序列不匹配 (期望 `{}`)", addr, exp_str),
                                );
                            }
                            let Ok(exp_num) = parse_u64_flexible(exp_str) else {
                                return (false, format!("无法解析期望值 `{}`", exp_str));
                            };
                            let actual_num = match res.bytes.len() {
                                1 => res.bytes[0] as u64,
                                2 => u16::from_le_bytes([res.bytes[0], res.bytes[1]]) as u64,
                                8 => u64::from_le_bytes(res.bytes[0..8].try_into().unwrap()),
                                n if n >= 4 => u32::from_le_bytes([
                                    res.bytes[0],
                                    res.bytes[1],
                                    res.bytes[2],
                                    res.bytes[3],
                                ]) as u64,
                                _ => return (false, "返回字节长度不足以执行数值断言".into()),
                            };
                            if actual_num == exp_num {
                                return (
                                    true,
                                    format!("读取 0x{:08X} 断言通过: 0x{:X} == 0x{:X}", addr, actual_num, exp_num),
                                );
                            } else {
                                return (
                                    false,
                                    format!(
                                        "读取 0x{:08X} 断言失败: 实际 0x{:X} != 期望 0x{:X}",
                                        addr, actual_num, exp_num
                                    ),
                                );
                            }
                        }
                        let preview: String = res
                            .bytes
                            .iter()
                            .take(16)
                            .map(|b| format!("{:02X}", b))
                            .collect::<Vec<_>>()
                            .join(" ");
                        (
                            true,
                            format!("读取 0x{:08X} ({} B) 成功: {}", addr, res.bytes.len(), preview),
                        )
                    }
                    Err(e) => (false, format!("读取 0x{:08X} 失败: {}", addr, e)),
                }
            }
            "swd.check_hardfault" | "check_hardfault" => {
                // SCB->CFSR @ 0xE000_ED28 (4B) + SCB->HFSR @ 0xE000_ED2C (4B)
                match backend.debug_probe.read_memory_for_probe(
                    0xE000_ED28,
                    8,
                    swd_khz,
                    probe_id.as_deref(),
                ) {
                    Ok(r) if r.bytes.len() >= 8 => {
                        let cfsr = u32::from_le_bytes([r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3]]);
                        let hfsr = u32::from_le_bytes([r.bytes[4], r.bytes[5], r.bytes[6], r.bytes[7]]);
                        // Ignore HFSR.DEBUGEVT (bit 31) if set by debugger attach; fault bits are FORCED (bit 30) & VECTTBL (bit 1)
                        let hfsr_fault = hfsr & 0x4000_0002;
                        if cfsr == 0 && hfsr_fault == 0 {
                            (
                                true,
                                format!("MCU 运行健康，无 HardFault 标志 (CFSR=0x00000000, HFSR=0x{:08X})", hfsr),
                            )
                        } else {
                            (
                                false,
                                format!("检测到 Cortex-M 故障异常! CFSR=0x{:08X}, HFSR=0x{:08X}", cfsr, hfsr),
                            )
                        }
                    }
                    Ok(_) => (false, "读取 SCB CFSR/HFSR 字节不足".into()),
                    Err(e) => (false, format!("读取 SCB 故障状态寄存器失败: {}", e)),
                }
            }
            "swd.reset" | "reset_target" => {
                let halt = step.param.to_ascii_lowercase().contains("halt=true");
                let opts = SwdFlashOptions {
                    probe_id,
                    target_override: Some(backend.workspace.target_mcu()),
                    swd_khz: Some(swd_khz),
                    pack_path: backend
                        .workspace
                        .pack_path()
                        .map(|p| p.display().to_string()),
                    ..Default::default()
                };
                match backend.debug_probe.reset_target(halt, &opts) {
                    Ok(_) => (true, format!("SWD 硬件复位完成 (halt={})", halt)),
                    Err(e) => (false, format!("硬件复位失败: {}", e)),
                }
            }
            "serial.send" => {
                let port = match Self::resolve_target_serial_port(backend, target_port) {
                    Ok(p) => p,
                    Err(e) => return (false, e),
                };
                if step.param.is_empty() {
                    return (false, "serial.send 缺少发送内容参数".into());
                }
                let unescaped = step
                    .param
                    .replace("\\r", "\r")
                    .replace("\\n", "\n")
                    .replace("\\t", "\t");
                match backend.serial.send(&port, unescaped.as_bytes()) {
                    Ok(n) => (true, format!("已向 {} 发送 {} B: {:?}", port, n, step.param)),
                    Err(e) => (false, format!("向 {} 发送失败: {}", port, e)),
                }
            }
            "serial.expect" => {
                let port = match Self::resolve_target_serial_port(backend, target_port) {
                    Ok(p) => p,
                    Err(e) => return (false, e),
                };
                let mut parts = step.param.splitn(2, '|');
                let expect = parts.next().unwrap_or("").trim();
                let timeout_ms: u64 = parts
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(2000)
                    .clamp(100, 30_000);
                if expect.is_empty() {
                    return (false, "serial.expect 缺少期望匹配字符串（格式: 关键词|超时ms）".into());
                }
                let mut cursor = backend.serial.snapshot(Some(&port), 0, 1).latest_seq;
                let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
                let mut collected = String::new();
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        return (false, "等待串口应答已被用户取消".into());
                    }
                    let page = backend.serial.snapshot(Some(&port), cursor, 100);
                    cursor = page
                        .events
                        .last()
                        .map(|e| e.seq)
                        .unwrap_or(page.latest_seq);
                    for ev in page.events {
                        if ev.direction == "RX" {
                            collected.push_str(&ev.text);
                        }
                    }
                    if collected.contains(expect) {
                        return (true, format!("在 {} 匹配到 `{}`", port, expect));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                (
                    false,
                    format!(
                        "等待 {} 应答 `{}` 超时 ({}ms)，已收到 {} B",
                        port,
                        expect,
                        timeout_ms,
                        collected.len()
                    ),
                )
            }
            "serial.send_and_expect" => {
                let port = match Self::resolve_target_serial_port(backend, target_port) {
                    Ok(p) => p,
                    Err(e) => return (false, e),
                };
                let parts: Vec<&str> = step.param.splitn(3, '|').collect();
                let raw_cmd = parts.first().copied().unwrap_or("");
                let expect = parts.get(1).copied().unwrap_or("").trim();
                let timeout_ms: u64 = parts
                    .get(2)
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(2000)
                    .clamp(100, 30_000);
                if raw_cmd.is_empty() || expect.is_empty() {
                    return (
                        false,
                        "serial.send_and_expect 参数格式: 发送命令|期望回复|超时ms".into(),
                    );
                }
                let mut cursor = backend.serial.snapshot(Some(&port), 0, 1).latest_seq;
                let unescaped = raw_cmd
                    .replace("\\r", "\r")
                    .replace("\\n", "\n")
                    .replace("\\t", "\t");
                if let Err(e) = backend.serial.send(&port, unescaped.as_bytes()) {
                    return (false, format!("向 {} 发送失败: {}", port, e));
                }
                let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
                let mut collected = String::new();
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        return (false, "send_and_expect 已被用户取消".into());
                    }
                    let page = backend.serial.snapshot(Some(&port), cursor, 100);
                    cursor = page
                        .events
                        .last()
                        .map(|e| e.seq)
                        .unwrap_or(page.latest_seq);
                    for ev in page.events {
                        if ev.direction == "RX" {
                            collected.push_str(&ev.text);
                        }
                    }
                    if collected.contains(expect) {
                        return (true, format!("{} 发送并成功匹配到 `{}`", port, expect));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                (
                    false,
                    format!(
                        "{} 已发送但等待 `{}` 超时 ({}ms)，收到 {} B",
                        port,
                        expect,
                        timeout_ms,
                        collected.len()
                    ),
                )
            }
            "ble.scan_assert" => {
                let parts: Vec<&str> = step.param.split('|').map(str::trim).collect();
                let kw = parts.first().copied().unwrap_or("").to_ascii_lowercase();
                if kw.is_empty() {
                    return (false, "ble.scan_assert 需要参数: 关键字|最低RSSI|超时ms".into());
                }
                let min_rssi: i16 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(-90);
                let timeout_ms: u64 = parts
                    .get(2)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(5000)
                    .clamp(300, 30_000);
                if let Err(e) = backend.ble_central.start_scan() {
                    return (false, format!("启动本机 BLE 扫描失败: {e}"));
                }
                let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        backend.ble_central.stop_scan();
                        return (false, "BLE 扫描断言已被用户中止".into());
                    }
                    let snap = backend.ble_central.snapshot();
                    if let Some(dev) = snap.devices.iter().find(|d| {
                        (d.name.to_ascii_lowercase().contains(&kw)
                            || d.address.to_ascii_lowercase().contains(&kw))
                            && d.rssi.unwrap_or(-127) >= min_rssi
                    }) {
                        backend.ble_central.stop_scan();
                        return (
                            true,
                            format!(
                                "扫描命中 BLE 设备 `{}` ({}) RSSI={} dBm >= {} dBm",
                                dev.name,
                                dev.address,
                                dev.rssi.unwrap_or(-127),
                                min_rssi
                            ),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(80));
                }
                backend.ble_central.stop_scan();
                (
                    false,
                    format!("BLE 扫描超时 ({timeout_ms}ms)：未发现匹配 `{kw}` 且 RSSI >= {min_rssi} dBm 的广播"),
                )
            }
            "ble.gatt_write" => {
                let parts: Vec<&str> = step.param.split('|').map(str::trim).collect();
                if parts.len() < 3 {
                    return (false, "ble.gatt_write 参数格式: SvcUUID|CharUUID|HEX[|no_rsp]".into());
                }
                let with_rsp = !parts
                    .get(3)
                    .map(|s| s.eq_ignore_ascii_case("no_rsp"))
                    .unwrap_or(false);
                let bytes = match hil_desktop_core::parse_hex_bytes_flexible(parts[2]) {
                    Ok(b) => b,
                    Err(e) => return (false, format!("ble.gatt_write HEX 解析失败: {e}")),
                };
                match backend
                    .ble_central
                    .write_characteristic(parts[0], parts[1], bytes.clone(), with_rsp)
                {
                    Ok(()) => (true, format!("已下发 GATT 写入 {} B ({})", bytes.len(), parts[1])),
                    Err(e) => (false, format!("GATT 写入失败: {e}")),
                }
            }
            "ble.gatt_expect_notify" => {
                let parts: Vec<&str> = step.param.split('|').map(str::trim).collect();
                if parts.len() < 2 {
                    return (false, "ble.gatt_expect_notify 参数格式: UUID片段|期望HEX或文本|超时ms".into());
                }
                let char_kw = parts[0].to_ascii_lowercase();
                let expect = parts[1].to_ascii_lowercase();
                let timeout_ms: u64 = parts
                    .get(2)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(3000)
                    .clamp(200, 30_000);
                let base_ts = backend
                    .ble_central
                    .snapshot()
                    .logs
                    .last()
                    .map(|l| l.timestamp_ms)
                    .unwrap_or(0);
                let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        return (false, "等待 GATT Notify 已被用户中止".into());
                    }
                    let snap = backend.ble_central.snapshot();
                    if let Some(hit) = snap.logs.iter().rev().find(|l| {
                        l.timestamp_ms > base_ts
                            && l.direction == "NTF"
                            && (char_kw.is_empty() || l.char_label.to_ascii_lowercase().contains(&char_kw))
                            && (l.hex.to_ascii_lowercase().contains(&expect)
                                || l.text.to_ascii_lowercase().contains(&expect))
                    }) {
                        return (true, format!("命中 GATT Notify [{}]: {} ({})", hit.char_label, hit.hex, hit.text));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                (false, format!("等待 GATT Notify `{}` 超时 ({}ms)", parts[1], timeout_ms))
            }
            "delay_ms" => {
                let Ok(ms) = step.param.trim().parse::<u64>() else {
                    return (false, format!("delay_ms 参数非有效整数: `{}`", step.param));
                };
                let clamped = ms.min(30_000);
                let deadline = std::time::Instant::now() + Duration::from_millis(clamped);
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        return (false, "延时已被用户中止".into());
                    }
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(rem.min(Duration::from_millis(25)));
                }
                (true, format!("延时 {} ms 完成", clamped))
            }
            "report.summary" => (
                true,
                format!(
                    "测试执行摘要已汇总 ({}，可点击顶部「导出报告」保存 MD/JUnit XML)",
                    step.param
                ),
            ),
            other => (
                false,
                format!("不支持的步骤动作 `{}`（拒绝伪造 PASS）", other),
            ),
        }
    }

    fn run_step_at(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.running || idx >= self.steps.len() {
            return;
        }
        if !self.steps[idx].enabled {
            self.steps[idx].status = Some(StepStatus::Skipped);
            self.push_exec_log(format!("[SKIP] Step {} · {}", idx + 1, self.steps[idx].title));
            self.next_cursor = (idx + 1).min(self.steps.len());
            cx.notify();
            return;
        }
        self.running = true;
        self.stopping = false;
        self.run_gen = self.run_gen.wrapping_add(1);
        let my_gen = self.run_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Arc::clone(&cancel);
        self.steps[idx].status = Some(StepStatus::Running);
        let step_clone = self.steps[idx].clone();
        let all_snapshot = self.steps.clone();
        let target_port_snap = self.target_port.clone();
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let (ok, msg) = cx
                .background_executor()
                .spawn(async move {
                    HilTestSequencerView::execute_single_step(
                        &backend,
                        &step_clone,
                        &all_snapshot,
                        &cancel,
                        target_port_snap.as_deref(),
                    )
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                if v.run_gen != my_gen {
                    return;
                }
                v.running = false;
                v.stopping = false;
                if let Some(s) = v.steps.get_mut(idx) {
                    s.status = Some(if ok { StepStatus::Pass } else { StepStatus::Fail });
                }
                v.next_cursor = (idx + 1).min(v.steps.len());
                let act = v
                    .steps
                    .get(idx)
                    .map(|s| s.action.clone())
                    .unwrap_or_default();
                v.push_exec_log(format!(
                    "[{}] Step {} ({}) -> {}",
                    if ok { "PASS" } else { "FAIL" },
                    idx + 1,
                    act,
                    msg
                ));
                cx.notify();
            });
        })
        .detach();
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        if self.running {
            if !self.stopping {
                self.stopping = true;
                self.cancel_flag.store(true, Ordering::Release);
                self.push_exec_log("[STOP] 正在中止当前步骤，等待后台退出...".into());
                cx.notify();
            }
            return;
        }
        self.running = true;
        self.stopping = false;
        self.run_gen = self.run_gen.wrapping_add(1);
        let my_gen = self.run_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Arc::clone(&cancel);
        for s in &mut self.steps {
            s.status = Some(StepStatus::Ready);
        }
        self.next_cursor = 0;
        let fail_fast = self.stop_on_error;
        self.push_exec_log(format!(
            "[RUN] 开始执行计划 `{}` (共 {} 步 · Fail-Fast={})...",
            self.plan_name,
            self.steps.len(),
            fail_fast
        ));
        let steps_snapshot = self.steps.clone();
        let target_port_snap = self.target_port.clone();
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let mut pass_cnt = 0usize;
            let mut fail_cnt = 0usize;
            let mut aborted = false;
            let mut fail_fast_triggered = false;
            let total_steps = steps_snapshot.len();
            let all_steps_ref = steps_snapshot.clone();

            for (idx, step) in steps_snapshot.into_iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    aborted = true;
                    break;
                }
                let keep_going = view
                    .update(cx, |v, cx| {
                        if !v.running || v.stopping || v.run_gen != my_gen {
                            return false;
                        }
                        if !step.enabled {
                            if let Some(s) = v.steps.get_mut(idx) {
                                s.status = Some(StepStatus::Skipped);
                            }
                            v.push_exec_log(format!("[SKIP] Step {} · {}", idx + 1, step.title));
                            cx.notify();
                            return true;
                        }
                        if let Some(s) = v.steps.get_mut(idx) {
                            s.status = Some(StepStatus::Running);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);

                if !keep_going {
                    aborted = true;
                    break;
                }
                if !step.enabled {
                    continue;
                }

                let backend_step = backend.clone();
                let step_exec = step.clone();
                let all_c = all_steps_ref.clone();
                let cancel_step = Arc::clone(&cancel);
                let tp_step = target_port_snap.clone();
                let (ok, msg) = cx
                    .background_executor()
                    .spawn(async move {
                        HilTestSequencerView::execute_single_step(
                            &backend_step,
                            &step_exec,
                            &all_c,
                            &cancel_step,
                            tp_step.as_deref(),
                        )
                    })
                    .await;
                if cancel.load(Ordering::Acquire) {
                    aborted = true;
                }
                if ok {
                    pass_cnt += 1;
                } else {
                    fail_cnt += 1;
                }

                let _ = view.update(cx, |v, cx| {
                    if v.run_gen != my_gen {
                        return;
                    }
                    if let Some(s) = v.steps.get_mut(idx) {
                        s.status = Some(if ok { StepStatus::Pass } else { StepStatus::Fail });
                    }
                    v.next_cursor = (idx + 1).min(v.steps.len());
                    v.push_exec_log(format!(
                        "[{}] Step {} ({}) -> {}",
                        if ok { "PASS" } else { "FAIL" },
                        idx + 1,
                        step.action,
                        msg
                    ));
                    cx.notify();
                });
                if aborted {
                    break;
                }
                if !ok && fail_fast {
                    fail_fast_triggered = true;
                    break;
                }
            }

            let _ = view.update(cx, |v, cx| {
                if v.run_gen != my_gen {
                    return;
                }
                v.running = false;
                v.stopping = false;
                let unexecuted = total_steps.saturating_sub(pass_cnt + fail_cnt);
                if aborted || fail_fast_triggered {
                    for s in &mut v.steps {
                        if s.effective_status() == StepStatus::Ready {
                            s.status = Some(StepStatus::Skipped);
                        }
                    }
                    let reason = if fail_fast_triggered {
                        "Fail-Fast 遇错即停"
                    } else {
                        "用户中止"
                    };
                    let summary = format!(
                        "HIL 序列因 [{}] 结束: {} PASS / {} FAIL / {} 跳过",
                        reason, pass_cnt, fail_cnt, unexecuted
                    );
                    v.push_exec_log(format!("[FAIL] {}", summary));
                    backend.notify_warn(summary);
                } else {
                    let summary = format!(
                        "HIL 序列执行结束: {} PASS / {} FAIL / {} 跳过",
                        pass_cnt, fail_cnt, unexecuted
                    );
                    v.push_exec_log(format!("[DONE] {}", summary));
                    if fail_cnt == 0 && pass_cnt > 0 {
                        backend.notify_success(summary);
                    } else {
                        backend.notify_warn(summary);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_exercise_plan_roundtrip_and_reorder(
        &mut self,
        tmp_yaml: &Path,
        cx: &mut Context<Self>,
    ) -> usize {
        // Export current plan to YAML, re-import via production `load_plan_path`
        let yaml = serialize_plan_yaml(&self.plan_name, self.stop_on_error, &self.steps);
        std::fs::write(tmp_yaml, &yaml).expect("write temp hiltest yaml");
        self.load_plan_path(tmp_yaml, cx);
        let n = self.steps.len();
        assert!(n >= 4);

        // Verify cursor tracking on step swap + Pass/Fail/Skipped status rendering
        self.next_cursor = 1;
        self.steps.swap(1, 2);
        self.next_cursor = sync_cursor_on_swap(self.next_cursor, 1, 2);
        assert_eq!(self.next_cursor, 2);
        self.steps[0].status = Some(StepStatus::Pass);
        self.steps[1].status = Some(StepStatus::Fail);
        self.steps[2].status = Some(StepStatus::Skipped);
        cx.notify();
        n
    }
}

impl Render for HilTestSequencerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let blue: Hsla = sem.info;
        let mono = theme.mono_font_family.clone();
        let total = self.steps.len();
        let pass_count = self
            .steps
            .iter()
            .filter(|s| s.effective_status() == StepStatus::Pass)
            .count();
        let fail_count = self
            .steps
            .iter()
            .filter(|s| s.effective_status() == StepStatus::Fail)
            .count();
        let (_tpl_act, tpl_title, tpl_param) =
            STEP_TEMPLATES[self.selected_template_idx % STEP_TEMPLATES.len()];
        let editing_idx = self.editing_step_idx;

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            // Header
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(32.))
                                    .h(rem_px(32.))
                                    .rounded_lg()
                                    .bg(blue.opacity(0.14))
                                    .border_1()
                                    .border_color(blue.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Redo2).small().text_color(blue)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "HIL 硬件在环自动化测试编排器",
                                        "HIL 硬體在環自動化測試編排器",
                                        "HIL Automated Test Sequencer",
                                    )))
                                    .child(
                                        div()
                                            .text_size(rem_px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "当前计划: {} · 共 {} 步 ({} PASS / {} FAIL)",
                                                self.plan_name, total, pass_count, fail_count
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child({
                                let b = Button::new("hil-fail-fast")
                                    .xsmall()
                                    .disabled(self.running)
                                    .label(if self.stop_on_error {
                                        "遇错即停: 开"
                                    } else {
                                        "遇错即停: 关"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_on_error = !this.stop_on_error;
                                        cx.notify();
                                    }));
                                if self.stop_on_error {
                                    b.primary()
                                } else {
                                    b.ghost()
                                }
                            })
                            .child({
                                let active_ports: Vec<String> = self
                                    .backend
                                    .serial
                                    .active_ports()
                                    .into_iter()
                                    .map(|(p, _)| p)
                                    .collect();
                                let port_lbl = match &self.target_port {
                                    Some(p) => format!("目标串口: {}", p),
                                    None => match active_ports.len() {
                                        0 => "目标串口: 未连接".into(),
                                        1 => format!("目标串口: 自动({})", active_ports[0]),
                                        n => format!("目标串口: 请指定({}个已开)", n),
                                    },
                                };
                                Button::new("hil-port-cycle")
                                    .xsmall()
                                    .ghost()
                                    .disabled(self.running)
                                    .label(port_lbl)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let ports: Vec<String> = this
                                            .backend
                                            .serial
                                            .active_ports()
                                            .into_iter()
                                            .map(|(p, _)| p)
                                            .collect();
                                        if ports.is_empty() {
                                            this.target_port = None;
                                        } else {
                                            this.target_port = match &this.target_port {
                                                None => Some(ports[0].clone()),
                                                Some(cur) => {
                                                    let idx = ports.iter().position(|p| p == cur);
                                                    match idx {
                                                        Some(i) if i + 1 < ports.len() => {
                                                            Some(ports[i + 1].clone())
                                                        }
                                                        _ => None,
                                                    }
                                                }
                                            };
                                        }
                                        cx.notify();
                                    }))
                            })
                            .child(
                                Button::new("hil-import")
                                    .xsmall()
                                    .disabled(self.running)
                                    .label("导入 YAML/JSON")
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter(
                                                            "HIL Plan (.hiltest.yaml / .json)",
                                                            &["yaml", "yml", "json"],
                                                        )
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(path) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    v.load_plan_path(&path, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("hil-export")
                                    .xsmall()
                                    .label("导出 .hiltest.yaml")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let yaml = serialize_plan_yaml(
                                            &this.plan_name,
                                            this.stop_on_error,
                                            &this.steps,
                                        );
                                        let default_name = this.plan_name.clone();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("YAML Plan", &["yaml", "yml"])
                                                        .set_file_name(&default_name)
                                                        .save_file()?;
                                                    Some((p.clone(), fs::write(&p, yaml)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "HIL 计划已标准导出至 {}",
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
                            )
                            .child(
                                Button::new("hil-export-rpt")
                                    .xsmall()
                                    .ghost()
                                    .label("导出报告")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let md = this.build_markdown_report();
                                        let xml = this.build_junit_xml_report();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_, cx| {
                                            let saved = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("Markdown Report", &["md"])
                                                        .add_filter("JUnit XML Report", &["xml"])
                                                        .set_file_name("hil_test_report.md")
                                                        .save_file()?;
                                                    let is_xml = p
                                                        .extension()
                                                        .and_then(|e| e.to_str())
                                                        .map(|e| e.eq_ignore_ascii_case("xml"))
                                                        .unwrap_or(false);
                                                    let content = if is_xml { xml } else { md };
                                                    Some((p.clone(), fs::write(&p, content)))
                                                },
                                            )
                                            .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!(
                                                        "HIL 测试报告已导出至 {}",
                                                        p.display()
                                                    )),
                                                    Err(e) => backend.notify_error(format!(
                                                        "导出报告失败: {}",
                                                        e
                                                    )),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("hil-step")
                                    .small()
                                    .disabled(self.running)
                                    .label("单步推进")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let cursor = if this.next_cursor >= this.steps.len() {
                                            0
                                        } else {
                                            this.next_cursor
                                        };
                                        this.run_step_at(cursor, cx);
                                    })),
                            )
                            .child(
                                Button::new("hil-run")
                                    .small()
                                    .when(self.running, |b| b.danger())
                                    .when(!self.running, |b| b.primary())
                                    .disabled(self.stopping)
                                    .label(if self.stopping {
                                        "停止中..."
                                    } else if self.running {
                                        "停止序列"
                                    } else {
                                        "运行全部"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_all(cx);
                                    })),
                            )
                            .child(
                                Button::new("hil-reset")
                                    .small()
                                    .ghost()
                                    .disabled(self.running)
                                    .label("重置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.running {
                                            return;
                                        }
                                        this.next_cursor = 0;
                                        for s in &mut this.steps {
                                            s.status = Some(StepStatus::Ready);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Add / In-Place Edit Step bar
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded_xl()
                    .border_1()
                    .border_color(if editing_idx.is_some() {
                        sem.warning
                    } else {
                        theme.border
                    })
                    .bg(theme.secondary)
                    .child(
                        div()
                            .w(rem_px(178.))
                            .child(Select::new(&self.tpl_select).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(210.))
                            .child(Input::new(&self.new_title_input).xsmall()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(rem_px(180.))
                            .child(Input::new(&self.new_param_input).xsmall()),
                    )
                    .child(
                        Button::new("hil-save-or-add")
                            .xsmall()
                            .primary()
                            .disabled(self.running)
                            .label(if let Some(idx) = editing_idx {
                                format!("保存 Step #{}", idx + 1)
                            } else {
                                "+ 添加步骤".into()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let (action, default_t, default_p) = STEP_TEMPLATES
                                    [this.selected_template_idx % STEP_TEMPLATES.len()];
                                let raw_title =
                                    this.new_title_input.read(cx).value().trim().to_string();
                                let raw_param =
                                    this.new_param_input.read(cx).value().trim().to_string();
                                let title = if raw_title.is_empty() {
                                    default_t.to_string()
                                } else {
                                    raw_title
                                };
                                let param = if raw_param.is_empty() && this.editing_step_idx.is_none()
                                {
                                    default_p.to_string()
                                } else {
                                    raw_param
                                };
                                if let Some(edit_i) = this.editing_step_idx.take() {
                                    if let Some(s) = this.steps.get_mut(edit_i) {
                                        s.title = title;
                                        s.action = action.to_string();
                                        s.param = param;
                                        s.status = Some(StepStatus::Ready);
                                    }
                                } else {
                                    this.steps.push(HilStep::new(&title, action, &param));
                                }
                                this.new_title_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.new_param_input
                                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                                cx.notify();
                            })),
                    )
                    .when(editing_idx.is_some(), |this| {
                        this.child(
                            Button::new("hil-cancel-edit")
                                .xsmall()
                                .ghost()
                                .label("取消编辑")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_edit_step(window, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .max_w(rem_px(240.))
                            .min_w_0()
                            .truncate()
                            .text_size(rem_px(10.5))
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "模板: {} ({})",
                                tpl_title,
                                if tpl_param.is_empty() { "-" } else { tpl_param }
                            )),
                    ),
            )
            // Main split: Steps list + Live execution log
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("hil-steps-scroll")
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .p_3()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_y_scroll()
                            .child(
                                v_flex().gap_2().children(
                                    self.steps.iter().enumerate().map(|(i, step)| {
                                        let len = self.steps.len();
                                        let is_editing = editing_idx == Some(i);
                                        let status_tag = match step.effective_status() {
                                            StepStatus::Pass => {
                                                Tag::success().xsmall().child("PASS")
                                            }
                                            StepStatus::Fail => {
                                                Tag::danger().xsmall().child("FAIL")
                                            }
                                            StepStatus::Running => {
                                                Tag::warning().xsmall().child("RUNNING")
                                            }
                                            StepStatus::Skipped => {
                                                Tag::secondary().xsmall().child("SKIP")
                                            }
                                            StepStatus::Ready => {
                                                Tag::secondary().xsmall().child("READY")
                                            }
                                        };
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .p_2p5()
                                            .rounded_lg()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(if is_editing {
                                                sem.warning
                                            } else if i == self.next_cursor && !self.running {
                                                blue.opacity(0.5)
                                            } else {
                                                theme.border
                                            })
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .items_center()
                                                    .child(
                                                        Button::new(("hil-en", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(if step.enabled {
                                                                "☑"
                                                            } else {
                                                                "☐"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(s) =
                                                                        this.steps.get_mut(i)
                                                                    {
                                                                        s.enabled = !s.enabled;
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .min_w_0()
                                                            .flex_1()
                                                            .gap_0p5()
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .text_xs()
                                                                    .font_semibold()
                                                                    .text_color(if step.enabled {
                                                                        theme.foreground
                                                                    } else {
                                                                        theme.muted_foreground
                                                                    })
                                                                    .child(format!(
                                                                        "Step {} · {}",
                                                                        i + 1,
                                                                        step.title
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font_family(mono.clone())
                                                                    .text_size(rem_px(10.5))
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .child(
                                                                        if step.param.is_empty() {
                                                                            step.action.clone()
                                                                        } else {
                                                                            format!(
                                                                                "{}  [{}]",
                                                                                step.action,
                                                                                step.param
                                                                            )
                                                                        },
                                                                    ),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .child(status_tag)
                                                    .child(
                                                        Button::new(("hil-edit", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(self.running)
                                                            .label("编辑")
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.begin_edit_step(
                                                                        i, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("hil-up", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(self.running || i == 0)
                                                            .label("↑")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if !this.running && i > 0 {
                                                                        this.steps.swap(i, i - 1);
                                                                        this.next_cursor =
                                                                            sync_cursor_on_swap(
                                                                                this.next_cursor,
                                                                                i,
                                                                                i - 1,
                                                                            );
                                                                        this.editing_step_idx =
                                                                            this.editing_step_idx
                                                                                .map(|c| {
                                                                                    sync_cursor_on_swap(
                                                                                        c,
                                                                                        i,
                                                                                        i - 1,
                                                                                    )
                                                                                });
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("hil-dn", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(self.running || i + 1 >= len)
                                                            .label("↓")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if !this.running && i + 1 < len
                                                                    {
                                                                        this.steps.swap(i, i + 1);
                                                                        this.next_cursor =
                                                                            sync_cursor_on_swap(
                                                                                this.next_cursor,
                                                                                i,
                                                                                i + 1,
                                                                            );
                                                                        this.editing_step_idx =
                                                                            this.editing_step_idx
                                                                                .map(|c| {
                                                                                    sync_cursor_on_swap(
                                                                                        c,
                                                                                        i,
                                                                                        i + 1,
                                                                                    )
                                                                                });
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("hil-del", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(self.running)
                                                            .icon(IconName::Close)
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    if !this.running
                                                                        && i < this.steps.len()
                                                                    {
                                                                        this.steps.remove(i);
                                                                        if this.next_cursor > i {
                                                                            this.next_cursor -= 1;
                                                                        } else {
                                                                            this.next_cursor = this
                                                                                .next_cursor
                                                                                .min(
                                                                                    this.steps
                                                                                        .len(),
                                                                                );
                                                                        }
                                                                        if this.editing_step_idx
                                                                            == Some(i)
                                                                        {
                                                                            this.cancel_edit_step(
                                                                                window, cx,
                                                                            );
                                                                        } else if let Some(ed) =
                                                                            this.editing_step_idx
                                                                                .as_mut()
                                                                        {
                                                                            if *ed > i {
                                                                                *ed -= 1;
                                                                            }
                                                                        }
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            )),
                                                    ),
                                            )
                                    }),
                                ),
                            ),
                    )
                    // Right: Live execution console
                    .child(
                        v_flex()
                            .w(rem_px(360.))
                            .h_full()
                            .flex_shrink_0()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(theme.muted_foreground)
                                            .child("实时执行日志 (hil-runtime)"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new("hil-log-copy")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Copy)
                                                    .label("复制")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                this.exec_logs.join("\n"),
                                                            ),
                                                        );
                                                        this.backend
                                                            .notify_success("已复制 HIL 执行日志");
                                                    })),
                                            )
                                            .child(
                                                Button::new("hil-log-clr")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("清空")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.exec_logs.clear();
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("hil-log-scroll")
                                    .flex_1()
                                    .p_2p5()
                                    .rounded_lg()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .font_family(mono)
                                    .text_size(rem_px(11.))
                                    .overflow_y_scroll()
                                    .child(v_flex().gap_1().children(self.exec_logs.iter().map(
                                        |line| {
                                            let col = if line.starts_with("[PASS]") {
                                                sem.success
                                            } else if line.starts_with("[FAIL]")
                                                || line.starts_with("[ERR]")
                                            {
                                                sem.danger
                                            } else if line.starts_with("[RUN]")
                                                || line.starts_with("[DONE]")
                                            {
                                                blue
                                            } else {
                                                theme.muted_foreground
                                            };
                                            div().text_color(col).child(line.clone())
                                        },
                                    ))),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_plan_roundtrip_preserves_quotes_and_swap_syncs_cursor() {
        let steps = vec![
            HilStep::new("Send \"AT+VER\"", "serial.send_and_expect", "AT+VER\\r\\n|\"OK\"|1500"),
            HilStep::new("Check Fault", "swd.check_hardfault", ""),
        ];
        let yaml = serialize_plan_yaml("ing9188_smoke.hiltest.yaml", true, &steps);
        let parsed = parse_plan_yaml_or_json_str(&yaml).expect("valid serde_yaml roundtrip");
        assert_eq!(parsed.name.as_deref(), Some("ing9188_smoke.hiltest.yaml"));
        assert_eq!(parsed.stop_on_error, Some(true));
        assert_eq!(parsed.steps.len(), 2);
        assert_eq!(parsed.steps[0].title, "Send \"AT+VER\"");
        assert_eq!(parsed.steps[0].param, "AT+VER\\r\\n|\"OK\"|1500");

        assert_eq!(sync_cursor_on_swap(1, 1, 0), 0);
        assert_eq!(sync_cursor_on_swap(0, 1, 0), 1);
        assert_eq!(sync_cursor_on_swap(2, 1, 0), 2);
    }
}
