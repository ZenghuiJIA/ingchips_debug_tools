# Release Notes: v1.6.0 (Native GPUI)

## AI-HIL Debugger v1.6.0 正式版发布说明

`v1.6.0` 是面向嵌入式调试与无线 BLE 开发的里程碑版本：全面落地了 **纯 Rust 5 子页低内存 BLE 综合调试工作台**、**纯 Rust 9 合 1 Compact MCP（常驻 ~11.7 MB、0 Python 子进程）**、**纯 Rust CMSIS-Pack `.FLM` 双轨并行烧录引擎**、**五大真源示波器 & 免协议 ELF 变量直采**、**串口终端 CRT 配色与右键菜单**，以及覆盖全 15 大模块的 **完整使用指南 `docs/USER_GUIDE.md`**。

---

### 1. 纯 Rust 低内存 BLE 综合调试工作台（5 子页全链路）
- **蓝牙 Central（扫描 & GATT）**：基于 `btleplug` 惰性单线程 Tokio 运行时（未扫码时 **0 KB 额外内存、0 后台线程**），支持附近 BLE 设备扫描、名称/UUID/RSSI 过滤、信号强弱与 Notify 数据实时推送至波形示波器，以及完整 Service/Characteristic 树形浏览与 Read / Write / WriteWithoutResponse / Notify 订阅。
- **RF / HCI / 40 信道自动扫频 / PCAP 空口回放**：支持 2-Wire DTM & HCI H4 射频定频收发、**40 信道自动 PER 扫频**（支持双板联测第二串口 Golden TX 与 PER CSV 导出）、Vendor HCI 快捷指令、自定义 H4 HEX 发送、实时 HCI/L2CAP/ATT/SMP 协议解码，以及纯 Rust **PCAP/PCAPNG 空口包导入回放**（兼容 LinkType 201/187 HCI H4 与 LinkType 251/256 nRF Sniffer BLE LL 空口包）。
- **广播包解析 & 构造器**：内置 Bluetooth SIG Company ID 与 40+ 标准 GATT UUID 字典，支持 RAW HEX 逐字段 AD 解析（含 Apple iBeacon 识别）及可视化反构广播字节与 C 语言 `uint8_t adv_data[]` 数组。
- **连接参数 & 吞吐计算器**：依据 Bluetooth Core Spec 校验 `Interval / Latency / Supervision Timeout` 合规性，自动计算 1M / 2M / Coded S2 / Coded S8 PHY 下的有效空口速率与峰值吞吐（kbps）。
- **FOTA 无线升级**：原生实现 **INGChips FOTA**（4KB 分页 + CRC16-CCITT 页头）与通用 GATT 分包 OTA 升级引擎，支持进度、速率监控与中途取消。
- **无线 HIL 自动化步骤**：HIL 编排器新增 `ble.scan_assert`、`ble.gatt_write`、`ble.gatt_expect_notify` 步骤，可与串口/SWD 混合编排端到端自动化用例。

### 2. 纯 Rust 9 合 1 Compact MCP（~11.7 MB 极低常驻内存）
- **日常工具全迁纯 Rust（`hil-native`）**：`hil_probe`、`hil_svd`、`hil_diagnose`、`hil_stream`、`hil_analyze`、`hil_serial`（含 `ble_dtm`）、`hil_ble`（离线协议解码/广播构造/吞吐计算零依赖毫秒响应，在线扫描/GATT 经 Desktop Bridge 复用桌面蓝牙）及原生 `.FLM` 烧录全部在纯 Rust 进程内完成，常驻内存仅 **~11.7 MB RSS（0 Python 子进程）**。
- **Python Worker 按需拉起 + 60s 空闲回收**：仅回退 PyOCD 或旧版 Python 专属能力时按需启动，空闲 60 秒自动退出释放内存。
- **新增接口与 AI 生态对齐**：`hil_flash` 新增 `list_targets`、`hil_analyze(action="resources")` 新增 `group_by` / `sort_by` / `min_bytes` / `top_n` / `filter_keyword` 精细过滤；新增 `hil://probes`、`hil://packs` 等 **6 个零副作用 Resources** 与 **5 个实战 Prompt**；重构 Compact-First 版 `SKILL.md`。

### 3. 纯 Rust CMSIS-Pack `.FLM` 双轨并行烧录 & 零 Python SVD/MAP UI
- **通用 `.pack` 与 `.FLM` 装配（`hil-runtime::cmsis_pack` + `native_flash`）**：直接解析 ARM CMSIS-Pack ZIP 与 PDSC 设备继承链，提取 `.FLM` 算法装配至 `probe-rs`；桌面端与 MCP `hil_flash` 均支持 `probe-rs 混合兼容模式`（原生 `.FLM` 优先、未匹配自动回退 PyOCD）。
- **零 Python 极速 UI 解析**：SVD 外设检视器（新增「一键加载内置 Pack」按钮并支持 `Ctrl+F` 聚焦检索）与固件资源分析 `.map` 解析全面迁移纯 Rust，毫秒级加载。

### 4. 五大真源实时示波器 & 串口终端体验升级
- **五大真实硬件数据源**：统一接入 **串口 / SEGGER RTT / TCP / UDP** 与 **免协议 ELF/SWD 内存变量直采**；支持 Y 轴自适应/锁定/自定义上下限、X 轴按点数或真实毫秒时间戳异步对齐，并修复 Auto / FireWater / JustFloat / Custom Binary 四种波形协议边界问题。
- **串口高级交互与 MCP 协同硬化**：新增 CRT 单色配色预设（统一覆盖 RX / TX / SYS / ERR）、可选 ANSI 颜色开关、悬浮右键菜单（清屏、ASCII/HEX/ADC 切换、时间戳、编码、TX 过滤、一键复制全部日志）；MCP 共享模式下支持协同打开、首次读默认取尾部日志、MCP 发送实时回显至桌面窗口。
- **全仓 UI 一致性升级**：全应用 24 处点击轮换参数控件升级为原生下拉框；修复 9 个视图横向分栏垂直居中塌陷问题。

### 5. 完整使用指南与全模块自动化回归
- 新增 [`docs/USER_GUIDE.md`](docs/USER_GUIDE.md) 完整使用指南与 4 张实机界面预览图；补齐覆盖全部 15 个工作区 + 5 个 BLE 子页的 GPUI 端到端自动化测试（172 项全绿）。
