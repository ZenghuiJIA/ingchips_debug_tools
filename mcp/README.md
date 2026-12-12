# Embedded HIL Debugger - MCP (Model Context Protocol) 服务使用指南

本服务为大语言模型（LLM）与各类 AI 编码助手（如 Claude Code, Cursor, Windsurf, CCSwitch, Antigravity, OpenCode, Codex）提供无侵入式的**嵌入式硬件在环（HIL）控制与调试能力**。

通过 Rust runtime (`hil-native`)、GPUI Desktop Bridge（带鉴权令牌的本地协同桥）和受限 Python probe worker 共享同一套资源状态，AI 助手默认使用 **8 合 1 Compact MCP 工具集**（省 ~69% Token，支持 `--mcp-profile=full` 切换完整 50+ 工具列表，且全部旧工具名 100% 向后兼容）读取 UI 已采集的串口/调试快照，并在明确获得资源所有权后执行固件烧录、符号变量读写、寄存器读写、内核复位以及 Cortex-M 硬故障（HardFault）诊断。当 UI 切换为“独占锁定”模式时，MCP 写入操作会被拒绝并返回 `resource_busy`。

---

## 1. 核心架构与运行方式

* **通信协议**：基于标准 **JSON-RPC 2.0** over `stdio`（标准输入输出）；
* **独立运行**：支持两种运行形态：
  1. **Rust 原生发布形态（推荐）**：`bin/hil-native.exe --mode stdio-mcp`（串口、UI 共享、离线分析和 HIL 计划不启动 Python）；
  2. **兼容二进制形态**：`bin/hil-daemon-x86_64-pc-windows-msvc.exe --mode stdio-mcp`（旧入口，硬件探针能力仍可用）；
  3. **Python 源码形态**：`python src-tauri/daemon/daemon_entry.py --mode stdio-mcp`（仅在没有原生二进制时使用，需 `pyocd`、`pyserial`）。
* **兼容模式延迟加载**：Python daemon 启动时只加载 MCP、文件和 UI bridge 基础代码；PyOCD/J-Link、CMSIS-Pack、pyserial、IntelHex 和 HIL runner 在首次调用对应工具时才加载。UI bridge 可用时，串口只读请求不会加载 pyserial。
* **物理依赖**：USB 连接的 DAPLink / CMSIS-DAP 调试器（支持 ARM Cortex-M0/M3/M4/M7/M33 全系，如 STM32, RP2040, NRF52, ING918 等）。

---

## 2. 核心 MCP 工具清单 (Compact 默认 8 工具 + Legacy 全量兼容)

默认 `--mcp-profile=compact`（可通过 `--mcp-profile=full` 或 `AI_HIL_MCP_PROFILE=full` 切换全量 68 工具）暴露 8 个面向 AI Agent 的复合工具，并支持 MCP `resources/list`（`hil://status`、`hil://capabilities`、`hil://ui/state`、`hil://serial/ports`）与 `prompts/list`（`triage_hardfault`、`flash_and_verify`、`serial_command_test`）：

| Compact MCP 工具 | 核心能力与常用 `action` | 常见使用时机 |
| :--- | :--- | :--- |
| **`hil_diagnose`** | **一键板级体检**：1 次返回探针、串口、Cortex-M 寄存器、HardFault CFSR/HFSR/BFAR 与串口尾部日志（支持 `allow_halt=false`） | 单片机死机、卡死、首次排查板子状态 |
| **`hil_probe`** | `list` / `read_mem` / `batch_read_mem` / `read_var` / `read_vars` / `write_var` / `search_mem` / `write_mem` / `write_byte` / `core_regs` / `halt` / `resume` / `step` / `set_breakpoint` / `clear_breakpoint` / `backtrace` / `capture_lcd` / `reset` / `dump` / `load` | SWD 批量读内存、按 ELF 符号读写变量、核控/断点/栈回溯、抓显存、复位 |
| **`hil_serial`** | `list` / `open` / `close` / `send` / `read` / `send_and_expect` / `snapshot` / `reset` / `lines` / `reconfigure` / `ui_state` | 与 GPUI 桌面串口协同收发、AT 握手、DTR/RTS 控制 |
| **`hil_flash`** | `flash` / `flash_and_verify` / `verify` / `erase` / `ing_uart_flash` / `inspect` / `merge_bin` / `merge_hex` / `recover` | SWD 烧录/一键烧录校验/CRC32回读校验/擦除、INGChips 串口 ISP 烧录、固件合并 |
| **`hil_svd`** | `devices` / `peripherals` / `registers` / `read` / `read_all` / `write` / `write_field` / `import_pack` | CMSIS-SVD 外设寄存器与安全位域读写 |
| **`hil_test`** | `validate` / `run` / `status` / `events` / `report` / `stop` | 自动化 HIL 测试计划编排与报告查询 |
| **`hil_analyze`** | `capabilities` / `resources` / `symbols` / `functions` / `rtos` / `pc_trace` / `instrumentation` / `crash` / `power` / `start_job` / `job_status` / `job_result` / `stop_job` | ELF/MAP 静态资源分析、RTOS 内核识别、PC 采样热点、离线分析 |
| **`hil_stream`** | `status` / `start_rtt` / `read_rtt` / `send_rtt` / `rtt_send_and_expect` / `stop_rtt` / `start_jscope` / `read_jscope` / `stop_jscope` | 流状态查询、SEGGER RTT 收发/握手与 J-Scope 采样缓冲读取与统计 |

> 桌面协同说明：GPUI 桌面端默认开启 `control_mode="shared"`（MCP 共享），允许 MCP 对已打开串口执行共收共发与复位；`close_serial_port` 对桌面端自有会话执行无损 `detached` 分离；切到「独占锁定 (`ui_locked`)」时写入/控制返回 `resource_busy`。

---

## 3. 一键快速部署 (One-Click Installation)

在项目根目录中运行：

```cmd
scripts\install_mcp.bat
```

脚本将自动探测您系统上已安装的各种 Agent 工具，并自动完成注册与热配置：
* ✅ **CCSwitch**：自动注入 SQLite 数据库 `~/.cc-switch/cc-switch.db`，并打上 `embedded`、`hil`、`swd` 标签；
* ✅ **DeepSeek Harness**：自动注入 `~/.ohdsh/profiles/desktop/cordis.patch.yml` 与 `web/cordis.patch.yml`；
* ✅ **Claude Code**：自动配置 `~/.claude.json` 中的 `mcpServers`；
* ✅ **Claude Desktop**：自动配置 `%APPDATA%\Claude\claude_desktop_config.json`；
* ✅ **Cursor / Windsurf**：兼容标准 `mcp.json`；
* ✅ **OpenAI Codex**：自动配置 `~/.codex/config.toml`；
* ✅ **OpenCode**：自动配置 `~/.config/opencode/opencode.json`；
* ✅ **Gemini / Antigravity CLI**：自动配置 `~/.gemini/config/mcp_config.json`。

> 💡 **防重复安装保障**：安装脚本具备完全的幂等性校验机制，若对应 Agent 已注册该 MCP 服务且配置一致，将自动跳过，绝不产生重复写入或冗余备份。

---

## 4. 手动集成配置指南 (Manual Configuration)

若需手动配置某款 AI 客户端，请参考以下配置片段：

### 4.1 Claude Desktop (`claude_desktop_config.json`)
文件路径：`%APPDATA%\Claude\claude_desktop_config.json`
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

### 4.2 Claude Code (`.claude.json`)
文件路径：`~/.claude.json`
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

### 4.3 Cursor / Windsurf (`mcp.json`)
文件路径：项目根目录 `.cursor/mcp.json` 或用户全局 `~/.cursor/mcp.json`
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

### 4.4 OpenAI Codex (`config.toml`)
文件路径：`~/.codex/config.toml`
```toml
[mcp_servers.embedded_hil_debugger]
command = '<INSTALL_DIR>\bin\hil-native.exe'
args = ["--mode", "stdio-mcp"]
```

### 4.5 Gemini / Antigravity CLI (`mcp_config.json`)
文件路径：`~/.gemini/config/mcp_config.json`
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

---

## 5. AI Skill 联动与使用场景

为了让大模型在最恰当的时机自动调用这些 MCP 硬件工具，我们提供了专用的 **`embedded-hil-debugger` Skill**。

### 5.1 安装 Skill
运行安装脚本：
```cmd
scripts\install_skill.bat
```
或通过 Python 执行：
```cmd
python scripts/install_skill.py
```
该脚本会将标准 Skill 文件安全部署至各大 AI Agent 技能空间（若检测到已有相同版本的 Skill 则自动跳过，绝不重复写入）：
1. `~/.agents/skills/embedded-hil-debugger/`（CC Switch 管理的通用全局 Skill 目录）
2. `~/.ohdsh/skills/embedded-hil-debugger/`（DeepSeek Harness 全局 Skill 目录）
3. `~/.gemini/antigravity-cli/skills/embedded-hil-debugger/`（Antigravity CLI 默认技能目录）
4. `~/.gemini/config/skills/embedded-hil-debugger/`（Gemini CLI 全局配置目录）
5. `~/.claude/skills/embedded-hil-debugger/`（Claude Code 默认技能目录）
6. 本地工程 `.agents/skills/embedded-hil-debugger/`（项目工作区技能目录）
7. 自动同步登记至 CC Switch 本地数据库 (`~/.cc-switch/cc-switch.db`) 中的 `skills` 表。

### 5.2 什么时候调用 MCP
1. **死机排障**：当用户说“程序死在 HardFault_Handler 里了”、“单片机跑飞了”，AI 自动触发 `diagnose_hardfault` 提取 `CFSR` 位域，结合 `PC` 寄存器指出是空指针越界、总线错误还是未使能时钟；
2. **自动化烧录**：当编译出 `.bin`/`.hex`/`.elf` 时，AI 自动调用 `flash_firmware` 并触发 `reset_target`；
3. **外设调测**：当排查某个 GPIO 或 UART 为何不工作时，AI 自动调用 `read_memory` 抓取外设控制寄存器，向用户解释位状态（如 `USART_CR1->UE` 是否为 1）；
4. **动态调参**：AI 可通过 `write_memory` 直接修改内存变量或外设寄存器，免除反复烧录的繁琐步骤。
