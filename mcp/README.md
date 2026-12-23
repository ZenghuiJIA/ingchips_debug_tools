# Embedded HIL Debugger — 纯 Rust 9 合 1 Compact MCP 服务指南

本服务为大语言模型（LLM）与各类 AI 编码助手（Antigravity、Claude Code、Cursor、Windsurf、Codex、OpenCode、CCSwitch、DeepSeek Harness）提供极速、超低内存的**嵌入式硬件在环（HIL）调试与测试能力**。

默认采用纯 Rust 原生入口 **`bin/hil-native --mode stdio-mcp`**，常驻内存仅 **~11.7 MB RSS（日常 0 Python 子进程）**，提供 **9 合 1 Compact 工具集**（省 ~69% Token，100% 向后兼容全部 68 个旧工具名）、**6 个零副作用 MCP Resources** 与 **5 个实战 Prompt 模板**。

---

## 1. 运行架构与性能特征

* **通信协议**：标准 **JSON-RPC 2.0 over stdio**（单行请求上限 4 MiB，自动 `max_chars=8000` Token 截断与完整落盘）。
* **纯 Rust 零 Python 热路径（推荐默认：`bin/hil-native --mode stdio-mcp`）**：
  - `hil_probe`、`hil_svd`、`hil_diagnose`、`hil_stream`、`hil_analyze`、`hil_serial`（含 `ble_dtm`）、`hil_test` 以及 **CMSIS-Pack `.FLM` 原生烧录** 全部在 Rust 进程内直接执行；
  - 仅在显式指定 `backend="pyocd"`、未匹配 `.pack` 目标回退 PyOCD 或旧版 Python 专属能力时按需拉起 `hil-python-worker`，且**空闲 60 秒后自动退出回收内存**。
* **桌面协同桥（Desktop Bridge）**：
  - 默认 `control_mode="shared"`（MCP 共享），AI 可直接读写桌面端已打开串口，发送内容以 `[MCP]` 实时回显至桌面日志窗；支持 `client_id` 独立游标与首次读默认 `tail=true` 取最新尾部日志；
  - 桌面端切到「独占锁定（`ui_locked`）」时，所有写/控操作明确返回 `resource_busy`，仅保留只读查询。

---

## 2. MCP 完整接口能力矩阵

### 2.1 9 合 1 Compact 工具集（默认 `--mcp-profile=compact`，支持 `--mcp-profile=full`）
| Compact 工具 | 核心 `action` 与关键参数 | 典型使用时机 |
| :--- | :--- | :--- |
| **`hil_diagnose`** | 一键板级体检（`axf_path`、`port_name`、`allow_halt`） | 单片机死机、HardFault 溯源、开局摸底 |
| **`hil_probe`** | `list` / `read_mem` / `batch_read_mem` / `read_var` / `read_vars` / `write_var` / `search_mem` / `write_mem` / `write_byte` / `core_regs` / `halt` / `resume` / `step` / `set_breakpoint` / `clear_breakpoint` / `backtrace` / `capture_lcd` / `reset` / `dump` / `load` | SWD 批量内存读写、免协议 ELF 变量读写、核控/断点/回溯、显存抓取 |
| **`hil_serial`** | `list` / `open` / `close` / `send` / `read`（`port`/`port_name`, `client_id`, `tail`, `from_start`, `include_tx`）/ `send_and_expect` / **`ble_dtm`**（2-Wire DTM & HCI H4 RF 组帧/收发/计包）/ `snapshot` / `reset` / `lines` / `reconfigure` / `ui_state` | 共享串口交互、AT 握手、DTR/RTS 复位控制、BLE 射频定频收发测试 |
| **`hil_flash`** | **`list_targets`** / `flash` / `flash_and_verify` / `verify` / `erase`（支持 `backend="auto"\|"probe-rs"\|"native"\|"pyocd"`、`base_address`、`pack_path`）/ `ing_uart_flash` / `inspect` / `merge_bin` / `merge_hex` / `recover` | 纯 Rust CMSIS-Pack `.FLM` 双轨烧录与校验、INGChips UART ISP、固件合并 |
| **`hil_svd`** | `devices` / `peripherals` / `registers` / `read` / `read_all` / `write` / `write_field` / `import_pack` | CMSIS-SVD 外设寄存器与位域安全读写（避开 `WO`/`readAction=clear`） |
| **`hil_analyze`** | `capabilities` / **`resources`**（支持 `group_by`、`sort_by="total"\|"flash"\|"ram"\|"name"`、`min_bytes`、`top_n`、`filter_keyword`、`include_sections`、`include_symbols`）/ `symbols` / `functions` / `rtos` / `pc_trace` / `instrumentation` / `crash` / `power` / `start_job` / `job_status` / `job_result` / `stop_job` | ELF/MAP 精细 Flash/RAM 占用剖析、符号定位、RTOS 识别与 PC 采样热点 |
| **`hil_stream`** | `status` / `start_rtt` / `read_rtt` / `send_rtt` / `rtt_send_and_expect` / `stop_rtt` / `start_jscope` / `read_jscope` / `stop_jscope` | 原生 SWD SEGGER RTT 收发握手与 J-Scope 采样缓冲统计 |
| **`hil_test`** | `validate` / `run` / `status` / `events` / `report` / `stop` | 自动化 HIL YAML/JSON 测试计划编排与报告查询 |
| **`hil_ble`** | `adv_decode` / `adv_build` / `hci_decode` / `param_calc` / `dtm_encode` / `scan_start` / `scan_stop` / `devices` / `connect` / `disconnect` / `gatt_read` / `gatt_write` / `gatt_subscribe` | BLE 离线协议解码/广播构造/吞吐计算，及通过桌面桥共享本机蓝牙执行无线扫描与 GATT 读写 |

### 2.2 MCP Resources（6 个零副作用只读资源）
- `hil://status`：实时服务状态、Python Worker 运行态、UI 桥、串口与活跃流
- `hil://probes`：在线 SWD 探针列表（不暂停目标核）
- `hil://packs`：已注册 CMSIS-Pack 芯片、纯 Rust `.FLM` 支持状态与 SVD 绑定
- `hil://ui/state`：桌面 UI 串口会话与 `control_mode`（`shared` / `ui_locked`）
- `hil://serial/ports`：系统枚举串口清单
- `hil://capabilities`：能力矩阵声明

### 2.3 MCP Prompts（5 个内置调试工作流）
- `triage_hardfault` · `flash_and_verify` · `serial_command_test` · `inspect_peripheral_svd` · `live_watch_var_debug`

---

## 3. 一键快速部署 (MCP + Skill)

* **方式 A（推荐）**：打开桌面端 `AI-HIL-Debugger.exe`，点击右上角 **设置 → AI 集成** 一键部署全部客户端 MCP 与 Skill。
* **方式 B（命令行脚本，幂等跳过已配置项）**：
```powershell
scripts\install_mcp.bat      # 或 python scripts/deploy_mcp_to_agents.py
scripts\install_skill.bat    # 或 python scripts/install_skill.py
```
自动支持 **Antigravity / Gemini CLI**、**Claude Code**、**Claude Desktop**、**Cursor / Windsurf**、**OpenAI Codex**、**OpenCode**、**CCSwitch** 与 **DeepSeek Harness**。

---

## 4. 手动集成配置示例

### Antigravity / Gemini CLI / Claude / Cursor (`mcp_config.json` / `.claude.json` / `mcp.json`)
```json
{
  "mcpServers": {
    "embedded-hil-debugger": {
      "command": "<INSTALL_DIR>\\bin\\hil-native.exe",
      "args": ["--mode", "stdio-mcp"]
    }
  }
}
```

### OpenAI Codex (`~/.codex/config.toml`)
```toml
[mcp_servers.embedded_hil_debugger]
command = '<INSTALL_DIR>\bin\hil-native.exe'
args = ["--mode", "stdio-mcp"]
```

完整 AI 调试规程、安全红线与 JSON 调用配方见 [`skills/embedded-hil-debugger/SKILL.md`](../skills/embedded-hil-debugger/SKILL.md)。
