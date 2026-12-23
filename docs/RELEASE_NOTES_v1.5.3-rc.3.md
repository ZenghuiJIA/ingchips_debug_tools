# Release Notes: v1.5.3-rc.3 (Native GPUI Pre-release)

## AI-HIL Debugger v1.5.3-rc.3 预览候选版说明

`v1.5.3-rc.3` 在 `v1.5.3-rc.2` 基础上完成了 **纯 Rust MCP 极低内存架构（日常 ~11.7 MB 常驻、0 Python 子进程）**、**纯 Rust CMSIS-Pack `.FLM` 双轨并行烧录引擎**、**MCP 串口协同共享增强** 以及 **全仓 GPUI 布局修复**。

---

### 1. 纯 Rust CMSIS-Pack `.pack`/`.FLM` 双轨并行烧录
- **通用 `.pack` 解析与 `.FLM` 装配（`hil-runtime::cmsis_pack` + `native_flash`）**：
  - 支持直接解析 ARM CMSIS-Pack ZIP 与 PDSC 设备继承链（`<processor>` / `<memory>` / `<algorithm>` / `<debug svd=...>`），自动提取 `.FLM` ELF 算法并动态注册到 `probe-rs`。
  - 已离线 100% 通过内置 `INGChips.INGCHIPS_DeviceFamilyPack.1.0.1.pack` 全部 4 款芯片（`ING91800` / `ING91600` / `ING2000` / `ING92600`）与 4 份 `.FLM` 的 `FlashAlgorithm::assemble_from_raw` 校验及精确 SVD 绑定测试。
- **双轨并行无感兼容**：
  - 桌面端「设置 -> Debug 探针后端」选择 `probe-rs 混合兼容模式` 时，优先走纯 Rust `.FLM` 烧录/擦除，未匹配芯片自动回退 PyOCD；选择 `PyOCD` 模式则保持纯 PyOCD 轨道。
  - MCP `hil_flash`（`flash` / `flash_and_verify` / `erase` / `verify`）支持 `backend="auto"`（默认优先纯 Rust `.FLM` + 自动回退）、`"pyocd"` 与 `"probe-rs"`/`"native"`。
  - *（注：纯 Rust `.FLM` 烧录已完成离线算法装配单测，真实开发板上板实机烧录请按需双轨对比验证。）*

### 2. 纯 Rust MCP 极低内存迁移与 Python 空闲自动回收
- **6 大高频 MCP 工具全迁纯 Rust（`hil-native`）**：`hil_probe`、`hil_svd`、`hil_diagnose`、`hil_stream`、`hil_analyze`、`hil_serial` 及原生 `.FLM` 烧录全部在原生 Rust 进程内直接完成。
- **实测性能提升**：常驻内存由传统 Python Daemon 的 **64–130 MB RSS** 降至 **~11.7 MB RSS（0 子进程）**，9 项高频 RPC 连续响应总耗时仅 **~141 ms**。
- **Python Worker 按需启动 + 60s 空闲自动退出**：仅在回退 PyOCD 或执行复杂 HIL 编排时按需拉起，空闲 60 秒后自动回收释放全部内存。

### 3. MCP 串口协同读写硬化 & 终端 CRT 统一配色
- **MCP 与桌面端无缝共享串口**：兼容 `port`/`port_name` 参数别名，`MCP 共享` 模式下默认支持协同打开、首次读取自动取最新尾部日志（支持 `tail`/`from_start`）、MCP 发送数据实时回显到桌面串口窗口；内置 Copilot 直连本地串口服务不抢占 SWD 独占锁。
- **终端配色统一覆盖全日志类型**：选定 CRT 单色配色（如荧光绿 / 琥珀金等）后，统一作用于 `RX`、`TX`、`SYS`（打开/关闭串口等）与 `ERR` 日志。

### 4. 全仓 GPUI 布局修复与文档焕新
- 修复全仓 9 个视图中因 `h_flex()` 默认垂直居中导致的面板塌陷与顶部留白问题（改用显式拉伸 `div().flex().flex_row()`），重绘波形空状态 2 列卡片布局。
- 更新 `README.md` 并附 4 张 `1600×920` 实机界面预览图；精简重构 `AGENTS.md` 为现代 Rust GPUI 工程规范。
