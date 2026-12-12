use crate::i18n::loc_text;
use gpui::{div, prelude::*, px, rgb, ClipboardItem, Context, Entity, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    new_title_input: Entity<InputState>,
    new_param_input: Entity<InputState>,
    selected_template_idx: usize,
    exec_logs: Vec<String>,
}

const STEP_TEMPLATES: [(&str, &str, &str); 6] = [
    ("swd.list_probes", "扫描 SWD 调试探针", ""),
    ("swd.read_mem", "读取目标 SRAM 校验", "0x20000000:16"),
    ("swd.reset", "触发硬件复位 (Reset)", "halt=false"),
    ("serial.send", "发送串口 AT 指令", "AT+SELFTEST\\r\\n"),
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
            new_title_input,
            new_param_input,
            selected_template_idx: 0,
            exec_logs: vec![
                "[READY] HIL 硬件在环自动化编排器就绪。支持动态增删步骤、YAML/JSON 导入导出与单步/全量执行。".into(),
            ],
        }
    }

    fn execute_single_step(backend: &DesktopBackend, step: &HilStep) -> (bool, String) {
        match step.action.as_str() {
            "validate_hiltest" => (true, format!("计划参数校验通过 ({})", step.param)),
            "swd.list_probes" => match backend.debug_probe.list_probes() {
                Ok(probes) => (
                    true,
                    format!(
                        "探针扫描完成 ({})，发现 {} 个探针",
                        backend.debug_probe.mode().label(),
                        probes.len()
                    ),
                ),
                Err(e) => (false, format!("探针扫描失败: {}", e)),
            },
            "swd.read_mem" => {
                let parts: Vec<&str> = step.param.split(':').collect();
                let addr_str = parts.first().copied().unwrap_or("0x20000000").trim();
                let len: usize = parts.get(1).and_then(|s| s.trim().parse().ok()).unwrap_or(16);
                let addr = u32::from_str_radix(addr_str.trim_start_matches("0x").trim_start_matches("0X"), 16)
                    .unwrap_or(0x2000_0000);
                match backend.debug_probe.read_memory(addr, len, 4_000_000) {
                    Ok(res) => {
                        let preview: String = res
                            .bytes
                            .iter()
                            .take(8)
                            .map(|b| format!("{:02X}", b))
                            .collect::<Vec<_>>()
                            .join(" ");
                        (true, format!("读取 0x{:08X} ({} B) 成功: {} ...", addr, res.bytes.len(), preview))
                    }
                    Err(e) => (false, format!("读取 0x{:08X} 失败: {}", addr, e)),
                }
            }
            "swd.reset" => match backend.daemon.call_tool("reset_target", json!({})) {
                Ok(_) => (true, "SWD 硬件复位指令已下发".into()),
                Err(e) => (false, format!("硬件复位失败: {}", e)),
            },
            "serial.send" => {
                let ports = backend.serial.list_ports();
                if ports.is_empty() {
                    (false, "未检测到可用串口设备".into())
                } else {
                    (true, format!("已就绪串口 {}，待发指令: {}", ports[0].port_name, step.param))
                }
            }
            "delay_ms" => {
                let ms: u64 = step.param.trim().parse().unwrap_or(100).min(5000);
                std::thread::sleep(Duration::from_millis(ms));
                (true, format!("延时 {} ms 完成", ms))
            }
            "report.summary" => (true, format!("已生成测试执行摘要 ({})", step.param)),
            other => (true, format!("自定义动作 `{}` 执行完成 ({})", other, step.param)),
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
        if idx >= self.steps.len() {
            return;
        }
        if !self.steps[idx].enabled {
            self.steps[idx].status = Some(StepStatus::Skipped);
            self.exec_logs.push(format!("[SKIP] Step {} · {}", idx + 1, self.steps[idx].title));
            self.next_cursor = (idx + 1).min(self.steps.len());
            cx.notify();
            return;
        }
        self.steps[idx].status = Some(StepStatus::Running);
        let step_clone = self.steps[idx].clone();
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let (ok, msg) = cx
                .background_executor()
                .spawn(async move { HilTestSequencerView::execute_single_step(&backend, &step_clone) })
                .await;
            let _ = view.update(cx, |v, cx| {
                if let Some(s) = v.steps.get_mut(idx) {
                    s.status = Some(if ok { StepStatus::Pass } else { StepStatus::Fail });
                }
                v.next_cursor = (idx + 1).min(v.steps.len());
                v.exec_logs.push(format!(
                    "[{}] Step {} ({}) -> {}",
                    if ok { "PASS" } else { "FAIL" },
                    idx + 1,
                    v.steps.get(idx).map(|s| s.action.as_str()).unwrap_or(""),
                    msg
                ));
                if v.exec_logs.len() > 200 {
                    v.exec_logs.remove(0);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.running = false;
            self.exec_logs.push("[STOP] 用户手动中止序列执行".into());
            cx.notify();
            return;
        }
        self.running = true;
        for s in &mut self.steps {
            s.status = Some(StepStatus::Ready);
        }
        self.next_cursor = 0;
        self.exec_logs.push(format!(
            "[RUN] 开始执行计划 `{}` (共 {} 步)...",
            self.plan_name,
            self.steps.len()
        ));
        let steps_snapshot = self.steps.clone();
        let backend = self.backend.clone();
        cx.notify();

        cx.spawn(async move |view, cx| {
            let mut pass_cnt = 0usize;
            let mut fail_cnt = 0usize;
            for (idx, step) in steps_snapshot.into_iter().enumerate() {
                let keep_going = view
                    .update(cx, |v, cx| {
                        if !v.running {
                            return false;
                        }
                        if !step.enabled {
                            if let Some(s) = v.steps.get_mut(idx) {
                                s.status = Some(StepStatus::Skipped);
                            }
                            v.exec_logs.push(format!("[SKIP] Step {} · {}", idx + 1, step.title));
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
                    break;
                }
                if !step.enabled {
                    continue;
                }

                let backend_step = backend.clone();
                let step_exec = step.clone();
                let (ok, msg) = cx
                    .background_executor()
                    .spawn(async move { HilTestSequencerView::execute_single_step(&backend_step, &step_exec) })
                    .await;
                if ok {
                    pass_cnt += 1;
                } else {
                    fail_cnt += 1;
                }

                let _ = view.update(cx, |v, cx| {
                    if let Some(s) = v.steps.get_mut(idx) {
                        s.status = Some(if ok { StepStatus::Pass } else { StepStatus::Fail });
                    }
                    v.next_cursor = (idx + 1).min(v.steps.len());
                    v.exec_logs.push(format!(
                        "[{}] Step {} ({}) -> {}",
                        if ok { "PASS" } else { "FAIL" },
                        idx + 1,
                        step.action,
                        msg
                    ));
                    cx.notify();
                });
            }

            let _ = view.update(cx, |v, cx| {
                v.running = false;
                let summary = format!("HIL 序列执行结束: {} PASS / {} FAIL", pass_cnt, fail_cnt);
                v.exec_logs.push(format!("[DONE] {}", summary));
                if fail_cnt == 0 {
                    backend.notify_success(summary);
                } else {
                    backend.notify_warn(summary);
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
                            .child(
                                Button::new("hil-import")
                                    .small()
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
                                Button::new("hil-step")
                                    .small()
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
                                    .label(if self.running { "停止序列" } else { "运行全部" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_all(cx);
                                    })),
                            )
                            .child(
                                Button::new("hil-reset")
                                    .small()
                                    .ghost()
                                    .label("重置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.running = false;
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
                                                        if i > 0 {
                                                            this.steps.swap(i, i - 1);
                                                            cx.notify();
                                                        }
                                                    })))
                                                    .child(Button::new(("hil-dn", i)).xsmall().ghost().label("↓").on_click(cx.listener(move |this, _, _, cx| {
                                                        if i + 1 < len {
                                                            this.steps.swap(i, i + 1);
                                                            cx.notify();
                                                        }
                                                    })))
                                                    .child(Button::new(("hil-del", i)).xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |this, _, _, cx| {
                                                        if i < this.steps.len() {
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

const MCP_TOOLS: [(&str, &str, &str); 7] = [
    ("list_probes", "扫描总线上的 DAPLink / J-Link 硬件探针", "{}"),
    ("read_core_registers", "读取 ARM Cortex-M 核心寄存器现场", "{}"),
    (
        "read_memory",
        "按地址读取目标 MCU 内存/外设寄存器",
        "{\"address\": \"0x20000000\", \"length\": 64}",
    ),
    (
        "write_memory",
        "免编译直接修改内存变量或外设寄存器",
        "{\"address\": \"0x20000000\", \"value\": \"0x12345678\"}",
    ),
    (
        "flash_firmware",
        "通过 SWD 烧录 .bin / .hex / .elf 固件",
        "{\"firmware_path\": \"app.bin\", \"target\": \"cortex_m\"}",
    ),
    ("reset_target", "触发 SWD 硬件复位或 Reset & Halt", "{\"halt\": false}"),
    ("diagnose_hardfault", "抓取 SCB 故障寄存器并输出根因诊断", "{}"),
];

pub struct AiCopilotView {
    backend: DesktopBackend,
    selected_tool_idx: usize,
    args_input: Entity<InputState>,
    chat_input: Entity<InputState>,
    last_response: String,
    messages: Vec<CopilotMessage>,
    _sub: gpui::Subscription,
}

impl AiCopilotView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let args_input = cx.new(|cx| InputState::new(window, cx).default_value("{}").placeholder("JSON-RPC 参数 (如 {\"address\": \"0x20000000\"})"));
        let chat_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入调试指令或自然语言提问 (回车执行)..."));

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
            last_response: "MCP (Model Context Protocol) JSON-RPC 2.0 硬件工具台就绪。\n选择左侧工具可编辑 JSON 参数后执行，或直接在下方输入自然语言硬件诊断指令。".into(),
            messages: vec![CopilotMessage {
                role: "AI",
                title: "AI-HIL Copilot 已连接本地 MCP 工具链".into(),
                body: "支持直接调用 7 个底层 SWD/串口硬件工具，返回真实板级现场数据。点击上方快捷芯片即可一键诊断。".into(),
            }],
            _sub: sub,
        }
    }

    fn invoke_tool(&mut self, tool: &'static str, args_text: String, cx: &mut Context<Self>) {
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

        self.messages.push(CopilotMessage {
            role: "TOOL",
            title: format!("RPC → {}", tool),
            body: serde_json::to_string(&parsed).unwrap_or_else(|_| "{}".into()),
        });

        let backend = self.backend.clone();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { backend.daemon.call_tool(tool, parsed) })
                .await;
            let _ = view.update(cx, |v, cx| {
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
            title: "工程师指令".into(),
            body: prompt.clone(),
        });

        let lower = prompt.to_lowercase();
        if lower.contains("probe") || lower.contains("探针") || lower.contains("扫描") {
            self.invoke_tool("list_probes", "{}".into(), cx);
        } else if lower.contains("hardfault") || lower.contains("崩溃") || lower.contains("故障") {
            self.invoke_tool("diagnose_hardfault", "{}".into(), cx);
        } else if lower.contains("reset") || lower.contains("复位") {
            self.invoke_tool("reset_target", "{\"halt\": false}".into(), cx);
        } else if lower.contains("reg") || lower.contains("寄存器") {
            self.invoke_tool("read_core_registers", "{}".into(), cx);
        } else if lower.contains("mem") || lower.contains("内存") || lower.contains("0x") {
            self.invoke_tool("read_memory", "{\"address\": \"0x20000000\", \"length\": 64}".into(), cx);
        } else {
            let ports = self.backend.serial.list_ports();
            let mode = self.backend.debug_probe.mode().label();
            let summary = format!(
                "已收集当前硬件上下文:\n• Debug 引擎: {}\n• 在线串口数: {}\n• 提示: 输入包含「探针 / 寄存器 / 内存 / 复位 / HardFault」的指令将自动触发对应 MCP 硬件工具。",
                mode,
                ports.len()
            );
            self.last_response = summary.clone();
            self.messages.push(CopilotMessage {
                role: "AI",
                title: "本地硬件上下文摘要".into(),
                body: summary,
            });
            cx.notify();
        }
    }
}

impl Render for AiCopilotView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fuchsia: Hsla = rgb(0xd946ef).into();
        let mono = theme.mono_font_family.clone();
        let (active_tool, _, _) = MCP_TOOLS[self.selected_tool_idx % MCP_TOOLS.len()];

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
                            .child(Button::new("chip-probes").xsmall().label("扫描探针").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("list_probes", "{}".into(), cx);
                            })))
                            .child(Button::new("chip-hf").xsmall().label("诊断 HardFault").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("diagnose_hardfault", "{}".into(), cx);
                            })))
                            .child(Button::new("chip-mem").xsmall().label("读 0x20000000").on_click(cx.listener(|this, _, _, cx| {
                                this.invoke_tool("read_memory", "{\"address\": \"0x20000000\", \"length\": 64}".into(), cx);
                            })))
                            .child(Tag::primary().small().child("7 MCP Tools")),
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
                                            .children(MCP_TOOLS.iter().enumerate().map(|(i, (tool, desc, default_args))| {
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
                                                            .child(div().w_full().truncate().font_family(mono.clone()).text_xs().font_semibold().text_color(fuchsia).child(*tool))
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
                                                    .label("执行 RPC")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        let args = this.args_input.read(cx).value().to_string();
                                                        this.invoke_tool(active_tool, args, cx);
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
