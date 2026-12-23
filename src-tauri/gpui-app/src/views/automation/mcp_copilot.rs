use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Entity, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::{json, Value};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static CURL_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct CopilotMessage {
    role: &'static str, // "USER" | "TOOL" | "AI"
    title: String,
    body: String,
}

const MCP_TOOLS: [(&str, &str, &str, bool); 8] = [
    (
        "hil_diagnose",
        "一键板级体检（默认 allow_halt=false 无侵入探针+串口快照；设为 true 会短暂挂起 MCU 读栈帧）",
        "{\"allow_halt\": false}",
        false,
    ),
    (
        "hil_probe",
        "SWD 探针/内存/ELF 变量/核控 (list / read_mem / batch_read_mem / read_var(s) / halt / reset)",
        "{\"action\": \"list\"}",
        false,
    ),
    (
        "hil_serial",
        "串口协同查询、打开/重配/线控、发送与 send_and_expect 匹配等待",
        "{\"action\": \"list\"}",
        false,
    ),
    (
        "hil_flash",
        "SWD 烧录 / flash_and_verify / CRC32 回读校验(verify) / 全片擦除 / ING 串口 ISP",
        "{\"action\": \"inspect\", \"file_path\": \"app.bin\"}",
        true,
    ),
    (
        "hil_svd",
        "CMSIS-SVD 外设寄存器浏览、安全读取与位域写入",
        "{\"action\": \"devices\"}",
        false,
    ),
    (
        "hil_test",
        "HIL 自动化测试计划校验与运行状态查询",
        "{\"action\": \"validate\", \"file\": \"test.hiltest.yaml\"}",
        false,
    ),
    (
        "hil_analyze",
        "离线 ELF/MAP 资源占用、符号表、RTOS 检测与 PC 采样",
        "{\"action\": \"capabilities\"}",
        false,
    ),
    (
        "hil_stream",
        "流状态查询 (status)、SEGGER RTT (start/read/send/stop) 与 J-Scope 采样",
        "{\"action\": \"status\"}",
        false,
    ),
];

/// Strict safety gate classifying any MCP tool call that mutates hardware state, halts core,
/// alters serial ports/lines, or starts intrusive SWD background streams.
pub fn is_mutating_mcp_call(tool: &str, args: &Value) -> bool {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    matches!(
        tool,
        "write_memory"
            | "write_memory_16"
            | "write_memory_64"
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
            | "open_serial_port"
            | "reconfigure_serial"
            | "set_serial_lines"
            | "send_serial_data"
            | "close_serial_port"
            | "start_rtt"
            | "start_jscope_sampling"
            | "send_rtt"
            | "rtt_send_and_expect"
    ) || (tool == "hil_diagnose"
        && args.get("allow_halt").and_then(|v| v.as_bool()) == Some(true))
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
            && matches!(
                action,
                "flash" | "flash_and_verify" | "erase" | "ing_uart_flash" | "recover"
            ))
        || (tool == "hil_svd" && matches!(action, "write" | "write_field"))
        || (tool == "hil_serial"
            && matches!(
                action,
                "open"
                    | "reconfigure"
                    | "lines"
                    | "set_lines"
                    | "reset"
                    | "send"
                    | "send_and_expect"
                    | "close"
            ))
        || (tool == "hil_stream"
            && matches!(
                action,
                "start" | "start_jscope" | "send_rtt" | "rtt_send_and_expect"
            ))
}

fn openai_compact_tool_schemas() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "hil_diagnose",
                "description": "Read-only board health snapshot when allow_halt=false; setting allow_halt=true halts MCU briefly to capture HardFault stack.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "allow_halt": { "type": "boolean" },
                        "axf_path": { "type": "string" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "hil_probe",
                "description": "SWD probe inspection, memory read/write, variable read/write, or reset.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "read_mem", "batch_read_mem", "read_var", "write_mem", "reset"] },
                        "address": { "type": "string" },
                        "count": { "type": "integer" },
                        "value": { "type": "string" }
                    },
                    "required": ["action"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "hil_serial",
                "description": "Inspect or interact with active UART serial ports directly via in-process shared bridge (works even when Desktop UI has the port open).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "ui_state", "read", "snapshot", "send", "send_and_expect", "ble_dtm", "open", "close", "reconfigure", "reset", "lines"] },
                        "port_name": { "type": "string", "description": "Serial port name e.g. COM3 (optional if only one port is open)" },
                        "client_id": { "type": "string" },
                        "baudrate": { "type": "integer" },
                        "data": { "type": "string" },
                        "append_crlf": { "type": "boolean" },
                        "expect": { "type": "string" },
                        "is_regex": { "type": "boolean" },
                        "timeout_ms": { "type": "integer" },
                        "include_tx": { "type": "boolean" },
                        "tail": { "type": "boolean" },
                        "from_start": { "type": "boolean" },
                        "dtm_mode": { "type": "string", "enum": ["two_wire", "hci_h4"] },
                        "dtm_cmd": { "type": "string", "enum": ["reset", "rx_test", "tx_test", "test_end"] },
                        "channel": { "type": "integer" },
                        "length": { "type": "integer" },
                        "payload": { "type": "integer" },
                        "phy": { "type": "integer" },
                        "dry_run": { "type": "boolean" }
                    },
                    "required": ["action"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "hil_svd",
                "description": "Read CMSIS-SVD peripheral registers or bitfields.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["devices", "peripherals", "registers", "read", "write"] },
                        "device_name": { "type": "string" },
                        "peripheral_name": { "type": "string" },
                        "register_name": { "type": "string" },
                        "value": { "type": "string" }
                    },
                    "required": ["action"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "hil_analyze",
                "description": "Analyze ELF/MAP sections & symbols with fine-grained filters, RTOS kernel, or sample PC hotspots.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["capabilities", "resources", "symbols", "functions", "rtos", "pc_trace"] },
                        "file_path": { "type": "string" },
                        "group_by": { "type": "string", "enum": ["all", "section", "symbol", "module"] },
                        "sort_by": { "type": "string", "enum": ["total", "flash", "ram", "name"] },
                        "min_bytes": { "type": "integer" },
                        "top_n": { "type": "integer" },
                        "filter_keyword": { "type": "string" }
                    },
                    "required": ["action"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "hil_flash",
                "description": "List CMSIS-Pack targets, inspect, verify, flash (dual-track pure-Rust .FLM / PyOCD), or erase firmware (mutating actions require user confirmation).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list_targets", "inspect", "verify", "flash", "flash_and_verify", "erase"] },
                        "backend": { "type": "string", "enum": ["auto", "probe-rs", "native", "pyocd"] },
                        "file_path": { "type": "string" },
                        "target_override": { "type": "string" },
                        "pack_path": { "type": "string" },
                        "base_address": { "type": "string" }
                    },
                    "required": ["action"]
                }
            }
        }
    ])
}

enum LlmAgentResult {
    Completed {
        steps: Vec<CopilotMessage>,
        final_answer: String,
    },
    AwaitingApproval {
        steps: Vec<CopilotMessage>,
        tool: String,
        args: Value,
    },
}

fn call_openai_chat_via_curl(
    base_url: &str,
    api_key: &str,
    payload: &Value,
) -> Result<Value, String> {
    let trimmed_base = if base_url.trim().is_empty() {
        "https://api.openai.com/v1"
    } else {
        base_url.trim().trim_end_matches('/')
    };
    let endpoint = if trimmed_base.ends_with("/chat/completions") {
        trimmed_base.to_string()
    } else {
        format!("{}/chat/completions", trimmed_base)
    };

    let seq = CURL_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let body_path = std::env::temp_dir().join(format!("ai_hil_llm_req_{}_{}.json", pid, seq));
    let cfg_path = std::env::temp_dir().join(format!("ai_hil_llm_hdr_{}_{}.cfg", pid, seq));

    let body_bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    fs::write(&body_path, &body_bytes).map_err(|e| format!("写入请求临时文件失败: {}", e))?;

    let safe_key = api_key.trim().replace('"', "");
    let curl_cfg = format!(
        "header = \"Content-Type: application/json\"\nheader = \"Authorization: Bearer {}\"\n",
        safe_key
    );
    fs::write(&cfg_path, curl_cfg.as_bytes()).map_err(|e| {
        let _ = fs::remove_file(&body_path);
        format!("写入认证头临时文件失败: {}", e)
    })?;

    let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = Command::new(curl_bin);
    cmd.arg("-sS")
        .arg("--max-time")
        .arg("45")
        .arg("-X")
        .arg("POST")
        .arg(&endpoint)
        .arg("-K")
        .arg(&cfg_path)
        .arg("--data-binary")
        .arg(format!("@{}", body_path.display()));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    let output = cmd.output();
    let _ = fs::remove_file(&body_path);
    let _ = fs::remove_file(&cfg_path);

    let out = output.map_err(|e| format!("调用系统 curl 失败: {}", e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("HTTP 请求失败 ({}): {}", out.status, stderr.trim()));
    }
    let resp: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        let preview = String::from_utf8_lossy(&out.stdout);
        format!(
            "解析 LLM JSON 响应失败 ({}): {}",
            e,
            preview.chars().take(240).collect::<String>()
        )
    })?;
    if let Some(err_obj) = resp.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("API 返回错误");
        return Err(format!("LLM API 错误: {}", msg));
    }
    Ok(resp)
}

pub(crate) fn dispatch_copilot_tool(
    backend: &DesktopBackend,
    label: String,
    tool_name: &str,
    parsed: Value,
) -> Result<Value, String> {
    if tool_name == "hil_serial" {
        return backend.bridge.dispatch_compact_serial_local(&parsed);
    }
    if matches!(
        tool_name,
        "list_serial_ports"
            | "open_serial_port"
            | "close_serial_port"
            | "send_serial_data"
            | "read_serial_data"
            | "get_serial_snapshot"
            | "set_serial_lines"
            | "reconfigure_serial"
            | "reset_serial"
            | "get_ui_state"
    ) {
        let resp = backend.bridge.handle_in_process_action(tool_name, &parsed);
        if resp.get("status").and_then(|v| v.as_str()) == Some("error") {
            return Err(resp
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Serial bridge action failed")
                .to_string());
        }
        return Ok(resp);
    }
    Arc::clone(&backend.debug_probe).call_daemon_swd_tool(label, tool_name, parsed)
}

fn run_llm_diagnostic_session(
    backend: DesktopBackend,
    base_url: String,
    model: String,
    api_key: String,
    user_prompt: String,
) -> Result<LlmAgentResult, String> {
    let snap = backend.workspace.snapshot();
    let ports = backend.serial.active_ports();
    let sys_prompt = format!(
        "你是 INGChips & ARM Cortex-M 嵌入式硬件在环 (HIL) 智能诊断助手。\n\
         当前工作区上下文: 目标芯片 `{}`, SWD 时钟 `{} kHz`, 调试引擎 `{}`, ELF `{:?}`, 已打开串口 `{:?}`。\n\
         安全铁律: 只读查询工具可自动调用定位故障；除非用户明确要求，否则不要主动调用烧录/擦除/复位/写内存工具。若必须调用变更类工具，系统会拦截并交由工程师人工点击批准。",
        snap.target_mcu,
        snap.swd_clock_khz,
        backend.debug_probe.mode().label(),
        snap.elf_path,
        ports
    );

    let model_name = if model.trim().is_empty() {
        "gpt-4o-mini".to_string()
    } else {
        model.trim().to_string()
    };
    let tools = openai_compact_tool_schemas();
    let mut conv = vec![
        json!({ "role": "system", "content": sys_prompt }),
        json!({ "role": "user", "content": user_prompt }),
    ];
    let mut steps = Vec::new();

    for _round in 0..3 {
        let req = json!({
            "model": model_name,
            "messages": conv,
            "tools": tools,
            "temperature": 0.2
        });
        let resp = call_openai_chat_via_curl(&base_url, &api_key, &req)?;
        let msg = resp
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .cloned()
            .ok_or_else(|| "LLM 响应缺少 choices[0].message".to_string())?;

        let content_text = msg
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let tool_calls = msg
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        if tool_calls.is_empty() {
            let answer = if content_text.is_empty() {
                "诊断完成（模型未返回额外文本）。".into()
            } else {
                content_text
            };
            return Ok(LlmAgentResult::Completed {
                steps,
                final_answer: answer,
            });
        }

        conv.push(msg);

        for tc in tool_calls {
            let call_id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("call_0")
                .to_string();
            let fn_obj = tc.get("function").cloned().unwrap_or(Value::Null);
            let fn_name = fn_obj
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let raw_args = fn_obj
                .get("arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            let mut parsed_args: Value =
                serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
            if fn_name == "hil_diagnose" && parsed_args.get("allow_halt").is_none() {
                parsed_args["allow_halt"] = json!(false);
            }

            // Mandatory Human-in-the-Loop Gate for ANY mutating hardware call!
            if is_mutating_mcp_call(&fn_name, &parsed_args) {
                if !content_text.is_empty() {
                    steps.push(CopilotMessage {
                        role: "AI",
                        title: "AI 诊断说明".into(),
                        body: content_text,
                    });
                }
                steps.push(CopilotMessage {
                    role: "AI",
                    title: format!("⚠️ 已拦截硬件变更请求 `{}`（等待人工审批）", fn_name),
                    body: format!(
                        "AI 请求执行会改变硬件状态的操作:\n工具: `{}`\n参数: {}\n请检查下方黄色确认栏并决定是否批准执行。",
                        fn_name, parsed_args
                    ),
                });
                return Ok(LlmAgentResult::AwaitingApproval {
                    steps,
                    tool: fn_name,
                    args: parsed_args,
                });
            }

            // Safe read-only diagnostic call: auto-execute (in-process for serial, RAII SWD guard for probe)
            steps.push(CopilotMessage {
                role: "TOOL",
                title: format!("AI 只读诊断 → {}", fn_name),
                body: parsed_args.to_string(),
            });
            let tool_out = match dispatch_copilot_tool(
                &backend,
                format!("AI Copilot: {}", fn_name),
                &fn_name,
                parsed_args,
            ) {
                Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
                Err(e) => format!("{{\"error\": {:?}}}", e),
            };
            let truncated: String = tool_out.chars().take(6000).collect();
            steps.push(CopilotMessage {
                role: "AI",
                title: format!("{} 采样摘要", fn_name),
                body: truncated.clone(),
            });
            conv.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": truncated
            }));
        }
    }

    Ok(LlmAgentResult::Completed {
        steps,
        final_answer: "已完成 3 轮只读硬件取证，请参考上方工具采样数据；如需进一步操作可继续追问。".into(),
    })
}

pub struct AiCopilotView {
    backend: DesktopBackend,
    selected_tool_idx: usize,
    show_api_drawer: bool,
    api_base_input: Entity<InputState>,
    api_model_input: Entity<InputState>,
    api_key_input: Entity<InputState>,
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
        let cfg = backend.config.get();
        let args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("{\"allow_halt\": false}")
                .placeholder("JSON-RPC 参数 (如 {\"action\": \"read_mem\", \"address\": \"0x20000000\", \"count\": 64})")
        });
        let chat_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "输入自然语言诊断问题（已配 API Key 时激活 AI 诊断）或 `/tool <工具名> <JSON>`...",
            )
        });
        let api_base_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("OpenAI 兼容 Base URL (如 https://api.openai.com/v1)");
            if !cfg.ai_api_base_url.is_empty() {
                st.set_value(cfg.ai_api_base_url.clone(), window, cx);
            }
            st
        });
        let api_model_input = cx.new(|cx| {
            let mut st =
                InputState::new(window, cx).placeholder("模型名 (如 gpt-4o-mini / deepseek-chat)");
            if !cfg.ai_api_model.is_empty() {
                st.set_value(cfg.ai_api_model.clone(), window, cx);
            }
            st
        });
        let api_key_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .masked(true)
                .placeholder("API Key (仅保存在本机配置，绝不随工程导出)");
            if !cfg.ai_api_key.is_empty() {
                st.set_value(cfg.ai_api_key.clone(), window, cx);
            }
            st
        });

        let sub = cx.subscribe_in(
            &chat_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.handle_chat_submit(window, cx);
                }
            },
        );

        Self {
            backend,
            selected_tool_idx: 0,
            show_api_drawer: false,
            api_base_input,
            api_model_input,
            api_key_input,
            args_input,
            chat_input,
            last_response: "双模 AI Copilot & Compact MCP 硬件调试台已就绪。\n• 未配置 API Key 时作为「原生 MCP JSON-RPC 调试台」运行；\n• 配置 OpenAI 兼容 API Key 后自动激活智能诊断，只读取证自动执行，任何写内存/烧录/复位/改串口动作强制进入人工审批栏！".into(),
            messages: vec![CopilotMessage {
                role: "AI",
                title: "双模 AI Copilot & 原生 Compact MCP 调试台就绪".into(),
                body: "默认参数已设为无侵入 `{\"allow_halt\": false}`。点击右上角「API 设置」可接入 OpenAI / DeepSeek / 本地 Ollama 接口；所有硬件变更工具均受强制人工确认门控保护。".into(),
            }],
            pending_confirm: None,
            in_flight: false,
            _sub: sub,
        }
    }

    fn save_api_config(&mut self, cx: &mut Context<Self>) {
        let base = self.api_base_input.read(cx).value().trim().to_string();
        let model = self.api_model_input.read(cx).value().trim().to_string();
        let key = self.api_key_input.read(cx).value().trim().to_string();
        let has_key = !key.is_empty();
        self.backend.config.update(move |cfg| {
            cfg.ai_api_base_url = base;
            cfg.ai_api_model = model;
            cfg.ai_api_key = key;
        });
        if has_key {
            self.backend
                .notify_success("已保存 AI API 配置，智能诊断模式已激活");
        } else {
            self.backend
                .notify_info("已清空 API Key，已切回本地 MCP JSON-RPC 调试台模式");
        }
        self.show_api_drawer = false;
        cx.notify();
    }

    fn invoke_tool(
        &mut self,
        tool: String,
        args_text: String,
        bypass_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        let mut parsed: Value = match serde_json::from_str(if args_text.trim().is_empty() {
            "{}"
        } else {
            args_text.trim()
        }) {
            Ok(v) => v,
            Err(e) => {
                let err_msg = format!("JSON 参数解析失败: {}", e);
                self.last_response = err_msg.clone();
                self.backend.notify_error(err_msg);
                cx.notify();
                return;
            }
        };
        if tool == "hil_diagnose" && parsed.get("allow_halt").is_none() {
            parsed["allow_halt"] = json!(false);
        }

        if !bypass_confirm && is_mutating_mcp_call(&tool, &parsed) {
            self.pending_confirm = Some((tool.clone(), parsed.clone()));
            self.messages.push(CopilotMessage {
                role: "AI",
                title: format!("⚠️ 安全确认：即将执行硬件变更 `{}`", tool),
                body: format!(
                    "参数: {}\n请点击下方「确认执行」按钮，或点击「取消」放弃本次操作。",
                    parsed
                ),
            });
            cx.notify();
            return;
        }
        self.pending_confirm = None;
        self.execute_confirmed_tool(tool, parsed, cx);
    }

    fn execute_confirmed_tool(&mut self, tool: String, parsed: Value, cx: &mut Context<Self>) {
        if self.in_flight {
            self.backend
                .notify_warn("当前已有 MCP/AI 任务正在执行，请等待返回");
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
                    dispatch_copilot_tool(
                        &backend,
                        format!("MCP Console: {}", tool_name),
                        &tool_name,
                        parsed,
                    )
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
                while v.messages.len() > 80 {
                    v.messages.remove(0);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_chat_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_flight {
            self.backend.notify_warn("正在等待上一条请求返回，请稍候");
            return;
        }
        let prompt = self.chat_input.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        self.chat_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.messages.push(CopilotMessage {
            role: "USER",
            title: "工程师输入".into(),
            body: prompt.clone(),
        });

        // 1. Explicit `/tool <name> [json]` syntax works in both modes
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

        // 2. Dual-Mode Check: if `ai_api_key` is configured in ConfigStore, dispatch to OpenAI-compatible LLM
        let cfg = self.backend.config.get();
        if !cfg.ai_api_key.trim().is_empty() {
            self.in_flight = true;
            cx.notify();
            let backend = self.backend.clone();
            let base_url = cfg.ai_api_base_url.clone();
            let model = cfg.ai_api_model.clone();
            let api_key = cfg.ai_api_key.clone();
            cx.spawn(async move |view, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        run_llm_diagnostic_session(backend, base_url, model, api_key, prompt)
                    })
                    .await;
                let _ = view.update(cx, |v, cx| {
                    v.in_flight = false;
                    match res {
                        Ok(LlmAgentResult::Completed {
                            steps,
                            final_answer,
                        }) => {
                            v.messages.extend(steps);
                            v.last_response = final_answer.clone();
                            v.messages.push(CopilotMessage {
                                role: "AI",
                                title: "AI 智能诊断结论".into(),
                                body: final_answer,
                            });
                        }
                        Ok(LlmAgentResult::AwaitingApproval { steps, tool, args }) => {
                            v.messages.extend(steps);
                            v.pending_confirm = Some((tool, args));
                        }
                        Err(e) => {
                            v.last_response = e.clone();
                            v.messages.push(CopilotMessage {
                                role: "AI",
                                title: "AI 接口请求失败".into(),
                                body: e.clone(),
                            });
                            v.backend.notify_error(e);
                        }
                    }
                    while v.messages.len() > 80 {
                        v.messages.remove(0);
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        // 3. Local Native MCP Console Mode (No API Key configured)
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

        if !is_negated_or_question
            && (prompt == "扫描探针" || lower == "list probes" || lower == "probes")
        {
            self.invoke_tool("hil_probe".into(), "{\"action\":\"list\"}".into(), true, cx);
            return;
        }

        let active_ports = self.backend.serial.active_ports();
        let mode = self.backend.debug_probe.mode().label();
        let shared = if self.backend.bridge.is_mcp_shared() {
            "MCP 共享"
        } else {
            "独占锁定"
        };
        let summary = format!(
            "当前处于【原生 MCP JSON-RPC 调试台】模式（未配置外部 LLM API Key）：\n\
             • Debug 引擎: {} · 目标芯片: {}\n\
             • 桌面协同桥: {} (已打开串口: {})\n\
             • 显式调用示例: `/tool hil_probe {{\"action\":\"read_mem\",\"address\":\"0x20000000\",\"count\":64}}`\n\
             • 如需开启自然语言智能诊断，请点击右上角「API 设置」填入 OpenAI 兼容接口密钥（或在外部 Claude Code / Cursor 中粘贴「复制 MCP 配置」）。",
            mode,
            self.backend.workspace.target_mcu(),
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
            title: "原生 MCP 调试台指引".into(),
            body: summary,
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_exercise_safety_gate_and_api_drawer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 1. Mutating MCP call without `bypass_confirm` MUST block into `pending_confirm`!
        self.invoke_tool(
            "hil_probe".into(),
            r#"{"action":"write_mem","address":"0x20000000","value":"0x12345678"}"#.into(),
            false,
            cx,
        );
        let gated = self
            .pending_confirm
            .as_ref()
            .map(|(t, _)| t == "hil_probe")
            .unwrap_or(false);

        // 2. Toggle API drawer & round-trip API config save/clear
        self.show_api_drawer = true;
        self.api_base_input
            .update(cx, |i, cx| i.set_value("https://api.example.test/v1", window, cx));
        self.api_model_input
            .update(cx, |i, cx| i.set_value("gpt-4o-mini", window, cx));
        self.api_key_input
            .update(cx, |i, cx| i.set_value("sk-test-redacted", window, cx));
        self.save_api_config(cx);
        assert_eq!(self.backend.config.get().ai_api_model, "gpt-4o-mini");

        self.api_key_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        self.save_api_config(cx);
        assert!(self.backend.config.get().ai_api_key.is_empty());
        cx.notify();
        gated
    }
}

impl Render for AiCopilotView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let fuchsia: Hsla = sem.pink;
        let amber: Hsla = sem.warning;
        let mono = theme.mono_font_family.clone();
        let (active_tool, _, _, _) = MCP_TOOLS[self.selected_tool_idx % MCP_TOOLS.len()];
        let cfg = self.backend.config.get();
        let llm_enabled = !cfg.ai_api_key.trim().is_empty();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            // Header + Mode Badge + Quick Prompt Chips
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
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(div().text_sm().font_bold().child(loc_text(
                                                "AI Copilot & 原生 MCP 工具控制台",
                                                "AI Copilot & 原生 MCP 工具控制台",
                                                "AI Copilot & Native MCP Console",
                                            )))
                                            .child(if llm_enabled {
                                                Tag::success().xsmall().child(format!(
                                                    "AI 智能诊断已连接 ({})",
                                                    if cfg.ai_api_model.trim().is_empty() {
                                                        "gpt-4o-mini"
                                                    } else {
                                                        cfg.ai_api_model.trim()
                                                    }
                                                ))
                                            } else {
                                                Tag::info()
                                                    .xsmall()
                                                    .child("原生 MCP JSON-RPC 调试台")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(rem_px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child("双模引擎 · 只读取证自动执行，写内存/烧录/复位/改串口强制人工确认"),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("chip-probes")
                                    .xsmall()
                                    .label("扫描探针")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.invoke_tool(
                                            "hil_probe".into(),
                                            "{\"action\": \"list\"}".into(),
                                            true,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("chip-hf-readonly")
                                    .xsmall()
                                    .label("无侵入体检")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.invoke_tool(
                                            "hil_diagnose".into(),
                                            "{\"allow_halt\": false}".into(),
                                            true,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("chip-mem")
                                    .xsmall()
                                    .label("读 0x20000000")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.invoke_tool(
                                            "hil_probe".into(),
                                            "{\"action\": \"read_mem\", \"address\": \"0x20000000\", \"count\": 64}".into(),
                                            true,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("chip-api-cfg")
                                    .xsmall()
                                    .when(self.show_api_drawer, |b| b.primary())
                                    .icon(IconName::Settings2)
                                    .label("API 设置")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_api_drawer = !this.show_api_drawer;
                                        if this.show_api_drawer {
                                            let latest = this.backend.config.get();
                                            this.api_base_input.update(cx, |st, cx| {
                                                st.set_value(
                                                    latest.ai_api_base_url.clone(),
                                                    window,
                                                    cx,
                                                )
                                            });
                                            this.api_model_input.update(cx, |st, cx| {
                                                st.set_value(
                                                    latest.ai_api_model.clone(),
                                                    window,
                                                    cx,
                                                )
                                            });
                                            this.api_key_input.update(cx, |st, cx| {
                                                st.set_value(latest.ai_api_key.clone(), window, cx)
                                            });
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("chip-copy-mcp")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label("复制 MCP 配置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let bin_name = if cfg!(windows) {
                                            "hil-native.exe"
                                        } else {
                                            "hil-native"
                                        };
                                        let exe_dir = std::env::current_exe()
                                            .ok()
                                            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                                            .unwrap_or_default();
                                        let candidates = [
                                            exe_dir.join("bin").join(bin_name),
                                            exe_dir.join(bin_name),
                                            exe_dir.parent().map(|p| p.join("bin").join(bin_name)).unwrap_or_default(),
                                        ];
                                        let cmd_path = candidates
                                            .into_iter()
                                            .find(|p| p.is_file())
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| bin_name.to_string());
                                        let cfg_json = json!({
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
                                        let pretty =
                                            serde_json::to_string_pretty(&cfg_json).unwrap_or_default();
                                        cx.write_to_clipboard(ClipboardItem::new_string(pretty));
                                        this.backend
                                            .notify_success("已复制 stdio MCP 客户端配置 JSON");
                                    })),
                            ),
                    ),
            )
            // Collapsible OpenAI-compatible API Configuration Bar
            .when(self.show_api_drawer, |this| {
                this.child(
                    h_flex()
                        .p_2p5()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .rounded_xl()
                        .border_1()
                        .border_color(fuchsia.opacity(0.5))
                        .bg(theme.secondary)
                        .child(
                            div()
                                .w(rem_px(250.))
                                .child(Input::new(&self.api_base_input).xsmall()),
                        )
                        .child(
                            div()
                                .w(rem_px(170.))
                                .child(Input::new(&self.api_model_input).xsmall()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(rem_px(180.))
                                .child(Input::new(&self.api_key_input).xsmall()),
                        )
                        .child(
                            Button::new("mcp-save-api")
                                .xsmall()
                                .primary()
                                .label("保存并应用")
                                .on_click(cx.listener(|this, _, _, cx| this.save_api_config(cx))),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: 8 Compact MCP Tool Cards + Editable JSON Arguments
                    .child(
                        v_flex()
                            .w(rem_px(330.))
                            .h_full()
                            .flex_shrink_0()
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
                                        v_flex().gap_1p5().children(
                                            MCP_TOOLS.iter().enumerate().map(
                                                |(idx, (tool, desc, default_args, is_destructive))| {
                                                    let active = idx == self.selected_tool_idx;
                                                    let da = (*default_args).to_string();
                                                    v_flex()
                                                        .id(("mcp-tool-card", idx))
                                                        .p_2()
                                                        .gap_0p5()
                                                        .rounded_lg()
                                                        .cursor_pointer()
                                                        .border_1()
                                                        .border_color(if active {
                                                            fuchsia
                                                        } else {
                                                            theme.border
                                                        })
                                                        .bg(if active {
                                                            fuchsia.opacity(0.14)
                                                        } else {
                                                            theme.background
                                                        })
                                                        .hover(|s| {
                                                            s.border_color(fuchsia.opacity(0.65))
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.selected_tool_idx = idx;
                                                                this.args_input.update(
                                                                    cx,
                                                                    |st, cx| {
                                                                        st.set_value(
                                                                            da.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    div()
                                                                        .truncate()
                                                                        .font_family(mono.clone())
                                                                        .text_xs()
                                                                        .font_semibold()
                                                                        .text_color(fuchsia)
                                                                        .child(*tool),
                                                                )
                                                                .when(*is_destructive, |el| {
                                                                    el.child(
                                                                        Tag::warning()
                                                                            .xsmall()
                                                                            .child("需确认"),
                                                                    )
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .w_full()
                                                                .text_size(rem_px(10.5))
                                                                .text_color(theme.muted_foreground)
                                                                .child(*desc),
                                                        )
                                                },
                                            ),
                                        ),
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
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .child(format!("参数 ({})", active_tool)),
                                            )
                                            .child(
                                                Button::new("mcp-run-custom")
                                                    .xsmall()
                                                    .primary()
                                                    .disabled(self.in_flight)
                                                    .label(if self.in_flight {
                                                        "执行中..."
                                                    } else {
                                                        "执行 RPC"
                                                    })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        let args = this
                                                            .args_input
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        this.invoke_tool(
                                                            active_tool.to_string(),
                                                            args,
                                                            false,
                                                            cx,
                                                        );
                                                    })),
                                            ),
                                    )
                                    .child(Input::new(&self.args_input).xsmall()),
                            ),
                    )
                    // Right: Conversational Copilot Stream + Human Approval Bar + Prompt Bar
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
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
                                            .child(format!(
                                                "Copilot 对话流与 JSON-RPC 响应 ({})",
                                                active_tool
                                            )),
                                    )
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
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                this.last_response.clone(),
                                                            ),
                                                        );
                                                        this.backend.notify_info(
                                                            "已复制最新响应内容",
                                                        );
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
                                        v_flex().gap_2().children(self.messages.iter().map(|m| {
                                            let accent: Hsla = match m.role {
                                                "USER" => sem.info,
                                                "TOOL" => amber,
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
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_size(rem_px(10.))
                                                                .font_bold()
                                                                .text_color(accent)
                                                                .child(m.role),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_xs()
                                                                .font_semibold()
                                                                .child(m.title.clone()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .font_family(mono.clone())
                                                        .text_size(rem_px(11.))
                                                        .text_color(theme.foreground)
                                                        .child(m.body.clone()),
                                                )
                                        })),
                                    ),
                            )
                            .when_some(self.pending_confirm.clone(), |this, (tool_c, val_c)| {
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
                                                    "⚠️ 人工审批：确认允许执行硬件变更 `{}` {} ?",
                                                    tool_c, val_c
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap_1p5()
                                                .child(
                                                    Button::new("mcp-confirm-ok")
                                                        .xsmall()
                                                        .danger()
                                                        .disabled(self.in_flight)
                                                        .label("确认执行")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some((t, v)) =
                                                                    this.pending_confirm.take()
                                                                {
                                                                    this.execute_confirmed_tool(
                                                                        t, v, cx,
                                                                    );
                                                                }
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new("mcp-confirm-cancel")
                                                        .xsmall()
                                                        .ghost()
                                                        .label("拒绝")
                                                        .on_click(cx.listener(
                                                            |this, _, _, cx| {
                                                                this.pending_confirm = None;
                                                                this.backend.notify_info(
                                                                    "已拒绝执行硬件变更操作",
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                ),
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
                                            .disabled(self.in_flight)
                                            .label(if self.in_flight {
                                                "思考中..."
                                            } else if llm_enabled {
                                                "AI 诊断"
                                            } else {
                                                "发送指令"
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.handle_chat_submit(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutating_mcp_gate_catches_serial_open_reconfigure_lines_and_stream_starts() {
        assert!(!is_mutating_mcp_call(
            "hil_diagnose",
            &json!({"allow_halt": false})
        ));
        assert!(is_mutating_mcp_call(
            "hil_diagnose",
            &json!({"allow_halt": true})
        ));
        assert!(!is_mutating_mcp_call(
            "hil_probe",
            &json!({"action": "read_mem", "address": "0x20000000", "count": 16})
        ));
        assert!(is_mutating_mcp_call(
            "hil_probe",
            &json!({"action": "write_mem", "address": "0x20000000", "value": "0x1234"})
        ));
        for act in ["open", "reconfigure", "set_lines", "reset", "send", "close"] {
            assert!(
                is_mutating_mcp_call("hil_serial", &json!({ "action": act })),
                "hil_serial action={} must require confirmation",
                act
            );
        }
        assert!(!is_mutating_mcp_call(
            "hil_serial",
            &json!({"action": "list"})
        ));
        for act in ["start", "start_jscope", "send_rtt", "rtt_send_and_expect"] {
            assert!(
                is_mutating_mcp_call("hil_stream", &json!({ "action": act })),
                "hil_stream action={} must require confirmation",
                act
            );
        }
        assert!(!is_mutating_mcp_call(
            "hil_stream",
            &json!({"action": "status"})
        ));
    }
}
