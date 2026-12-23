# AI-HIL Debugger — 嵌入式硬件在环调试与测试终端 (GPUI Native)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-GPUI_Native-orange.svg)](src-tauri/Cargo.toml)
[![MCP](https://img.shields.io/badge/MCP-9--in--1_Compact_Pure_Rust-10b981.svg)](mcp/README.md)

一款基于 **Rust 原生 GPUI（GPU 加速零 WebView）**、纯 Rust **CMSIS-Pack `.FLM` 原生烧录**、**5 子页纯 Rust BLE 综合工作台** 与 **超低内存 9 合 1 Compact MCP** 构建的现代嵌入式调试上位机。提供 **15 个专业嵌入式调试工作区**、跨进程串口/SWD/BLE 协同桥接，以及面向 AI Coding Agent 的原生 MCP 工具链。

> 当前版本：**v1.5.3**（纯 Rust GPUI 架构，支持 Windows / Linux 双端构建；Windows 端内置应用内自动更新检测）。  
> 📖 **完整 15 模块图文使用指南**：[**`docs/USER_GUIDE.md`**](docs/USER_GUIDE.md) · **MCP 接入文档**：[`mcp/README.md`](mcp/README.md) · **AI Skill 规范**：[`skills/embedded-hil-debugger/SKILL.md`](skills/embedded-hil-debugger/SKILL.md)  
> *注：真实 MCU 外设烧录、热插拔与射频测试仍需结合具体目标板上板验收。*

---

## 🖼️ 界面预览

<table>
  <tr>
    <td width="50%">
      <strong>多标签分屏串口 / 网络 / 原生 RTT 终端</strong><br/>
      <img src="docs/screenshots/serial-terminal.png" alt="串口终端" />
    </td>
    <td width="50%">
      <strong>高帧率多源示波器 &amp; 免协议 ELF 变量直采</strong><br/>
      <img src="docs/screenshots/waveform-plotter.png" alt="实时波形示波器" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>CMSIS-Pack / SVD 外设寄存器检查器</strong><br/>
      <img src="docs/screenshots/svd-inspector.png" alt="SVD 寄存器" />
    </td>
    <td width="50%">
      <strong>Ctrl+K 全功能 15 大模块快捷导航</strong><br/>
      <img src="docs/screenshots/quick-nav.png" alt="全功能快捷导航" />
    </td>
  </tr>
</table>

---

## 🎯 核心特性

### 1. 多标签分屏终端（串口 / TCP / UDP / 原生 SWD RTT）
- **全能串口与虚拟回环**：支持 DAPLink、J-Link CDC、通用串口与内置 `VCOM0/VCOM1` 虚拟回环；支持 **1200 – 8M 自定义波特率**、XMODEM-CRC / YMODEM-1K / RAW 限速传文件、Shift+Click 多行连选复制与 `+Δt ms` 时间差。
- **CRT 终端配色与高效交互**：内置荧光绿 / 琥珀金 / 赛博蓝等终端单色预设与可选 **ANSI 256/TrueColor** 渲染开关；支持**悬浮右键菜单**（清屏、ASCII/HEX/ADC 显示模式、时间戳、编码、TX 过滤、一键复制全部日志）。
- **VOFA+ 控件与自定义协议**：内置滑块/按键/开关控件面板与自定义二进制帧编解码器，支持 RX 实时解包推送波形。
- **MCP 共享桥接**：支持 `MCP 共享` / `独占锁定` 切换，AI Agent 通过 MCP 读写串口时无需关闭桌面终端，且 MCP 发送帧实时回显至桌面日志窗。

### 2. 高帧率多源示波器 & 免协议 ELF 变量直采
- **五大真实硬件数据源**：统一接入 **串口 / SEGGER RTT / TCP / UDP**（自动解析 CSV、KV、JSON、FireWater、JustFloat、Custom Binary）以及 **SWD/ELF 内存变量直采**（勾选 `.elf` 全局变量或结构体成员直接通过 SWD 批量读取 SRAM，无需修改固件代码）。
- **专业波形分析**：支持 **20 / 30 / 50 / 60 / 120 / 240Hz / 无限制** 刷新率、Y 轴自适应 / 锁定范围 / 自定义上下限、X 轴按点数或**按真实时间戳（ms）对齐异步多源**、边沿/单次触发、双游标 `Δt / Hz / ΔY` 测量、**Radix-2 FFT** 频谱与 **XY Lissajous** 相位图。
- **严格真伪隔离**：内置 50Hz 演示模式强制标注 `[SIM]`，严禁混入真实硬件采样数据。

### 3. 纯 Rust CMSIS-Pack `.FLM` 烧录 & SWD 深度调试
- **原生 `.pack` 解析与 `.FLM` 烧录**：`hil-runtime` 内置通用 ARM CMSIS-Pack 解析器与 `probe-rs` 原生烧录管线，直接从 `.pack` 提取芯片内存布局、`.FLM` 算法与 PDSC `<debug svd=...>` 精确绑定（已离线通过内置 INGChips 全系列 4 款芯片与 4 份 `.FLM` 汇编校验），同时保留 **PyOCD** 作为设置中的可选兼容回退。
- **DWARF Live Watch & 内存检视**：基于 `gimli` 自动展开 ELF/AXF 结构体与数组，支持合并块读、在线改写与 ELF 热重载。
- **HardFault 源码溯源**：真实读取 Cortex-M `CFSR`/`HFSR`/`BFAR`/`MMFAR` 与异常堆栈帧，自动结合 `addr2line` 定位崩溃 `file:line`。
- **完整嵌入式与无线 BLE 工具集**：SVD 外设寄存器（严守 `WO` / `readAction` 防误清零）、固件资源分析、RTOS 任务追踪、LCD 帧缓冲镜面、多段固件合并，以及 **5 子页纯 Rust BLE 综合工作台**（惰性蓝牙 Central 扫描/GATT、2-Wire DTM/HCI H4 40 信道自动扫频与 PCAP 空口回放、广播包解析/C 数组构造、连接参数吞吐计算、INGChips/通用 FOTA 无线升级）。

### 4. 纯 Rust 9 合 1 Compact MCP（极低内存常驻）
默认通过 `bin/hil-native --mode stdio-mcp` 暴露 **9 个高内聚 AI 工具**（`hil_probe`、`hil_serial`、`hil_flash`、`hil_svd`、`hil_diagnose`、`hil_stream`、`hil_analyze`、`hil_test`、`hil_ble`），完全兼容 68 个旧工具名：

| 指标 | 纯 Rust `hil-native`（当前默认） | 传统常驻 Python MCP Daemon |
| :--- | :--- | :--- |
| 日常 6 大工具 + 原生 `.FLM` 烧录常驻内存 | **~11.7 MB RSS**（0 子进程） | 64 – 130 MB RSS（常驻 Python 解释器） |
| 9 项高频 RPC 连续响应总耗时 | **~141 ms**（毫秒级冷启动） | 1.5 – 3.0 s（PyInstaller 解压冷启动） |
| 兼容回退策略 | 仅调用 PyOCD / 复杂 HIL 编排时按需拉起，**空闲 60s 自动退出** | 永久常驻直至重启 |

详情见 [`mcp/README.md`](mcp/README.md) 与 [`skills/embedded-hil-debugger/SKILL.md`](skills/embedded-hil-debugger/SKILL.md)。

### 5. 现代桌面体验与生命周期保护
- **高分屏与个性化**：支持 DPI 缩放调节、多套暗色/亮色主题切换、UI/等宽字号自定义与窗口几何记忆。
- **一键生态部署 & 自动更新**：应用设置页内置 **一键部署 AI Agent MCP & Skill**；Windows 版支持基于 GitHub Releases (`latest-windows.json`) 的应用内自动检查与更新下载。
- **零僵尸进程回收**：Windows 采用 Win32 Job Object (`KILL_ON_JOB_CLOSE`) 级联回收后台子进程，杜绝关闭后探针或串口残留占用。

---

## 🛠️ 快速上手

### 1. 运行桌面端
从 [GitHub Releases](https://github.com/ZenghuiJIA/ingchips_debug_tools/releases) 下载对应平台安装包（Windows 提供 `.msi` / NSIS `.exe` 及便携 `.zip`；Linux 提供 `.deb` / `.AppImage` / `.tar.gz`），安装后直接启动 `AI-HIL-Debugger.exe` 即可。

### 2. 一键接入 AI Agent（MCP + Skill）
方式 A（推荐）：在桌面端右上角点击 **设置 → AI 集成**，一键完成 MCP 与 Skill 安装。  
方式 B（命令行脚本，幂等检测不重复覆盖）：
```powershell
# 注册原生 pure-Rust MCP 服务（支持 Antigravity / Claude Code / Cursor / Codex / OpenCode / CCSwitch 等）
scripts\install_mcp.bat
# 或: python scripts/deploy_mcp_to_agents.py

# 安装嵌入式调试 AI Skill
scripts\install_skill.bat
# 或: python scripts/install_skill.py
```

---

## 🏗️ 工程架构与开发者编译

4-crate 纯 Rust 工作区位于 `src-tauri/`：
- `src-tauri/debug-core`（`hil-debug-core`）：通用协议、校验与调试算法库
- `src-tauri/runtime`（`hil-runtime` / `hil-native`）：原生串口/TCP/UDP/RTT、CMSIS-Pack `.FLM` 烧录、纯 Rust 9 合 1 MCP 服务
- `src-tauri/desktop-core`（`hil-desktop-core`）：桌面会话、多源波形、ELF Live Watch、Windows 更新器与可选 PyOCD 兼容回退
- `src-tauri/gpui-app`（`ai-hil-debugger-gpui`）：GPUI 原生界面与 15 个调试工作区

```powershell
# 1. 运行全工作区 Rust 单元测试
cargo test --manifest-path src-tauri/Cargo.toml --workspace --lib --exclude hil-debug-core
cargo test --manifest-path src-tauri/Cargo.toml -p hil-debug-core --lib -- --test-threads=1

# 2. 编译 Release 桌面端与原生 MCP sidecar
cargo build --manifest-path src-tauri/Cargo.toml --release -p ai-hil-debugger-gpui --bin ai-hil-debugger-gpui -p hil-runtime --bin hil-native -p hil-debug-core --bin hil-protocol

# 3. 验证 Skill 一致性与 Python 兼容层测试（如有改动）
python scripts/check_skills.py
python scripts/test_daemon_logic.py

# 4. 打包便携版 Release（含 sidecar、内置 packs 与 skills）
python scripts/package_gpui_release.py --require-sidecars
```

---

## 📄 开源许可证

本项目遵循 [Apache License 2.0](LICENSE) 开源许可证，可自由商用、修改与分发。
