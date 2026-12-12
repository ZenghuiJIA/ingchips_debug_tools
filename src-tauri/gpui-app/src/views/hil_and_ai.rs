use crate::i18n::loc_text;
use gpui::{div, prelude::*, px, rgb, ClipboardItem, Context, Entity, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// ============================================================================
// 1. HIL Test Sequencer (Dynamic Steps + YAML/JSON Import/Export + Live Runner)
// ============================================================================
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Ready,
    Running,
    Pass,
    Fail,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HilStep {
    title: String,
    action: String,
    param: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(skip)]
    status: Option<StepStatus>,
}

fn default_true() -> bool {
    true
}

impl HilStep {
    fn new(title: &str, action: &str, param: &str) -> Self {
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

pub struct HilTestSequencerView {
    backend: DesktopBackend,
    plan_name: String,
    steps: Vec<HilStep>,
    next_cursor: usize,
    running: bool,
    stopping: bool,
    target_port: Option<String>,
    run_gen: u64,
    cancel_flag: Arc<AtomicBool>,
    new_title_input: Entity<InputState>,
    new_param_input: Entity<InputState>,
    selected_template_idx: usize,
    exec_logs: Vec<String>,
}

const STEP_TEMPLATES: [(&str, &str, &str); 8] = [
    ("swd.list_probes", "扫描 SWD 调试探针", ""),
    ("swd.read_mem", "读取目标 SRAM 校验 (可选 =期望值)", "0x20000000:16"),
    ("swd.reset", "触发硬件复位 (Reset)", "halt=false"),
    ("serial.send", "发送串口指令 (需先打开串口)", "AT+VER\\r\\n"),
    ("serial.expect", "等待串口回复匹配 (文本|超时ms)", "OK|2000"),
    ("serial.send_and_expect", "原子发送并等待匹配 (命令|期望|超时ms)", "AT+VER\\r\\n|OK|2000"),
    ("delay_ms", "硬件稳定等待延时", "200"),
    ("report.summary", "汇总自动化测试结果", "junit+md"),
];

impl HilTestSequencerView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let new_title_input = cx.new(|cx| InputState::new(window, cx).placeholder("步骤名称 (如: 检查 Boot Banner)"));
        let new_param_input = cx.new(|cx| InputState::new(window, cx).placeholder("参数 (如: 0x20000000:16 或 200)"));

        Self {
            backend,
            plan_name: "ingchips_hil_default.yaml".into(),
            steps: vec![
                HilStep::new("校验 HIL 测试计划完整性", "validate_hiltest", "strict=true"),
                HilStep::new("扫描在线 DAPLink / J-Link 探针", "swd.list_probes", ""),
                HilStep::new("读取目标芯片 SRAM 起始向量", "swd.read_mem", "0x20000000:16"),
                HilStep::new("硬件稳定等待 150ms", "delay_ms", "150"),
                HilStep::new("汇总测试报告与通过率", "report.summary", "markdown"),
            ],
            next_cursor: 0,
            running: false,
            stopping: false,
            target_port: None,
            run_gen: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            new_title_input,
            new_param_input,
            selected_template_idx: 0,
            exec_logs: vec![
                "[READY] HIL 硬件在环自动化编排器就绪。支持动态增删步骤、YAML/JSON 导入导出与单步/全量执行。".into(),
            ],
        }
    }

    pub fn load_plan_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if self.running {
            self.backend.notify_warn("序列正在运行，请先停止后再导入计划");
            return;
        }
        match std::fs::read_to_string(path).map_err(|e| format!("读取失败: {}", e)).and_then(|t| Self::parse_plan_text(&t)) {
            Ok(steps) => {
                self.plan_name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("imported.yaml")
                    .to_string();
                self.steps = steps;
                self.next_cursor = 0;
                let msg = format!("已导入计划 {} ({} 步)", self.plan_name, self.steps.len());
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

    fn build_markdown_report(&self) -> String {
        let pass = self.steps.iter().filter(|s| s.effective_status() == StepStatus::Pass).count();
        let fail = self.steps.iter().filter(|s| s.effective_status() == StepStatus::Fail).count();
        let skip = self.steps.iter().filter(|s| matches!(s.effective_status(), StepStatus::Skipped | StepStatus::Ready)).count();
        let mut out = format!(
            "# HIL Test Report: {}\n\n- Total: {}\n- Pass: {}\n- Fail: {}\n- Skipped/Not Run: {}\n\n| # | Step | Action | Param | Status |\n|---|---|---|---|---|\n",
            self.plan_name,
            self.steps.len(),
            pass,
            fail,
            skip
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
        let failures = self.steps.iter().filter(|s| s.effective_status() == StepStatus::Fail).count();
        let skipped = self.steps.iter().filter(|s| matches!(s.effective_status(), StepStatus::Skipped | StepStatus::Ready)).count();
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

    fn resolve_target_serial_port(backend: &DesktopBackend, target_port: Option<&str>) -> Result<String, String> {
        let active = backend.serial.active_ports();
        if let Some(tp) = target_port {
            if active.iter().any(|(p, _)| p.eq_ignore_ascii_case(tp)) {
                return Ok(tp.to_string());
            }
            return Err(format!("指定目标串口 `{}` 未打开，请先在「串口终端」打开或在顶部重新选择串口", tp));
        }
        match active.len() {
            0 => Err("未检测到已打开的串口会话，请先在「串口终端」打开目标串口后再执行".into()),
            1 => Ok(active[0].0.clone()),
            n => Err(format!("当前同时打开了 {} 个串口，请在顶部「目标串口」显式指定目标端口后再执行", n)),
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
        match step.action.as_str() {
            "validate_hiltest" => {
                let known = [
                    "validate_hiltest",
                    "swd.list_probes",
                    "swd.read_mem",
                    "swd.reset",
                    "serial.send",
                    "serial.expect",
                    "serial.send_and_expect",
                    "delay_ms",
                    "report.summary",
                ];
                let mut errs = Vec::new();
                for (i, s) in all_steps.iter().enumerate() {
                    if !known.contains(&s.action.as_str()) {
                        errs.push(format!("Step #{} 不支持的动作 `{}`", i + 1, s.action));
                    }
                    if s.action == "swd.read_mem" {
                        let addr_part = s.param.split('=').next().unwrap_or("").split(':').next().unwrap_or("").trim();
                        let clean = addr_part.trim_start_matches("0x").trim_start_matches("0X");
                        if clean.is_empty() || u32::from_str_radix(clean, 16).is_err() {
                            errs.push(format!("Step #{} 非法十六进制地址 `{}`", i + 1, addr_part));
                        }
                    }
                }
                if errs.is_empty() {
                    (true, format!("计划校验通过（{} 个步骤语法有效）", all_steps.len()))
                } else {
                    (false, format!("计划校验失败: {}", errs.join("; ")))
                }
            }
            "swd.list_probes" => match backend.debug_probe.list_probes() {
                Ok(probes) => {
                    if probes.is_empty() {
                        (false, format!("探针扫描 ({}) 未发现任何在线 SWD 调试探针", backend.debug_probe.mode().label()))
                    } else {
                        (
                            true,
                            format!(
                                "探针扫描完成 ({})，发现 {} 个探针",
                                backend.debug_probe.mode().label(),
                                probes.len()
                            ),
                        )
                    }
                }
                Err(e) => (false, format!("探针扫描失败: {}", e)),
            },
            "swd.read_mem" => {
                let mut eq_parts = step.param.splitn(2, '=');
                let addr_len_part = eq_parts.next().unwrap_or("").trim();
                let expected_part = eq_parts.next().map(str::trim).filter(|s| !s.is_empty());
                let parts: Vec<&str> = addr_len_part.split(':').collect();
                let addr_str = parts.first().copied().unwrap_or("").trim();
                let clean_addr = addr_str.trim_start_matches("0x").trim_start_matches("0X");
                let Ok(addr) = u32::from_str_radix(clean_addr, 16) else {
                    return (false, format!("非法十六进制地址参数: `{}`", addr_str));
                };
                let len: usize = parts.get(1).and_then(|s| s.trim().parse().ok()).unwrap_or(16);
                if len == 0 || len > 4096 {
                    return (false, format!("非法读取长度 {}（需 1..=4096）", len));
                }
                // Pass 4000 kHz (= 4 MHz), NOT 4_000_000 kHz!
                match backend.debug_probe.read_memory(addr, len, 4000) {
                    Ok(res) => {
                        let preview: String = res
                            .bytes
                            .iter()
                            .take(16)
                            .map(|b| format!("{:02X}", b))
                            .collect::<Vec<_>>()
                            .join(" ");
                        if let Some(exp_str) = expected_part {
                            let clean_exp = exp_str.trim_start_matches("0x").trim_start_matches("0X");
                            if let Ok(exp_u32) = u32::from_str_radix(clean_exp, 16) {
                                if res.bytes.len() >= 4 {
                                    let actual = u32::from_le_bytes([res.bytes[0], res.bytes[1], res.bytes[2], res.bytes[3]]);
                                    if actual == exp_u32 {
                                        return (true, format!("读取 0x{:08X} 断言通过: 0x{:08X} == 0x{:08X}", addr, actual, exp_u32));
                                    } else {
                                        return (false, format!("读取 0x{:08X} 断言失败: 实际 0x{:08X} != 期望 0x{:08X}", addr, actual, exp_u32));
                                    }
                                }
                            }
                            return (false, format!("无法解析断言期望值 `{}`（支持 0xXXXXXXXX）", exp_str));
                        }
                        (true, format!("读取 0x{:08X} ({} B) 成功: {}", addr, res.bytes.len(), preview))
                    }
                    Err(e) => (false, format!("读取 0x{:08X} 失败: {}", addr, e)),
                }
            }
            "swd.reset" => {
                let halt = step.param.to_ascii_lowercase().contains("halt=true");
                let opts = hil_desktop_core::SwdFlashOptions {
                    probe_id: backend.debug_probe.selected_probe_id(),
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
                let start_cursor = backend.serial.snapshot(Some(&port), 0, 1).latest_seq;
                let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
                let mut collected = String::new();
                // Do not backtrack into prior steps' history (avoid stale matches per AGENTS.md §7)
                let mut cursor = start_cursor;
                while std::time::Instant::now() < deadline {
                    if cancel.load(Ordering::Acquire) {
                        return (false, "等待串口应答已被用户取消".into());
                    }
                    let page = backend.serial.snapshot(Some(&port), cursor, 100);
                    if let Some(last) = page.events.last() {
                        cursor = last.seq;
                    } else {
                        cursor = page.latest_seq;
                    }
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
                (false, format!("等待 {} 应答 `{}` 超时 ({}ms)，已收到 {} B", port, expect, timeout_ms, collected.len()))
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
                    return (false, "serial.send_and_expect 参数格式: 发送命令|期望回复|超时ms".into());
                }
                // Capture RX cursor BEFORE sending so fast MCU replies are never dropped (AGENTS.md §7)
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
                    if let Some(last) = page.events.last() {
                        cursor = last.seq;
                    } else {
                        cursor = page.latest_seq;
                    }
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
                (false, format!("{} 已发送但等待 `{}` 超时 ({}ms)，收到 {} B", port, expect, timeout_ms, collected.len()))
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
            "report.summary" => (true, format!("测试执行摘要已汇总 ({}，可点击顶部「导出报告」保存 MD/JUnit XML)", step.param)),
            other => (
                false,
                format!("不支持或未实现的步骤动作 `{}`（按规范拒绝伪造 PASS）", other),
            ),
        }
    }

    fn export_yaml(&self) -> String {
        let mut out = format!("name: {}\nsteps:\n", self.plan_name);
        for s in &self.steps {
            out.push_str(&format!(
                "  - title: \"{}\"\n    action: \"{}\"\n    param: \"{}\"\n    enabled: {}\n",
                s.title.replace('"', "'"),
                s.action,
                s.param.replace('"', "'"),
                s.enabled
            ));
        }
        out
    }

    fn parse_plan_text(content: &str) -> Result<Vec<HilStep>, String> {
        let trimmed = content.trim();
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            if let Ok(list) = serde_json::from_str::<Vec<HilStep>>(trimmed) {
                return Ok(list);
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(arr) = val.get("steps") {
                    if let Ok(list) = serde_json::from_value::<Vec<HilStep>>(arr.clone()) {
                        return Ok(list);
                    }
                }
            }
        }

        // Simple YAML list parser for `- title: ... / action: ... / param: ... / enabled: ...`
        let mut parsed: Vec<HilStep> = Vec::new();
        let mut cur: Option<HilStep> = None;
        for raw_line in trimmed.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("- ") {
                if let Some(s) = cur.take() {
                    parsed.push(s);
                }
                let mut s = HilStep::new("未命名步骤", "custom", "");
                if let Some((k, v)) = rest.split_once(':') {
                    Self::apply_yaml_kv(&mut s, k.trim(), v.trim());
                }
                cur = Some(s);
            } else if let Some(s) = cur.as_mut() {
                if let Some((k, v)) = line.split_once(':') {
                    Self::apply_yaml_kv(s, k.trim(), v.trim());
                }
            }
        }
        if let Some(s) = cur.take() {
            parsed.push(s);
        }
        if parsed.is_empty() {
            Err("未能从文件中解析出有效步骤 (支持 JSON 数组或标准 YAML steps 列表)".into())
        } else {
            Ok(parsed)
        }
    }

    fn apply_yaml_kv(step: &mut HilStep, key: &str, raw_val: &str) {
        let val = raw_val.trim().trim_matches('"').trim_matches('\'');
        match key {
            "title" | "name" => step.title = val.to_string(),
            "action" | "cmd" => step.action = val.to_string(),
            "param" | "args" => step.param = val.to_string(),
            "enabled" => step.enabled = val != "false",
            _ => {}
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
                let act = v.steps.get(idx).map(|s| s.action.clone()).unwrap_or_default();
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
        self.push_exec_log(format!(
            "[RUN] 开始执行计划 `{}` (共 {} 步)...",
            self.plan_name,
            self.steps.len()
        ));
        let steps_snapshot = self.steps.clone();
        let target_port_snap = self.target_port.clone();
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let mut pass_cnt = 0usize;
            let mut fail_cnt = 0usize;
            let mut aborted = false;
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
            }

            let _ = view.update(cx, |v, cx| {
                if v.run_gen != my_gen {
                    return;
                }
                v.running = false;
                v.stopping = false;
                let unexecuted = total_steps.saturating_sub(pass_cnt + fail_cnt);
                if aborted {
                    for s in &mut v.steps {
                        if s.effective_status() == StepStatus::Ready {
                            s.status = Some(StepStatus::Skipped);
                        }
                    }
                    let summary = format!(
                        "HIL 序列已中止: {} PASS / {} FAIL / {} 未执行（不可视为全流程通过）",
                        pass_cnt, fail_cnt, unexecuted
                    );
                    v.push_exec_log(format!("[ABORTED] {}", summary));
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
}

impl Render for HilTestSequencerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let blue: Hsla = rgb(0x3b82f6).into();
        let mono = theme.mono_font_family.clone();
        let total = self.steps.len();
        let pass_count = self.steps.iter().filter(|s| s.effective_status() == StepStatus::Pass).count();
        let fail_count = self.steps.iter().filter(|s| s.effective_status() == StepStatus::Fail).count();
        let (_, tpl_title, tpl_param) = STEP_TEMPLATES[self.selected_template_idx % STEP_TEMPLATES.len()];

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
                                    .w(px(32.))
                                    .h(px(32.))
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
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(
                                        format!("当前计划: {} · 共 {} 步 ({} PASS / {} FAIL)", self.plan_name, total, pass_count, fail_count),
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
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
                                    .small()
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
                                                        Some(i) if i + 1 < ports.len() => Some(ports[i + 1].clone()),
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
                                    .small()
                                    .disabled(self.running)
                                    .label("导入 YAML/JSON")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |view, cx| {
                                            let picked = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("HIL Plan", &["yaml", "yml", "json"])
                                                        .pick_file()?;
                                                    let text = std::fs::read_to_string(&p).ok()?;
                                                    Some((p, text))
                                                })
                                                .await;
                                            if let Some((path, text)) = picked {
                                                let _ = view.update(cx, |v, cx| {
                                                    match HilTestSequencerView::parse_plan_text(&text) {
                                                        Ok(steps) => {
                                                            v.plan_name = path
                                                                .file_name()
                                                                .and_then(|s| s.to_str())
                                                                .unwrap_or("imported.yaml")
                                                                .to_string();
                                                            v.steps = steps;
                                                            v.next_cursor = 0;
                                                            let msg = format!("已导入计划 {} ({} 步)", v.plan_name, v.steps.len());
                                                            v.exec_logs.push(format!("[LOAD] {}", msg));
                                                            backend.notify_success(msg);
                                                        }
                                                        Err(e) => {
                                                            v.exec_logs.push(format!("[ERR] {}", e));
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
                                Button::new("hil-export")
                                    .small()
                                    .label("导出 YAML")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let yaml = this.export_yaml();
                                        let default_name = this.plan_name.clone();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
                                                    let p = rfd::FileDialog::new()
                                                        .add_filter("YAML Plan", &["yaml", "yml"])
                                                        .set_file_name(&default_name)
                                                        .save_file()?;
                                                    Some((p.clone(), std::fs::write(&p, yaml)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("HIL 计划已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("hil-export-rpt")
                                    .small()
                                    .ghost()
                                    .label("导出报告")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let md = this.build_markdown_report();
                                        let xml = this.build_junit_xml_report();
                                        let backend = this.backend.clone();
                                        cx.spawn(async move |_, cx| {
                                            let saved = cx
                                                .background_executor()
                                                .spawn(async move {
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
                                                    Some((p.clone(), std::fs::write(&p, content)))
                                                })
                                                .await;
                                            if let Some((p, res)) = saved {
                                                match res {
                                                    Ok(()) => backend.notify_success(format!("HIL 测试报告已导出至 {}", p.display())),
                                                    Err(e) => backend.notify_error(format!("导出报告失败: {}", e)),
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
                                        let cursor = this.next_cursor;
                                        this.run_step_at(cursor, cx);
                                    })),
                            )
                            .child(
                                Button::new("hil-run")
                                    .small()
                                    .primary()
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
            // Add step bar
            .child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("hil-tpl-cycle")
                            .xsmall()
                            .label(format!("动作: {}", STEP_TEMPLATES[self.selected_template_idx % STEP_TEMPLATES.len()].0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_template_idx = (this.selected_template_idx + 1) % STEP_TEMPLATES.len();
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(220.)).child(Input::new(&self.new_title_input).xsmall()))
                    .child(div().flex_1().child(Input::new(&self.new_param_input).xsmall()))
                    .child(
                        Button::new("hil-add-step")
                            .xsmall()
                            .primary()
                            .label("+ 添加步骤")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let (action, default_t, default_p) = STEP_TEMPLATES[this.selected_template_idx % STEP_TEMPLATES.len()];
                                let raw_title = this.new_title_input.read(cx).value().trim().to_string();
                                let raw_param = this.new_param_input.read(cx).value().trim().to_string();
                                let title = if raw_title.is_empty() { default_t.to_string() } else { raw_title };
                                let param = if raw_param.is_empty() { default_p.to_string() } else { raw_param };
                                this.steps.push(HilStep::new(&title, action, &param));
                                this.new_title_input.update(cx, |inp, cx| inp.set_value("", window, cx));
                                this.new_param_input.update(cx, |inp, cx| inp.set_value("", window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .max_w(px(260.))
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.5))
                            .text_color(theme.muted_foreground)
                            .child(format!("默认: {} ({})", tpl_title, if tpl_param.is_empty() { "-" } else { tpl_param })),
                    ),
            )
            // Main split: Steps list + Live execution log
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("hil-steps-scroll")
                            .flex_1()
                            .p_3()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .children(self.steps.iter().enumerate().map(|(i, step)| {
                                        let len = self.steps.len();
                                        let status_tag = match step.effective_status() {
                                            StepStatus::Pass => Tag::success().xsmall().child("PASS"),
                                            StepStatus::Fail => Tag::danger().xsmall().child("FAIL"),
                                            StepStatus::Running => Tag::warning().xsmall().child("RUNNING"),
                                            StepStatus::Skipped => Tag::secondary().xsmall().child("SKIP"),
                                            StepStatus::Ready => Tag::secondary().xsmall().child("READY"),
                                        };
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .p_2p5()
                                            .rounded_lg()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(if i == self.next_cursor && !self.running { blue.opacity(0.45) } else { theme.border })
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        Button::new(("hil-en", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(if step.enabled { "☑" } else { "☐" })
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if let Some(s) = this.steps.get_mut(i) {
                                                                    s.enabled = !s.enabled;
                                                                }
                                                                cx.notify();
                                                            })),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .gap_0p5()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_semibold()
                                                                    .text_color(if step.enabled { theme.foreground } else { theme.muted_foreground })
                                                                    .child(format!("Step {} · {}", i + 1, step.title)),
                                                            )
                                                            .child(
                                                                div()
                                                                    .font_family(mono.clone())
                                                                    .text_size(px(10.5))
                                                                    .text_color(theme.muted_foreground)
                                                                    .child(if step.param.is_empty() {
                                                                        step.action.clone()
                                                                    } else {
                                                                        format!("{}  [{}]", step.action, step.param)
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(status_tag)
                                                    .child(Button::new(("hil-up", i)).xsmall().ghost().label("↑").on_click(cx.listener(move |this, _, _, cx| {
                                                        if !this.running && i > 0 {
                                                            this.steps.swap(i, i - 1);
                                                            cx.notify();
                                                        }
                                                    })))
                                                    .child(Button::new(("hil-dn", i)).xsmall().ghost().label("↓").on_click(cx.listener(move |this, _, _, cx| {
                                                        if !this.running && i + 1 < len {
                                                            this.steps.swap(i, i + 1);
                                                            cx.notify();
                                                        }
                                                    })))
                                                    .child(Button::new(("hil-del", i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                        if !this.running && i < this.steps.len() {
                                                            this.steps.remove(i);
                                                            this.next_cursor = this.next_cursor.min(this.steps.len());
                                                            cx.notify();
                                                        }
                                                    }))),
                                            )
                                    })),
                            ),
                    )
                    // Right: Live execution console
                    .child(
                        v_flex()
                            .w(px(360.))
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
                                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child("实时执行日志 (hil-runtime)"))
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
                                                        cx.write_to_clipboard(ClipboardItem::new_string(this.exec_logs.join("\n")));
                                                        this.backend.notify_success("已复制 HIL 执行日志");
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
                                    .text_size(px(11.))
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .children(self.exec_logs.iter().map(|line| {
                                                let col = if line.starts_with("[PASS]") {
                                                    rgb(0x10b981).into()
                                                } else if line.starts_with("[FAIL]") || line.starts_with("[ERR]") {
                                                    rgb(0xef4444).into()
                                                } else if line.starts_with("[RUN]") || line.starts_with("[DONE]") {
                                                    blue
                                                } else {
                                                    theme.muted_foreground
                                                };
                                                div().text_color(col).child(line.clone())
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

// ============================================================================
// 2. AI Copilot / MCP Console (Editable JSON Args + Chat Stream + Quick Chips)
// ============================================================================
#[derive(Debug, Clone)]
struct CopilotMessage {
    role: &'static str, // "USER" | "TOOL" | "AI"
    title: String,
    body: String,
}

const MCP_TOOLS: [(&str, &str, &str, bool); 8] = [
    ("hil_diagnose", "一键板级体检（探针+串口+可选 HardFault，allow_halt=true 会短暂挂起 MCU）", "{\"allow_halt\": false}", false),
    ("hil_probe", "SWD 探针/内存/ELF 变量/核控 (list / batch_read_mem / read_var(s) / halt / step / set_breakpoint / backtrace / capture_lcd / reset)", "{\"action\": \"list\"}", false),
    ("hil_serial", "串口协同查询、打开、发送与 send_and_expect 匹配等待", "{\"action\": \"list\"}", false),
    ("hil_flash", "SWD 烧录 / flash_and_verify / CRC32 回读校验(verify) / 全片擦除 / ING 串口 ISP / 镜像合并", "{\"action\": \"inspect\", \"file_path\": \"app.bin\"}", true),
    ("hil_svd", "CMSIS-SVD 外设寄存器浏览、安全读取与位域写入", "{\"action\": \"devices\"}", false),
    ("hil_test", "HIL 自动化测试计划校验与运行状态查询", "{\"action\": \"validate\", \"file\": \"test.hiltest.yaml\"}", false),
    ("hil_analyze", "离线 ELF/MAP 资源占用、符号表、RTOS 检测与 PC 采样", "{\"action\": \"capabilities\"}", false),
    ("hil_stream", "流状态查询 (status)、SEGGER RTT (start/read/send/stop) 与 J-Scope (start/read_jscope/stop)", "{\"action\": \"status\"}", false),
];

fn is_mutating_mcp_call(tool: &str, args: &Value) -> bool {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    matches!(
        tool,
        "write_memory"
            | "write_memory_byte"
            | "flash_firmware"
            | "erase_flash"
            | "reset_target"
            | "halt_target"
            | "resume_target"
            | "step_target"
            | "set_breakpoint"
            | "clear_breakpoint"
            | "load_file_to_memory"
            | "ing_uart_flash"
            | "svd_write_register"
            | "svd_write_field"
            | "send_serial_data"
            | "close_serial_port"
            | "send_rtt"
            | "rtt_send_and_expect"
    ) || (tool == "hil_diagnose" && args.get("allow_halt").and_then(|v| v.as_bool()) != Some(false))
        || (tool == "hil_probe"
            && matches!(
                action,
                "write_mem"
                    | "write_byte"
                    | "write_var"
                    | "reset"
                    | "load"
                    | "halt"
                    | "resume"
                    | "step"
                    | "set_breakpoint"
                    | "clear_breakpoint"
            ))
        || (tool == "hil_flash"
            && matches!(action, "flash" | "flash_and_verify" | "erase" | "ing_uart_flash" | "recover"))
        || (tool == "hil_svd" && matches!(action, "write" | "write_field"))
        || (tool == "hil_serial" && matches!(action, "reset" | "send" | "send_and_expect" | "close"))
        || (tool == "hil_stream" && matches!(action, "send_rtt" | "rtt_send_and_expect"))
}

pub struct AiCopilotView {
    backend: DesktopBackend,
    selected_tool_idx: usize,
    args_input: Entity<InputState>,
    chat_input: Entity<InputState>,
    last_response: String,
    messages: Vec<CopilotMessage>,
    pending_confirm: Option<(String, Value)>,
    in_flight: bool,
    _sub: gpui::Subscription,
}

impl AiCopilotView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let args_input = cx.new(|cx| InputState::new(window, cx).default_value("{\"allow_halt\": true}").placeholder("JSON-RPC 参数 (如 {\"action\": \"read_mem\", \"address\": \"0x20000000\", \"count\": 64})"));
        let chat_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入 `/tool <工具名> <JSON>` 或查询硬件状态（绝不对否定/提问句误触发写或复位）..."));

        let sub = cx.subscribe_in(&chat_input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.handle_chat_submit(window, cx);
            }
        });

        Self {
            backend,
            selected_tool_idx: 0,
            args_input,
            chat_input,
            last_response: "8 合 1 Compact MCP 硬件调试控制台就绪。\n左侧可直接编辑 JSON 参数执行工具；写内存/烧录/复位等硬件修改操作均需显式确认，绝不会因自然语言关键词误触发。".into(),
            messages: vec![CopilotMessage {
                role: "AI",
                title: "原生 Compact MCP 硬件调试台已就绪".into(),
                body: "已接入 8 个 Compact MCP 路由工具（兼容全部 68 个传统工具名）。支持 `/tool <name> <json>` 显式调用；硬件写/擦除/复位自动弹出安全确认条。".into(),
            }],
            pending_confirm: None,
            in_flight: false,
            _sub: sub,
        }
    }

    fn invoke_tool(&mut self, tool: String, args_text: String, bypass_confirm: bool, cx: &mut Context<Self>) {
        let parsed: Value = match serde_json::from_str(if args_text.trim().is_empty() { "{}" } else { args_text.trim() }) {
            Ok(v) => v,
            Err(e) => {
                let err_msg = format!("JSON 参数解析失败: {}", e);
                self.last_response = err_msg.clone();
                self.backend.notify_error(err_msg);
                cx.notify();
                return;
            }
        };

        if !bypass_confirm && is_mutating_mcp_call(&tool, &parsed) {
            self.pending_confirm = Some((tool.clone(), parsed.clone()));
            self.messages.push(CopilotMessage {
                role: "AI",
                title: format!("⚠️ 安全确认：即将执行硬件变更 `{}`", tool),
                body: format!("参数: {}\n请点击下方「确认执行」按钮，或点击「取消」放弃本次操作。", parsed),
            });
            cx.notify();
            return;
        }
        self.pending_confirm = None;
        self.execute_confirmed_tool(tool, parsed, cx);
    }

    fn execute_confirmed_tool(&mut self, tool: String, parsed: Value, cx: &mut Context<Self>) {
        if self.in_flight {
            self.backend.notify_warn("当前已有 MCP 工具正在执行，请等待返回");
            return;
        }
        self.in_flight = true;
        self.messages.push(CopilotMessage {
            role: "TOOL",
            title: format!("RPC → {}", tool),
            body: serde_json::to_string(&parsed).unwrap_or_else(|_| "{}".into()),
        });
        cx.notify();

        let backend = self.backend.clone();
        let tool_name = tool.clone();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    // Release probe-rs handle before PyOCD daemon touches SWD probe
                    backend.debug_probe.pause_live_watch(format!("MCP Console: {}", tool_name));
                    let out = backend.daemon.call_tool(&tool_name, parsed);
                    backend.debug_probe.resume_live_watch();
                    out
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.in_flight = false;
                match res {
                    Ok(val) => {
                        let pretty = serde_json::to_string_pretty(&val).unwrap_or_default();
                        v.last_response = pretty.clone();
                        v.messages.push(CopilotMessage {
                            role: "AI",
                            title: format!("{} 返回结果", tool),
                            body: pretty,
                        });
                    }
                    Err(e) => {
                        let err = format!("[MCP {}]\n{}", tool, e);
                        v.last_response = err.clone();
                        v.messages.push(CopilotMessage {
                            role: "AI",
                            title: format!("{} 执行提示", tool),
                            body: err,
                        });
                    }
                }
                if v.messages.len() > 60 {
                    v.messages.remove(0);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_chat_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.chat_input.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        self.chat_input.update(cx, |inp, cx| inp.set_value("", window, cx));
        self.messages.push(CopilotMessage {
            role: "USER",
            title: "工程师输入".into(),
            body: prompt.clone(),
        });

        // 1. Explicit structured `/tool <name> [json]` syntax
        if let Some(rest) = prompt.strip_prefix("/tool ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let tool = parts.next().unwrap_or("").trim().to_string();
            let args_json = parts.next().unwrap_or("{}").trim().to_string();
            if tool.is_empty() {
                self.backend.notify_warn("用法: /tool <工具名> <JSON参数>");
                cx.notify();
                return;
            }
            self.invoke_tool(tool, args_json, false, cx);
            return;
        }

        // 2. Strict safety gate (AGENTS.md §7): NEVER auto-execute writes/resets/flashes from free-form text,
        // and explicitly reject negated or interrogative sentences without touching hardware.
        let lower = prompt.to_lowercase();
        let is_negated_or_question = prompt.contains("不要")
            || prompt.contains("别")
            || prompt.contains("禁止")
            || prompt.contains("为什么")
            || prompt.contains("怎么")
            || prompt.contains('?')
            || prompt.contains('？')
            || lower.contains("don't")
            || lower.contains("do not")
            || lower.contains("why ");

        if !is_negated_or_question && (prompt == "扫描探针" || lower == "list probes" || lower == "probes") {
            self.invoke_tool("hil_probe".into(), "{\"action\":\"list\"}".into(), true, cx);
            return;
        }

        let active_ports = self.backend.serial.active_ports();
        let mode = self.backend.debug_probe.mode().label();
        let shared = if self.backend.bridge.is_mcp_shared() { "MCP 共享" } else { "独占锁定" };
        let summary = format!(
            "本地硬件安全上下文（只读查询，未触发任何写/复位操作）：\n\
             • Debug 引擎: {}\n\
             • 桌面协同桥: {} (已打开串口: {})\n\
             • 安全提示: 为防止否定句/咨询句误操作硬件，自然语言输入不会自动执行复位、烧录或写内存。\n\
             • 显式调用示例: `/tool hil_probe {{\"action\":\"read_mem\",\"address\":\"0x20000000\",\"count\":64}}`",
            mode,
            shared,
            if active_ports.is_empty() {
                "无".into()
            } else {
                active_ports
                    .iter()
                    .map(|(p, b)| format!("{}@{}", p, b))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        self.last_response = summary.clone();
        self.messages.push(CopilotMessage {
            role: "AI",
            title: "安全硬件上下文摘要".into(),
            body: summary,
        });
        cx.notify();
    }
}

impl Render for AiCopilotView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fuchsia: Hsla = rgb(0xd946ef).into();
        let mono = theme.mono_font_family.clone();
        let (active_tool, _, _, _) = MCP_TOOLS[self.selected_tool_idx % MCP_TOOLS.len()];

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            // Header + Quick Prompt Chips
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
                                    .w(px(32.))
                                    .h(px(32.))
                                    .rounded_lg()
                                    .bg(fuchsia.opacity(0.14))
                                    .border_1()
                                    .border_color(fuchsia.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::Bot).small().text_color(fuchsia)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "AI Copilot & 原生 MCP 工具控制台",
                                        "AI Copilot & 原生 MCP 工具控制台",
                                        "AI Copilot & Native MCP Console",
                                    )))
                                    .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child("stdio JSON-RPC 2.0 · 支持自定义参数执行与自然语言指令派发")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(Button::new("chip-probes").xsmall().label("扫描探针").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("hil_probe".into(), "{\"action\": \"list\"}".into(), true, cx);
                            })))
                            .child(Button::new("chip-hf").xsmall().label("一键体检").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("hil_diagnose".into(), "{\"allow_halt\": true}".into(), false, cx);
                            })))
                            .child(Button::new("chip-mem").xsmall().label("读 0x20000000").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("hil_probe".into(), "{\"action\": \"read_mem\", \"address\": \"0x20000000\", \"count\": 64}".into(), true, cx);
                            })))
                            .child(Button::new("chip-copy-mcp").xsmall().ghost().icon(IconName::Copy).label("复制 MCP 配置").on_click(cx.listener(|this, _, _, cx| {
                                let bin_name = if cfg!(windows) { "hil-native.exe" } else { "hil-native" };
                                let exe_dir = std::env::current_exe()
                                    .ok()
                                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                                    .unwrap_or_default();
                                let candidate = exe_dir.join(bin_name);
                                let cmd_path = if candidate.exists() {
                                    candidate.display().to_string()
                                } else {
                                    bin_name.to_string()
                                };
                                let cfg_json = serde_json::json!({
                                    "mcpServers": {
                                        "embedded-hil-debugger": {
                                            "command": cmd_path,
                                            "args": ["--mode", "stdio-mcp"],
                                            "env": {
                                                "AI_HIL_MCP_PROFILE": "compact"
                                            }
                                        }
                                    }
                                });
                                let pretty = serde_json::to_string_pretty(&cfg_json).unwrap_or_default();
                                cx.write_to_clipboard(ClipboardItem::new_string(pretty));
                                this.backend.notify_success("已复制 MCP 客户端 JSON 配置到剪贴板 (可直接粘贴到 Claude/Cursor/Antigravity)");
                            })))
                            .child(Tag::primary().small().child(if self.in_flight { "RPC 执行中..." } else { "8 Compact MCP Tools" })),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Tool catalog + Editable JSON Args
                    .child(
                        v_flex()
                            .w(px(320.))
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("mcp-tools-scroll")
                                    .flex_1()
                                    .p_2p5()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.secondary)
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(MCP_TOOLS.iter().enumerate().map(|(i, (tool, desc, default_args, is_destructive))| {
                                                let selected = self.selected_tool_idx == i;
                                                h_flex()
                                                    .id(("mcp-card", i))
                                                    .w_full()
                                                    .p_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .rounded_lg()
                                                    .overflow_hidden()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if selected { fuchsia } else { theme.border })
                                                    .bg(if selected { fuchsia.opacity(0.12) } else { theme.background })
                                                    .hover(|s| s.border_color(fuchsia.opacity(0.65)))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.selected_tool_idx = i;
                                                        this.args_input.update(cx, |inp, cx| {
                                                            inp.set_value(*default_args, window, cx);
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .gap_0p5()
                                                            .child(
                                                                h_flex()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .child(div().truncate().font_family(mono.clone()).text_xs().font_semibold().text_color(fuchsia).child(*tool))
                                                                    .when(*is_destructive, |el| el.child(Tag::warning().xsmall().child("需确认"))),
                                                            )
                                                            .child(div().w_full().text_size(px(10.5)).text_color(theme.muted_foreground).child(*desc)),
                                                    )
                                            })),
                                    ),
                            )
                            // Editable JSON Arguments card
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
                                            .justify_between()
                                            .items_center()
                                            .child(div().text_xs().font_semibold().child(format!("参数 ({})", active_tool)))
                                            .child(
                                                Button::new("mcp-run-custom")
                                                    .xsmall()
                                                    .primary()
                                                    .disabled(self.in_flight)
                                                    .label(if self.in_flight { "执行中..." } else { "执行 RPC" })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        let args = this.args_input.read(cx).value().to_string();
                                                        this.invoke_tool(active_tool.to_string(), args, false, cx);
                                                    })),
                                            ),
                                    )
                                    .child(Input::new(&self.args_input).xsmall()),
                            ),
                    )
                    // Right: Conversational Copilot Stream + Prompt Bar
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
                                    .justify_between()
                                    .items_center()
                                    .child(div().text_xs().font_bold().text_color(theme.muted_foreground).child(format!("Copilot 对话流与 JSON-RPC 响应 ({})", active_tool)))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                Button::new("mcp-copy-resp")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::Copy)
                                                    .label("复制最新响应")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.write_to_clipboard(ClipboardItem::new_string(this.last_response.clone()));
                                                        this.backend.notify_info("已复制最新 JSON-RPC 响应");
                                                    })),
                                            )
                                            .child(
                                                Button::new("mcp-clear-chat")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("清空记录")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.messages.clear();
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("mcp-resp-scroll")
                                    .flex_1()
                                    .p_2p5()
                                    .rounded_lg()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_2()
                                            .children(self.messages.iter().map(|m| {
                                                let accent: Hsla = match m.role {
                                                    "USER" => rgb(0x3b82f6).into(),
                                                    "TOOL" => rgb(0xf59e0b).into(),
                                                    _ => fuchsia,
                                                };
                                                v_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .p_2p5()
                                                    .gap_1()
                                                    .rounded_lg()
                                                    .bg(theme.secondary)
                                                    .border_1()
                                                    .border_color(accent.opacity(0.35))
                                                    .child(
                                                        h_flex()
                                                            .gap_2()
                                                            .items_center()
                                                            .min_w_0()
                                                            .child(div().flex_shrink_0().text_size(px(10.)).font_bold().text_color(accent).child(m.role))
                                                            .child(div().flex_1().min_w_0().truncate().text_xs().font_semibold().child(m.title.clone())),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .font_family(mono.clone())
                                                            .text_size(px(11.))
                                                            .text_color(theme.foreground)
                                                            .child(m.body.clone()),
                                                    )
                                            })),
                                    ),
                            )
                            .when_some(self.pending_confirm.clone(), |this, (tool_c, val_c)| {
                                let amber: Hsla = rgb(0xf59e0b).into();
                                this.child(
                                    h_flex()
                                        .p_2()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(amber)
                                        .bg(amber.opacity(0.14))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .font_semibold()
                                                .text_color(amber)
                                                .child(format!(
                                                    "⚠️ 待确认硬件写入/复位: {} {}",
                                                    tool_c, val_c
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap_1p5()
                                                .child(Button::new("mcp-confirm-ok").xsmall().danger().disabled(self.in_flight).label("确认执行").on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some((t, v)) = this.pending_confirm.take() {
                                                        this.execute_confirmed_tool(t, v, cx);
                                                    }
                                                })))
                                                .child(Button::new("mcp-confirm-cancel").xsmall().ghost().label("取消").on_click(cx.listener(|this, _, _, cx| {
                                                    this.pending_confirm = None;
                                                    this.backend.notify_info("已取消硬件变更操作");
                                                    cx.notify();
                                                }))),
                                        ),
                                )
                            })
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().flex_1().child(Input::new(&self.chat_input).small()))
                                    .child(
                                        Button::new("mcp-chat-send")
                                            .small()
                                            .primary()
                                            .label("发送指令")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.handle_chat_submit(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}
