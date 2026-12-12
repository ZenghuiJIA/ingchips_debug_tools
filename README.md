# AI-HIL 嵌入式硬件在环 (HIL) 测试与调试终端

本项目是一款基于 **Rust 原生 GPUI (GPU 加速桌面界面)**、`hil-desktop-core`、`hil-runtime` 与 **8 合 1 Compact MCP** 构建的极速、低内存消耗的 AI 驱动嵌入式调试上位机工具。

当前版本 **v1.4.0** 已全面迁移至原生 GPUI 架构，提供 15 个专业嵌入式调试工作区、跨进程串口/SWD 协同桥接（Desktop Bridge）与无外部依赖的原生 SEGGER RTT / INGChips UART ISP / DWARF Live Watch / HardFault 源码行溯源能力。使用方法见 [嵌入式调试状态](docs/EMBEDDED_DEBUG_STATUS.md)、[Rust 迁移说明](docs/RUST_MIGRATION.md) 与 [HIL runner](docs/HIL_RUNNER.md)。真实 MCU、外设烧录、热插拔与射频测试仍需结合具体目标板上板验证。

---

## 🎯 核心特性清单

1. **多标签分屏终端（串口 / TCP / UDP / 原生 SWD RTT）**：
   - 支持 **DAPLink**、**J-Link CDC**、通用串口及内置 `VCOM0/VCOM1` 虚拟回环；支持自定义波特率、XMODEM-CRC / YMODEM-1K / RAW 限速发文件、Shift+Click 多行连选复制、`+Δt ms` 行间时间差、ANSI 256/TrueColor 色彩与 VT100 交互终端。
   - 内置 **原生 SWD SEGGER RTT**（直接通过 MEM-AP 扫描控制块，无需外部 J-Link RTT Server）、**INGChips UART ISP 烧录器**（`hil-runtime::ing` 原生实现）、**VOFA+ 控件面板**与**自定义二进制协议双向收发**（支持 RX 实时解包入波形）。
   - **MCP 共享桥接 / 独占锁定**：顶栏一键切换 `MCP 共享` / `独占锁定`，真实同步至本地鉴权 Desktop Bridge (`ai-hil-serial-bridge.json`)。

2. **📈 高帧率虚拟示波器（时域 / Radix-2 FFT / XY Lissajous 相位图）**：
   - 自动解析 CSV、键值对、JSON、FireWater、JustFloat 跨包二进制流与自定义二进制协议帧。
   - 基于真实采样时间戳自动测算采样率 `Fs`，支持索引对齐 Min-Max 抽稀、边沿/单次触发、双游标 `Δt / Hz / ΔY` 测量、**XY Lissajous 相位图**与 CSV/JSON/FFT 导出；仿真数据强制标注 `[SIM]` 且自动与真实硬件采样隔离。

3. **SWD 固件烧录、DWARF Live Watch 与 HardFault 源码溯源**：
   - 支持 PyOCD 与原生 `probe-rs` 混合高速模式，多探针显式选择防误刷，内置 **Watch & Auto-Flash** 文件改动自动烧录。
   - **内存透视 & DWARF Live Watch**：基于 `gimli` 自动展开 ELF/AXF 结构体与数组成员，支持合并块读、在线改写变量值与 ELF 改动自动热重载；烧录/诊断时自动暂停 Live Watch 并在顶栏显示 `SWD 独占` 徽章。
   - **HardFault 诊断**：真实读取 SCB (`CFSR`/`HFSR`/`BFAR`/`MMFAR`)，自动解码 Cortex-M 异常堆栈帧并通过 `addr2line` 解析崩溃 `PC`/`LR` 对应的 `file:line`。
   - **SVD 外设寄存器检查器**（严格遵守 `WO`/`readAction` 语义）、**固件资源分析**、**RTOS 检测**、**LCD 帧缓冲镜面**与 **BLE RF HCI / 2-Wire DTM 闭环测试**。

4. **原生 8 合 1 Compact MCP 协议与全 Agent 支持**：
   - 默认通过 `hil-native --mode stdio-mcp` 暴露 **8 个高内聚 AI 路由工具**（`hil_diagnose`、`hil_probe`、`hil_serial`、`hil_flash`、`hil_svd`、`hil_test`、`hil_analyze`、`hil_stream`），兼容 `--mcp-profile=full` 及全部 50+ 旧工具名。
   - 支持按符号名读写变量 (`read_var`/`write_var`)、内存搜索 (`search_mem`)、RTT 读写 (`read_rtt`/`send_rtt`)、SWD 擦除 (`erase`)、ING UART 烧录 (`ing_uart_flash`)、JSON 预算截断与可操作错误 `hint`。
   - 详情参见：[`mcp/README.md`](./mcp/README.md) 与 [`skills/embedded-hil-debugger/SKILL.md`](./skills/embedded-hil-debugger/SKILL.md)。

5. **极致性能与进程生命周期保护**：
   - Windows 使用 **Win32 Job Object** (`KILL_ON_JOB_CLOSE`) 级联回收后台 Python Worker，杜绝僵尸进程与探针占用；`AutoLogger` 支持 50 MiB×5 自动轮转。

---

## 🛠️ 快速上手与使用

### 1. 启动调试工具
无需任何启动脚本，**直接双击运行 `AI-HIL-Debugger.exe`** 即可：
- 🌟 **启动自动净化**：打开时内置进程看门狗会自动检测并清理之前可能残留的旧后台守护进程，保证端口与探针独占权立即可用。
- 🌟 **退出自动级联回收**：直接点击右上角叉掉（关闭）窗口时，自动无死角终止并回收底层 Python / PyOCD 守护进程及串口连接，不再遗留任何僵尸进程。
- *(注：原 `start.bat` 依然保留作为可选诊断启动器)*

### 2. 一键安装 MCP 服务到系统所有 AI Agent
双击运行脚本：
```cmd
scripts\install_mcp.bat
```
或执行：
```cmd
python scripts/deploy_mcp_to_agents.py
```
该脚本会自动检测并注册 MCP 服务到（具备幂等检测，已有配置自动跳过，不重复安装）：
- **CCSwitch** (`~/.cc-switch/cc-switch.db`)
- **DeepSeek Harness** (`~/.ohdsh/profiles/desktop/cordis.patch.yml` 与 `web/cordis.patch.yml`)
- **Claude Code** (`~/.claude.json`)
- **Claude Desktop** (`%APPDATA%\Claude\claude_desktop_config.json`)
- **Cursor / Windsurf** (`mcp.json`)
- **OpenAI Codex** (`~/.codex/config.toml`)
- **OpenCode** (`~/.config/opencode/opencode.json`)
- **Gemini / Antigravity CLI** (`~/.gemini/config/mcp_config.json`)

### 3. 一键安装 AI Agent 技能 (Skill)
双击运行脚本：
```cmd
scripts\install_skill.bat
```
或执行：
```cmd
python scripts/install_skill.py
```
该脚本会自动校验版本一致性，安全部署且**不重复覆盖**已有相同 Skill：
- **CC Switch 全局通用技能库** (`~/.agents/skills/embedded-hil-debugger/`)
- **DeepSeek Harness 全局技能库** (`~/.ohdsh/skills/embedded-hil-debugger/`)
- **Antigravity / Gemini CLI 技能库** (`~/.gemini/antigravity-cli/skills/` & `~/.gemini/config/skills/`)
- **Claude Code 技能库** (`~/.claude/skills/`)
- **本地工程技能空间** (`.agents/skills/`)
- 自动向 CC Switch 数据库登记同步。

---

## 🧠 AI Skill 与 MCP 协同说明

### 什么时候调用 MCP？
* **遇到死机/HardFault**：AI 调用 `diagnose_hardfault` 提取寄存器现场，结合 `PC` 与 `BFAR` 给出根本原因排查建议；
* **固件烧录需求**：AI 调用 `flash_firmware(file_path=...)` 并调用 `reset_target` 引导运行；
* **外设状态排错**：AI 调用 `read_memory(address=..., count=...)` 实时拉取 GPIO/UART/DMA 外设寄存器；
* **免编译修改参数**：AI 调用 `write_memory` 直接修改内存变量或外设寄存器。

更多工具规范与示例，请阅读 [`skills/embedded-hil-debugger/SKILL.md`](./skills/embedded-hil-debugger/SKILL.md)。

---

## 📦 开发者编译与测试

```powershell
# 1. Rust 全工作区单元测试（hil-debug-core / hil-runtime / hil-desktop-core / ai-hil-debugger-gpui）
cargo test --manifest-path src-tauri/Cargo.toml --workspace --lib

# 2. 编译 GPUI 桌面端与原生 MCP sidecar（hil-native / hil-protocol）
cargo build --manifest-path src-tauri/Cargo.toml --release -p ai-hil-debugger-gpui --bin ai-hil-debugger-gpui -p hil-runtime --bin hil-native -p hil-debug-core --bin hil-protocol

# 3. 编译冻结 Python Worker（修改 src-tauri/daemon/ 后执行）
python scripts/build_daemon_windows.py --daemon-only

# 4. Python Daemon / Compact MCP / Skill 一致性回归测试
python scripts/test_daemon_logic.py
python scripts/test_mcp_integrated_capabilities.py
python scripts/check_skills.py

# 5. 打包完整便携版 Release（含全部 sidecar、MCP 配置与技能目录）
python scripts/package_gpui_release.py --require-sidecars
```

---

## 📄 开源许可证 (License)

本项目遵循 [Apache License 2.0](LICENSE) 开源许可证。
您可以自由商用、修改与分发，详情请阅读根目录下的 [LICENSE](LICENSE) 协议文本。
