# Release Notes: v1.4.0 (Native GPUI Edition)

## AI-HIL Debugger v1.4.0 大版本发布说明

`v1.4.0` 是 AI-HIL Debugger 里程碑式的大版本重构：**彻底告别 WebView2 / Vue / Tauri，全面迁移至纯 Rust 原生 GPU 渲染架构（GPUI + gpui-component）**，带来极致的启动速度、内存占用（< 100 MB）、高吞吐串口与实时示波器体验，以及专为 AI Agent 打造的 8 合 1 Compact MCP 协议升级。

---

### 1. 纯 Rust GPUI 原生架构重构（净删 44,988 行 Vue/Tauri 代码）
- **零 WebView2、原生 GPU 渲染**：15 个核心工作区全部采用 `gpui 0.2.2` + `gpui-component 0.5.1` 原生重构，彻底移除 `src/` Vue 前端、Node/Vite 构建链及 `tauri` 全部依赖，`src-tauri/Cargo.toml` 升级为纯净 Virtual Workspace。
- **全新品牌 Logo & 9 套深浅色主题**：支持 3 种语言（简体中文 / 繁體中文 / English）、基础字号调节、配置持久化（JSON 自动读写）、全局悬浮 Toast 通知、Ctrl+K 快捷导航弹窗与可拖拽缩放的高级设置弹窗。
- **全量原生下拉框 (`Select`) & 边界防溢出**：串口（端口、波特率、帧格式、行尾、校验）、波形（帧率、窗口、协议）、SWD 烧录器（目标 MCU、时钟）全面升级为原生下拉框；统一修复所有卡片/抽屉/弹窗文字越界问题。

### 2. 串口终端深度进化：多标签分屏 + VOFA+ 控件 + ANSI 彩色 + Linux TTY
- **VS Code 级多标签 + 拖拽分屏**：支持单屏 / 左右分屏 / 上下分屏（拖拽调节比例）、标签重命名、独立 RX 路由与虚拟滚动；新增 **TCP Client / TCP Server / UDP / SWD RTT** 会话标签。
- **完整 1200–8M 波特率 + 自定义波特率**：下拉框内置 13 档常用波特率（`1200` ~ `8M`）+ `自定义...`（支持 `74880`、`1.5M`、`3M` 等简写），以及 `8N1 / 8E1 / 8O1 / 8N2` 帧格式。
- **VOFA+ 控件发指令 & 自定义二进制协议抽屉**：
  - 新增右侧抽屉一键展开/收起收口把手（`◀ / ▶`）；
  - 新增 **VOFA+ 控件面板**（开关 / 带进度条滑块 / 数值 / 点动按钮 + `{{val}}` 模板 + 修改即发 + 自定义新增）；
  - 新增 **自定义二进制协议帧构造器**（帧头 + `u8/u16/i16/f32/bool` 字段 + `SUM8/XOR8/CRC16-Modbus` 校验 + 帧尾 + 实时 HEX 预览）；
  - 新增 **INGChips UART ISP 烧录抽屉**、**自定义关键词自动回复触发器**、**定时循环发送（100ms–1s）**、**冻结画面**、**USB 复位断线自动重连**与**串口发送文件**。
- **ANSI SGR 彩色渲染 & Linux 交互式 TTY 终端**：
  - 规范 `ASCII` / `HEX` 显示模式命名，支持 16 色 / 亮色 / 加粗 / 背景色实时渲染；
  - 一键切换 **`日志模式 ↔ TTY 终端`**，支持逐键透传、`Ctrl+C/D/Z/L`、`Tab`、`Esc`、`↑↓←→`、`\r` 原地进度条覆盖与本地回显。
- **高吞吐安全边界 & 内置虚拟串口对 (`VCOM0 ↔ VCOM1`)**：
  - 32 KB 物理读缓冲、4 KB 分块发送、无换行符二进制洪水自动保护与单行预览截断防 UI 卡死；
  - 内置零驱动 `VCOM0 ↔ VCOM1` 虚拟回环串口（支持彩色 Linux Shell 仿真与分屏全双工互发测试）。
- **多格式导出与选择复制收口**：串口支持 `TXT / CSV / BIN` 导出、单行点击复制、全部复制与 TTY 屏幕复制；SWD/HardFault/BLE/HIL 视图统一补齐复制按钮。

### 3. 实时波形示波器：20Hz–无限制可调帧率 + Radix-2 FFT + Min-Max 降采样
- **可调刷新率**：下拉直选 `20Hz / 30Hz / 50Hz / 60Hz / 120Hz / 240Hz / 无限制`，窗口支持 `100 ~ 3000 pts`（单通道 4000 点有界缓冲）。
- **Min-Max 峰值保留降采样 & Cooley-Tukey Radix-2 FFT**：大数据流高刷不卡死，支持时域波形与 FFT 频谱柱状图一键切换、原生支持 **VOFA+ JustFloat** 二进制浮点流。
- **多格式导出与摘要复制**：支持 `导出 CSV`、`导出 JSON`（含 KPI）、`导出 FFT` 频谱 CSV 以及一键 `复制摘要`（Markdown 表格）。

### 4. 双 Debug 探针后端与性能全面跃迁
- **PyOCD 常驻 Session 池 + `read_memory_block32`**：解决连续读内存 1s/次慢的问题，将热读取延迟压至毫秒级；同步接入写内存、读核心寄存器、LCD 抓屏与内存 Dump。
- **原生 Rust `probe-rs` 混合兼容模式**：高级设置可一键切换 `PyOCD` 或 `probe-rs Hybrid`（原生 SWD MEM-AP 直连高速读写 + 15s 空闲自动释放 USB 句柄；Flash 烧录自动回退 PyOCD）。
- **SWD / 固件工具闭环**：新增 32-bit 在线写内存、Snapshot A/B Diff、`.bin` 导出、SVD 搜索与实时 SWD 读取、LCD GPU 画布渲染、真实多段 BIN 固件合并器、BLE RF HCI 串口直发与 Wireshark PCAP（LinkType 201）导出、HIL 动态步骤编排与 AI Copilot 可编辑 JSON 参数对话流。

### 5. AI 友好型 MCP 服务大升级（省 ~69% Token）
- **8 合 1 Compact 工具集（默认启用）**：将 54 个扁平工具聚合为 8 个带 `annotations` 的路由工具（`hil_probe`、`hil_diagnose`、`hil_serial`、`hil_flash`、`hil_svd`、`hil_test`、`hil_analyze`、`hil_stream`），Schema 体积从 ~6,300 Tokens 降至 ~2,088 Tokens；同时 100% 兼容 54 个旧工具名（支持 `--mcp-profile=full`）。
- **单轮复合原子动作**：新增 `hil_diagnose`（一键板级体检）、`batch_read_mem`（多地址单次批读 + 紧凑 hexdump）、`send_and_expect`（串口发指令+正则等待回复，将 3–4 轮压缩为 1 轮）。
- **稳定性与防爆仓**：修复 `DaemonClient` 临时 `BufReader` 丢字节、MCP 信封解包、`bin/` 路径查找与 `--parent-pid` 孤儿进程问题；新增 `max_chars=8000` 自动溢写落盘保护与带 `hint` 的自引导错误；同步更新 `embedded-hil-debugger` SKILL 文档。

### 6. 跨平台打包升级（cargo-packager）
- **Windows**：便携绿色版 ZIP + NSIS 双模式安装包（支持 **仅为当前用户 / 为所有用户** 安装及简/繁/英安装向导）+ WiX `.msi` 安装包。
- **Linux**：便携 `tar.gz` + `.deb` + `.AppImage`（GitHub Actions 全自动双平台出包）。
