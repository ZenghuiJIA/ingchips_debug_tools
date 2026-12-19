# Release Notes: v1.5.1 (Native GPUI Edition)

## AI-HIL Debugger v1.5.1 正式发布说明

`v1.5.1` 是继 `v1.4.0` 原生 GPUI 架构重构后的重大体验、稳定性与模块化升级版本：修复了 Windows 下文件选择框静默失效的重大问题（Fixes #1），落地了客户免 Python 一键安装 AI Skills & MCP 方案，并全面完成了高分屏缩放、深度换肤、字体系统、多屏安全窗口记忆、内核硬件仲裁与全视图模块化重构。

---

### 1. 重大修复：Windows 文件对话框 COM MTA/STA 冲突（Fixes #1）
- **根治任意导入/导出按钮无反应问题**：`gpui 0.2.2` Windows `background_executor()` 运行在 WinRT MTA 线程池，导致同步 `rfd::FileDialog` 调用 `CoInitializeEx(STA)` 返回 `RPC_E_CHANGED_MODE` 并被静默吞掉。
- **全仓 32 / 32 处调用统一迁移**：新增 `file_dialog.rs`（独立 STA OS 线程 + 零轮询 `Waker` 异步等待），覆盖工程档案、串口日志/脚本、固件烧录/合并、SVD/ELF/Pack、波形 CSV/JSON/FFT、HIL YAML 与文件夹选择全部入口。

### 2. 免 Python 客户一键安装 AI Skills & MCP
- **二进制内嵌保底 + 安装包全量附带**：编译期内嵌 canonical `embedded-hil-debugger/SKILL.md`（优先读取安装目录 `skills/`，单 `.exe` / `.AppImage` 永不丢失）。
- **GUI 一键部署（设置弹窗）**：新增「一键安装到本机 AI 工具」（自动写入 `.agents` / `.claude` / `.codex` / `.cursor` / `.gemini` Skills 目录，并自动探测 `hil-native` / `hil-daemon` 路径带 `.bak` 备份合并 MCP 配置）与「部署到指定工程目录...」双按钮。
- **CLI 无头模式与双击脚本**：主程序支持 `--install-skills [--workspace <dir>]`；Windows 与 Linux 安装包/便携包同步附带 `install-skills.cmd` 与 `install-skills.sh`。

### 3. 高分屏缩放、深度换肤、字体系统与多屏安全窗口记忆
- **双轨缩放（`80%~200%` 全局缩放 + 独立终端等宽字号）**：恢复 `1rem = 16px` 标准基准，全仓 76 处硬编码字号与固定像素宽全面迁移至 `rem_px`；支持 `Ctrl+=` / `Ctrl+-` / `Ctrl+0` 全局缩放，终端/Hex 等宽字号（`10~24px`）独立调节不撑大顶栏。
- **内嵌开源 `JetBrains Mono` + 本机字体可搜索下拉框**：内嵌 Regular & Bold 保底确保 Hex/终端完美对齐，同时原生枚举本机系统字体支持打字检索切换。
- **无死角换肤与浅色高对比度**：新增 `SemanticColors` 修复浅色主题对比度（WCAG AA `>= 5.0:1`），补齐 85+ 语义色槽；支持跟随系统深浅色（`Auto`）、`#RRGGBB` 自定义强调色与外部 `themes/*.json` 皮肤加载，并根治换肤重置字号问题。
- **完整多屏安全窗口与布局记忆**：基于 `cx.displays()` + `display_id` + `WindowBounds` 精确恢复还原态坐标、大小、最大化/全屏状态与所在显示器（外接屏拔除自动安全居中回退主屏）；关闭瞬间同步落盘，完整记忆 `last_tab`、分屏比例与抽屉宽度。

### 4. 内核底座治理与 SWD/串口硬件仲裁
- **`ConfigStore` 单一真源**：内存快照 + 单常驻防抖原子写盘，彻底消灭多视图并发覆盖 `config.json`（Lost-Update）。
- **`WorkspaceContext` 全局板级上下文与单例 ELF 缓存**：顶栏共享目标 MCU、SWD 时钟、Pack 与 `.elf` 符号/段缓存，一处载入全模块复用。
- **SWD 双后端防死锁仲裁**：打通 Rust `probe-rs` 与 Python `PyOCD` 跨进程文件锁协同与 `release_probe_pool` 双向释放，消除锁外 TOCTOU 竞态；独占操作期间返回 `SWD_PAUSED_TRANSIENT` 使 Live Watch / 内存监控自动挂起并在结束后无缝恢复；停止监控不再误杀原生 SWD RTT；补齐 `u16/u32/u64` 对齐原子读写。
- **异步非阻塞 `EventBus` & `DaemonClient` / `DesktopBridge` 加固**：硬件串口读取线程不再被 UI 回调阻塞；常驻单写线程 + `stderr` 诊断环缓冲；多 MCP 客户端独立串口游标与带 TTL 的 SWD 租约。

### 5. 串口、示波器、固件与 SWD 全模块拆分解耦与缺陷清零
- **串口与多通道终端（`views/serial/*`）**：
  - 流式分帧（`按\n` / `超时30ms` / `连续流`）彻底与自动换行、时间戳、ASCII/HEX 解码解耦；
  - 发送编码（`ASCII | HEX`）与行尾符（`+CRLF / +LF / +CR / 无`）正交解耦，杜绝底部切 HEX 导致快捷胶囊与 VOFA+ 控件报错；
  - TCP/UDP/RTT 统一接入流式分帧、静默超时封口与触发器；物理串口独占租约杜绝未连接标签幽灵串流；在线改参走 `reconfigure` 无损热更新；
  - `#seq_id` 单调行锚定防过滤/滑窗淘汰错位、32KB 无截断 GBK/UTF-8 TTY + 强制深色终端开关、二级栏收纳减负、真拖拽小数 VOFA+ 滑块、持久化含帧头校验自定义协议与 Per-Port 遥测隔离。
- **实时波形（`views/waveform/*`）**：滚轮缩放 X/Y 轴、拖拽平移、十字准星与 A/B 双游标测量（`Δt`/`ΔY`/`1/Δt`）、边沿/单次触发锁存、分图模式、VOFA+ 快捷调参条、多源通道 `PORT:CH` 前缀隔离、统一导出量纲与独立 1024 点 FFT 窗口。
- **固件与射频（`views/firmware/*`）**：SWD 烧录器自动烧录 500ms 文件稳定防抖、独占回读校验、全片擦除确认、可配地址/长度读出与最近固件历史；BLE HCI H4 补齐 ISO `0x05` 与单调微秒 PCAP；固件合并器修复 HEX 偏移与稀疏重叠检测；资源分析器按 ELF 段属性精准统计 Flash/SRAM。
- **SWD 调试、RTOS、自动化与计算器（`views/{swd, automation}/*`）**：SVD 单遍解析与多位位域累积编辑；HardFault 兼容 ARMv7-M/v8-M（Cortex-M23/M33/ING20xx）并完整解码 SCB；内存 HEX/ASCII 搜索、Live Watch 无损 64-bit 数值与自适应格式；原生分辨率连续刷新 LCD 镜像（支持 SSD1306 页寻址与 PNG 导出）；Profiler 十六进制 PC 修复；新增 **FreeRTOS & RT-Thread 在线 SWD 栈水位追踪**；标准 YAML HIL 编排器；双模本地 MCP + OpenAI 兼容 LLM Copilot（写/烧录/复位强制人工审批确认栏）；32/64-bit 程序员计算器与 IEEE-754 浮点反查。
