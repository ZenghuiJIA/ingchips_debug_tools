# Release Notes: v1.5.3-rc.4 (Native GPUI Pre-release)

## AI-HIL Debugger v1.5.3-rc.4 预览候选版说明

`v1.5.3-rc.4` 在 `v1.5.3-rc.3` 基础上重点落地了 **纯 Rust 5 子页低内存 BLE 综合调试工作台（Phase 1–3 全链路）**、**纯 Rust 9 合 1 Compact MCP（新增 `hil_ble` 工具、`hil_flash list_targets`、精细化 `hil_analyze resources` 过滤、6 Resources + 5 Prompts）**、**全 15 个工作区 GPUI 自动化测试收口**、**零 Python SVD/MAP UI 解析**，以及完整使用指南 **`docs/USER_GUIDE.md`**。

---

### 1. 纯 Rust 低内存 BLE 综合调试工作台（5 子页全链路）
- **蓝牙 Central（扫描 & GATT）**：基于 `btleplug` 惰性单线程 Tokio 运行时（未扫码时 **0 KB 额外内存、0 后台线程**），支持附近 BLE 设备扫描、名称/UUID/RSSI 过滤、RSSI 与 Notify 数据实时推送至波形示波器，以及完整 Service/Characteristic 树形浏览与 Read / Write / WriteWithoutResponse / Notify 订阅。
- **RF / HCI / 40 信道自动扫频 / PCAP 空口回放**：支持 2-Wire DTM & HCI H4 射频定频收发、**40 信道自动 PER 扫频**（支持双板联测第二串口 Golden TX 与 PER CSV 导出）、Vendor HCI 快捷指令、自定义 H4 HEX 发送、实时 HCI/L2CAP/ATT/SMP 协议解码，以及纯 Rust **PCAP/PCAPNG 空口包导入回放**（兼容 LinkType 201/187 HCI H4 与 LinkType 251/256 nRF Sniffer BLE LL 空口包）。
- **广播包解析 & 构造器**：内置 Bluetooth SIG Company ID 与 40+ 标准 GATT UUID 字典，支持 RAW HEX 逐字段 AD 解析（含 Apple iBeacon 识别）及可视化反构广播字节与 C 语言 `uint8_t adv_data[]` 数组。
- **连接参数 & 吞吐计算器**：依据 Bluetooth Core Spec 校验 `Interval / Latency / Supervision Timeout` 合规性，自动计算 1M / 2M / Coded S2 / Coded S8 PHY 下的有效空口速率与峰值吞吐（kbps）。
- **FOTA 无线升级**：原生实现 **INGChips FOTA**（4KB 分页 + CRC16-CCITT 页头）与通用 GATT 分包 OTA 升级引擎，支持进度、速率监控与中途取消。
- **无线 HIL 自动化步骤**：HIL 编排器新增 `ble.scan_assert`、`ble.gatt_write`、`ble.gatt_expect_notify` 步骤，可与串口/SWD 混合编排端到端自动化用例。

### 2. 纯 Rust 9 合 1 Compact MCP & Skills 全面升级
- **新增 `hil_ble` 工具**：离线零依赖毫秒级响应 `adv_decode` / `adv_build` / `hci_decode` / `param_calc` / `dtm_encode`（不引入蓝牙库膨胀 `hil-native`）；在线 `scan_start` / `devices` / `connect` / `gatt_read` / `gatt_write` / `gatt_subscribe` 经 Desktop Bridge 复用桌面蓝牙。
- **MCP 能力增强**：`hil_serial` 新增 `ble_dtm`（2-Wire DTM & HCI H4 RF 编解码/收发），`hil_flash` 新增 `list_targets`，`hil_analyze(action="resources")` 新增 `group_by` / `sort_by` / `min_bytes` / `top_n` / `filter_keyword` / `include_sections` / `include_symbols`；新增 `hil://probes`、`hil://packs`（共 6 个只读 Resources）与 `inspect_peripheral_svd`、`live_watch_var_debug`（共 5 个 Prompts）。
- **Compact-First `SKILL.md`**：重构 `skills/embedded-hil-debugger/SKILL.md` 与 `mcp/README.md`，与 9 合 1 Compact 工具及 68 个旧工具名保持 100% 同步。

### 3. 零 Python SVD/MAP UI、使用指南与体验修复
- **零 Python 极速 UI 解析**：SVD 外设检视器 `.pack` 导入（新增「一键加载内置 Pack」按钮并支持 `Ctrl+F` 检索聚焦）与固件资源分析 `.map` 解析全面迁移纯 Rust。
- **完整使用指南与桌面体验修复**：新增 [`docs/USER_GUIDE.md`](docs/USER_GUIDE.md) 覆盖全部 15 大模块；修复 AI Copilot 复制 MCP 配置路径优先级、对齐 `ing20xx`/`ing926xx`/`stm32g4xx` MCU 预设，并补齐覆盖全 15 Tab + 5 BLE 子页的 GPUI 端到端回归测试（172 项全绿）。

### 4. 包含 `v1.5.3-rc.1 ~ rc.3` 核心特性
- 纯 Rust CMSIS-Pack `.FLM` 双轨并行烧录引擎（`probe-rs` 原生优先 + PyOCD 可选回退）
- 纯 Rust 低内存 MCP 架构（日常 ~11.7 MB RSS，Python Worker 60s 空闲回收）与串口共享协同
- 五大真源实时示波器（串口 / RTT / TCP / UDP / 免协议 ELF 变量直采）与串口 CRT 配色 / 右键菜单
