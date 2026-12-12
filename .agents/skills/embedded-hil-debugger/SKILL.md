---
name: embedded-hil-debugger
description: >-
  Expert skill for Embedded Hardware-in-the-Loop (HIL) debugging and testing.
  Use when interacting with DAPLink/CMSIS-DAP/J-Link hardware probes, diagnosing Cortex-M HardFault crashes,
  reading/writing MCU registers or RAM, flashing firmware over SWD, or controlling target hardware resets via MCP tools.
---

# Embedded HIL Debugger & Hardware MCP Skill

## 0. AI 优先路由：8 合 1 Compact 工具集（默认启用，省 69% Token）

MCP Server 默认运行在 **`compact` AI 友好模式**（仅暴露 **8 个高内聚路由工具**，带 `annotations` 只读/写标注；如需传统 68 个扁平工具列表，启动时传 `--mcp-profile=full` 或设置 `AI_HIL_MCP_PROFILE=full`，且全部 68 个旧工具名在 `tools/call` 中始终 100% 向后兼容）。

**优先使用以下单轮复合工具，把多轮硬件排查压缩为 1 轮**：

| Compact 工具 | 标注 | 核心 `action` 与 AI 提速用法 |
| --- | --- | --- |
| `hil_diagnose` | `readOnlyHint: false` | **一键板级体检**：1 次调用同时返回在线探针、串口列表、Cortex-M 寄存器、HardFault CFSR/HFSR/BFAR 译码与串口尾部日志（传 `allow_halt=false` 可避免临时暂停运行中的内核） |
| `hil_probe` | SWD 读写与核控 | `list` / `read_mem` / **`batch_read_mem`**（1 次读多段不连续地址，默认 `format="hexdump"` 省 70% Token，也支持 `u32` / `b64` / `raw`）/ **`read_var`** / **`read_vars`**（批量符号读取）/ **`write_var`** / **`search_mem`** / `write_mem` / `write_byte` / `core_regs` / **`halt`** / **`resume`** / **`step`** / **`set_breakpoint`** / **`clear_breakpoint`** / **`backtrace`** / **`capture_lcd`** / `reset` / `dump` / `load` |
| `hil_serial` | 串口协同 | `list` / `open` / `close` / `send` / `read` / **`send_and_expect`**（发指令并后台轮询等待正则/关键词回复，免多轮轮询）/ `snapshot` / `reset` / `lines` / `reconfigure` / `ui_state` |
| `hil_flash` | `destructiveHint` | `flash` / **`flash_and_verify`**（一键烧录并回读校验）/ **`verify`**（分块回读 Flash 逐字节与 CRC32 校验）/ **`erase`**（SWD 全片/扇区擦除）/ **`ing_uart_flash`**（INGChips 串口 ISP 烧录）/ `inspect` / `merge_bin` / `merge_hex` / `recover` |
| `hil_svd` | 外设寄存器 | `devices` / `peripherals` / `registers` / `read` / `read_all` / `write` / `write_field` / `import_pack` |
| `hil_test` | HIL 编排 | `validate` / `run` / `status` / `events` / `report` / `stop` |
| `hil_analyze` | `readOnlyHint: false` | `capabilities` / `resources` / `symbols` / `functions` / `rtos` / **`pc_trace`** / `instrumentation` / `crash` / `power` / `start_job` / `job_status` / `job_result` / `stop_job` |
| `hil_stream` | 实时流控制 | `status` / `start_rtt` / `stop_rtt` / **`read_rtt`** / **`send_rtt`** / **`rtt_send_and_expect`** / `start_jscope` / **`read_jscope`**（读取 J-Scope 采样环形缓冲与 min/max/mean 统计）/ `stop_jscope`（SWD 操作前须先停止活跃流） |

**Token 预算与自引导错误约定**：
- 所有工具返回默认施加 `max_chars=8000` 保护；超长内容自动保留头尾关键摘要并将完整内容落盘至 `full_output_path`（可传 `max_chars` 参数按需调整）。
- 工具报错（`isError=true`）会自动附带可操作恢复建议 `hint`（例如 RTT 占探针提示先 `hil_stream(action="stop_rtt")`、未对齐写提示 4 字节对齐），下一轮直接按 `hint` 自愈。

## 0.1 UI 硬件桥与协作/锁定模式（必须先遵守）

MCP 与原生 GPUI 桌面 UI 共享同一个 Rust `SerialManager` 与环形捕获源 (`Capture`)。开始任何串口或硬件操作前，优先调用 `hil_serial(action="ui_state")`（或 `get_ui_state`）查看实时会话与权限（`control_mode`、`capabilities`）：

1. **优先二进制入口**：
   - Windows：优先连接 Rust 原生 `hil-native.exe --mode stdio-mcp`（或 `bin/hil-daemon.exe`）
   - Linux：优先连接 Rust 原生 `hil-native --mode stdio-mcp`（或 `/usr/bin/hil-native --mode stdio-mcp`）
   - 原生 runtime 直接处理串口桥接、UI 共享、快照、离线分析与 HIL 计划；仅当需要 PyOCD/J-Link、CMSIS-Pack、SVD 等 Python 能力时，才自动拉起 `hil-python-worker`。

2. **串口共享协同（默认 `control_mode: "shared"`）与只读锁定（`control_mode: "ui_locked"`）**：
   - **共收共发（RX + TX 共享）**：UI 打开串口期间，`get_serial_snapshot` 与 `read_serial_data(include_tx=true)` 可同时获取硬件 RX 与桌面/MCP 发送的 TX 日志及游标状态，不清空 UI 环形缓冲。
   - **协同挂载 (`open_serial_port`)**：
     - `access_mode="observe"`：只读附加到桌面 UI 已打开串口。
     - `access_mode="control"` 或 `"shared"`：当串口已由 UI 以相同波特率打开且允许协同控制时，以共享读写模式附加（不会抢占或关闭 UI 连接）；当端口尚未打开时，由桌面桥代开并同步显示到 UI；无 UI 运行时则由 MCP 独立打开。若端口已以不同波特率打开，需调用 `reconfigure_serial` 在线修改，禁止静默重配置。
   - **发送与硬件控制同步**：在 `shared` 模式下，MCP 调用 `send_serial_data`、`set_serial_lines`（实时控制 `DTR` / `RTS`）、`reconfigure_serial`（在线修改波特率 / 数据位 / 停止位 / 校验位）及 `reset_serial` 均通过 Rust 串行事务锁 (`transaction`) 排队执行，并实时将 TX 日志、引脚指示灯与波特率变更推送回 GPUI 桌面界面。
   - **非破坏性分离 (`close_serial_port`)**：当目标串口由 UI 持有（`ui_attached=true`）时，MCP 调用 `close_serial_port` 仅分离 MCP 附着句柄 (`status: "detached"`)，保持桌面端串口连接不断开；仅 MCP 独立打开的串口会被物理关闭 (`status: "closed"`)。
   - **UI 只读保护 (`resource_busy`)**：若用户在 UI 点击切换为 **MCP 只读保护 (`MCP Locked`)**，或串口正在执行请求事务/固件烧录，所有写入/控制调用均会明确返回结构化 `resource_busy`（`isError=true`），此时 **禁止重试抢占**，仅保留 `get_ui_state`、`get_serial_snapshot` 和 `read_serial_data` 只读访问。

3. **SWD 探针与烧录安全边界**：
   - 探针与 RTS/DTR 复位遵守各自租赁/接线核对契约；不要因 `list_probes` 返回设备就假设独占。
   - `get_serial_snapshot` 带有 `session_id`、`latest_seq` 和 `gap` 时，必须如实报告会话切换或环形缓冲覆盖。

推荐的 AI 调试顺序是：`hil_diagnose`（一键体检）或 `hil_serial(action="ui_state")` → 按 `control_mode` 选择只读观测或 `batch_read_mem` / `send_and_expect` 协同控制 → 核对所有权与返回结果。

本 Skill 为 AI 助手提供针对 ARM Cortex-M 单片机硬件在环（Hardware-in-the-Loop, HIL）调试、固件烧录、寄存器级状态提取与硬故障（HardFault）根因分析的专业指引与标准操作规程。

通过连接至宿主机的 **DAPLink / CMSIS-DAP / J-Link** 调试器（支持 PyOCD 常驻会话池与原生 `probe-rs` 混合高速模式），AI 助手可以直接通过 MCP 工具调用底层硬件物理接口，执行无侵入式的 SWD 调试与自动化测试。

---

## 1. 什么时候调用 MCP 工具 (When to Invoke MCP)

当用户提出以下类型的需求或场景时，AI 助手**应主动并按需调用对应的 MCP 工具**：

### 场景 1：目标单片机死机、崩溃或 HardFault 诊断
* **触发特征**：
  - 用户反馈：“板子跑着跑着死机了”、“进入了 HardFault_Handler”、“程序卡在死循环”、“串口打印乱码后停止响应”。
* **动作指引**：
  - **第 1 步**：调用 `diagnose_hardfault` 提取崩溃现场寄存器（`CFSR`, `HFSR`, `BFAR`, `MMFAR`, `PC`, `LR`）以及自动位域解码结论。
  - **第 2 步**：如需深入查看崩溃上下文的寄存器组（`R0-R12`, `MSP`, `PSP`），调用 `read_core_registers`。
  - **第 3 步**：如需查看发生非法访问的物理地址附近的数据，调用 `read_memory(address=..., count=64)`。

### 场景 2：固件烧录与自动化部署
* **触发特征**：
  - 用户反馈：“帮我把刚才编译生成的 `.bin`/`.hex`/`.elf` 烧到板子上”、“更新单片机固件”、“烧录测试包”。
* **动作指引**：
  - 检查固件路径有效性后，调用 `flash_firmware(file_path=...)`。
  - 烧录完成后，调用 `reset_target(halt=false)` 复位并引导芯片运行新固件。

### 场景 3：运行时外设寄存器与内存状态排查
* **触发特征**：
  - 用户反馈：“帮我看看 GPIOA 的状态”、“串口为什么没有输出”、“检查某个全局变量或 FreeRTOS 任务堆栈”、“DMA 搬运是否完成”。
* **动作指引**：
  - 根据芯片外设基地址（如 STM32F4 `GPIOA_ODR = 0x40020014`），调用 `read_memory(address=0x40020014, count=4)`。
  - 将读取到的十六进制物理数据按外设位域格式（Bitfield）为用户进行结构化解析。

### 场景 4：免编译在线动态调参 / 寄存器修改
* **触发特征**：
  - 用户反馈：“把这个寄存器改一下试试”、“把某个标志位置 1”、“修改某个 RAM 参数无需重新编译”。
* **动作指引**：
  - 调用 `write_memory(address=..., value=...)` 直接修改目标物理寄存器或 RAM 变量。

### 场景 5：硬件复位与时序控制
* **触发特征**：
  - 用户反馈：“重启一下板子”、“让板子停在第一条指令”、“把单片机挂起 (Halt)”。
* **动作指引**：
  - 正常运行复位：调用 `reset_target(halt=false)`。
  - 调试挂起复位：调用 `reset_target(halt=true)`，保持 CPU 处于暂停状态以便读取初始寄存器。

### 场景 6：探针连接探测与硬件环境确认
* **触发特征**：
  - 用户反馈：“现在连了哪个下载器”、“检测当前 DAPLink 状态”。
* **动作指引**：
  - 调用 `list_probes` 列出当前宿主机所有可见的调试器唯一标识（Unique ID）、厂商名称及产品型号。

---

## 2. MCP 工具详细参考与使用规范 (Tool Reference & Schema)

### 1. `list_probes`
* **功能**：探测并列出所有连接至电脑的 DAPLink / CMSIS-DAP / JLink 硬件探针。
* **参数**：无。
* **示例调用**：
  ```json
  {}
  ```
* **返回格式**：
  ```json
  [
    {
      "unique_id": "0d28:0204:6E197F26",
      "description": "INGCHIPS CMSIS-DAP",
      "vendor_name": "INGCHIPS",
      "product_name": "CMSIS-DAP"
    }
  ]
  ```

---

### 2. `read_core_registers`
* **功能**：实时拉取 CPU 核心通用寄存器与 SCB 系统控制块寄存器。
* **参数**：
  - `probe_id` *(string, 可选)*：指定探针 ID；
  - `target_override` *(string, 可选)*：目标芯片型号（例如 `"stm32f103c8"`、`"stm32f407vg"`）。
* **返回数据**：`r0` ~ `r12`, `sp`, `lr`, `pc`, `xpsr`, `msp`, `psp`, `cfsr`, `hfsr`, `mmfar`, `bfar`。

---

### 3. `read_memory`
* **功能**：读取目标芯片指定内存地址的数据（支持 Flash、SRAM、外设寄存器映射区）。
* **参数**：
  - `address` *(integer | string, 必填)*：物理内存地址，如 `0x20000000` 或 `"0x40020014"`；
  - `count` *(integer, 默认 64)*：读取字节数（最大建议 4096）；
  - `probe_id` *(string, 可选)*；
  - `target_override` *(string, 可选)*。
* **返回数据**：起始地址、长度、HEX Dump 格式化字符串以及原始无符号字节数组。

---

### 4. `write_memory`
* **功能**：写入 32 位整型数值到目标芯片指定内存地址。
* **参数**：
  - `address` *(integer | string, 必填)*：32 位对齐的物理内存地址；
  - `value` *(integer | string, 必填)*：要写入的 32 位无符号整数；
  - `probe_id` *(string, 可选)*；
  - `target_override` *(string, 可选)*。
* **注意事项**：写外设寄存器前需确保该外设对应的总线时钟已开启，否则可能引发 Bus Fault。

---

### 5. `flash_firmware`
* **功能**：通过 SWD 协议将本地固件快速擦除并烧录至芯片 Flash。
* **参数**：
  - `file_path` *(string, 必填)*：固件文件（`.bin`, `.hex`, `.elf`）的绝对路径；
  - `target_override` *(string, 可选)*：芯片型号（如不提供则自动检测）；
  - `probe_id` *(string, 可选)*。
* **返回数据**：烧录状态、目标芯片、探针 ID 与复位/挂起后状态。

---

### 6. `reset_target`
* **功能**：通过 SWD 硬件复位引脚 (nRESET) 或软件 SYSRESETREQ 复位目标单片机。
* **参数**：
  - `halt` *(boolean, 默认 false)*：`true` 表示复位后立即挂起内核，`false` 表示复位后正常运行；
  - `probe_id` *(string, 可选)*；
  - `target_override` *(string, 可选)*。

---

### 7. `diagnose_hardfault`
* **功能**：**【核心诊断工具】** 自动挂起目标、提取 Cortex-M 异常堆栈与 SCB 寄存器，并完成精确的位域分析（CFSR/HFSR）。
* **参数**：
  - `probe_id` *(string, 可选)*；
  - `target_override` *(string, 可选)*。
* **位域诊断能力**：
  - **MemManage (MMFSR)**：`IACCVIOL` (指令越权), `DACCVIOL` (数据访问越权), `MMARVALID` (记录故障地址)。
  - **BusFault (BFSR)**：`PRECISERR` (精确总线错误), `IMPRECISERR` (非精确总线错误), `BFARVALID` (记录导致总线错误的非法访问地址)。
  - **UsageFault (UFSR)**：`UNDEFINSTR` (未定义指令), `INVSTATE` (非法 Thumb 状态), `UNALIGNED` (未对齐访问), `NOCP` (未开启浮点 FPU 协处理器)。
  - **HardFault (HFSR)**：`FORCED` (可配置错误升级为硬错误), `VECTTBL` (向量表读取失败)。

---

### 8. 串口硬件桥接与协同控制工具组 (`Serial Bridge`)
- `get_ui_state`：查看桌面 UI 当前连接的所有串口 (`serial_sessions`)、`control_mode` (`"shared"` / `"ui_locked"`) 及各项能力开关 (`capabilities`)。
- `get_serial_snapshot(port_name?, after?, limit?)`：按游标读取桌面端共享环形捕获 (`Capture`，包含 `RX`、`TX`、`INFO`、`ERROR`)，不清空缓冲。
- `list_serial_ports`：列出系统串口及活跃状态、共享桥接模式与默认标识。
- `open_serial_port(port_name, baudrate?, data_bits?, stop_bits?, parity?, access_mode?)`：以 `"observe"`（只读观测）或 `"control"`/`"shared"`（协同读写与引脚控制）挂载/打开串口。
- `close_serial_port(port_name?)`：若 UI 持有串口则仅从 MCP 侧分离 (`status: "detached"`) 而不断开 UI；若仅由 MCP 打开则关闭物理端口。
- `send_serial_data(data, port_name?, is_hex?, append_crlf?)`：在 `shared` 模式（或独立模式）下发送 ASCII / HEX 数据并同步回 UI 日志；锁定模式返回 `resource_busy`。
- `read_serial_data(port_name?, max_bytes?, timeout?, format?, clear_buffer?, include_tx?)`：读取增量日志（设为 `include_tx=true` 可同步返回带 `[TX]`/`[RX]` 方向标签的事件列表）。
- `set_serial_lines(port_name?, dtr?, rts?)`：在不断开 UI 串口的情况下直接置高/拉低 `DTR` 与 `RTS` 流控信号线并同步 UI 状态灯。
- `reconfigure_serial(port_name?, baudrate?, data_bits?, stop_bits?, parity?)`：在不关闭端口的情况下在线修改当前共享/独立串口波特率与帧格式 (`300..4000000`、`5..8`、`1/2`、`N/E/O`)。
- `reset_serial(port_name?, sequence?)`：按已验证 DAPLink 适配器极性执行 `"reset"` 或 `"bootloader"` 时序并同步线控状态到 UI。

---

## 3. 全量 MCP 工具索引 (Complete MCP Tool Catalog)

以下列出 `mcp-tools.json` 暴露的全部 68 个工具，按领域归类，供 AI 在规划调用前核对准确名称：

| 类别 | MCP 工具名列表 |
| --- | --- |
| **UI 桥接与串口控制** | `get_ui_state`, `get_serial_snapshot`, `list_serial_ports`, `open_serial_port`, `close_serial_port`, `send_serial_data`, `read_serial_data`, `set_serial_lines`, `reconfigure_serial`, `reset_serial` |
| **SWD 探针、核心控制与内存** | `list_probes`, `begin_probe_scope`, `read_core_registers`, `halt_target`, `resume_target`, `step_target`, `set_breakpoint`, `clear_breakpoint`, `backtrace`, `read_memory`, `write_memory`, `write_memory_byte`, `dump_memory_to_file`, `load_file_to_memory` |
| **烧录、校验、复位与故障恢复** | `flash_firmware`, `verify_flash`, `erase_flash`, `acknowledge_flash_recovery`, `reset_target`, `diagnose_hardfault`, `capture_hil_evidence`, `analyze_crash_bundle` |
| **RTT / J-Scope / RTOS / 显示与固件符号** | `start_rtt`, `read_rtt`, `send_rtt`, `stop_rtt`, `start_jscope_sampling`, `read_jscope_samples`, `stop_jscope_sampling`, `detect_rtos_kernel`, `capture_lcd_framebuffer`, `read_framebuffer_raw`, `parse_axf_symbols`, `parse_firmware_functions`, `resolve_symbol`, `analyze_firmware_resources`, `sample_pc_trace` |
| **SVD 与 CMSIS-Pack** | `svd_import_pack`, `svd_get_devices`, `svd_get_peripherals`, `svd_get_registers`, `svd_read_register`, `svd_read_all_registers`, `svd_write_register`, `svd_write_field`, `native_svd_assert` |
| **固件镜像合并与解析** | `read_memory_image`, `inspect_firmware_file`, `merge_hex_files`, `merge_bin_files` |
| **离线仪器测量与协议插件** | `get_debug_capabilities`, `analyze_power_capture`, `start_debug_analysis`, `get_debug_analysis_status`, `stop_debug_analysis`, `get_debug_analysis_result`, `analyze_instrumentation`, `protocol_plugin_analyze` |
| **HIL 自动化测试编排** | `validate_hiltest`, `run_hiltest`, `get_hiltest_status`, `get_hiltest_events`, `get_hiltest_report`, `stop_hiltest` |

---

## 4. 标准 AI 协同排错工作流 (Standard Workflows)

### 工作流 A：单片机 HardFault 智能排障全流程

```mermaid
sequenceDiagram
    autonumber
    actor User as 开发者
    participant AI as AI 调试助手 (Agent)
    participant MCP as HIL MCP Server
    participant MCU as 目标单片机 (Target MCU)

    User->>AI: "板子死机了，帮我查一下为什么进入了 HardFault"
    AI->>MCP: 调用 diagnose_hardfault()
    MCP->>MCU: 挂起内核并读取 SCB (CFSR, HFSR, BFAR, PC, LR)
    MCU-->>MCP: 返回原始寄存器物理值
    MCP-->>AI: 返回位域解码结果与推荐排查方向
    
    alt 故障地址有效 (BFARVALID / MMARVALID)
        AI->>MCP: 调用 read_memory(address=BFAR, count=16)
        MCP->>MCU: 读取非法地址物理内存
        MCU-->>MCP: 返回该内存段 Dump
        MCP-->>AI: 返回数据
    end

    AI->>User: 输出故障成因分析、出错源码文件行号推断与解决方案
```

#### AI 诊断建议输出模版：
1. **崩溃类型判定**：明确指出是总线错误 (BusFault)、内存访问越权 (MemManage) 还是非法状态 (UsageFault)；
2. **发生崩溃的代码位置**：结合 `PC` 寄存器值（如 `PC=0x08001F4C`）定位具体函数；
3. **关键物理地址**：若 `BFARVALID` 置 1，指出引起错误的物理内存地址（如 `0x40021000`）；
4. **根因归纳与排查清单**：
   - 是否存在空指针解引用（如 `ptr->data`，而 `ptr == NULL`）；
   - 是否访问了未使能时钟的外设寄存器；
   - 是否在中断服务程序中使用了 `float` 运算但未使能 FPU (`SCB->CPACR`)；
   - 是否堆栈溢出（检查 `SP` 是否超出 RAM 边界）。

---

## 5. 安全防护与最佳实践 (Safety Guidelines)

1. **写内存前二次校验**：
   - 在调用 `write_memory` 时，严禁随意向芯片 Flash 映射区（如 `0x08000000`）写入普通数据（Flash 写入必须按页擦除并遵循特定解锁时序，应使用 `flash_firmware` 工具）。
2. **地址 32 位对齐规范**：
   - 绝大多数 Cortex-M 外设寄存器要求严格的 4 字节（32-bit）对齐，访问地址的末两位十六进制必须为 `0`, `4`, `8`, `C`。
3. **总线时钟依赖意识**：
   - 调试外设（如 USART、SPI、I2C、CAN）前，如果读取到的寄存器全是 `0x00000000` 或直接触发 `PRECISERR`，首先应检查对应 RCC 时钟使能寄存器。
4. **低功耗唤醒机制**：
   - 如果单片机进入了 `WFI` (Wait For Interrupt) 或 `Standby` 深度睡眠模式，SWD 调试引脚可能会被关闭。此时可在复位引脚保持拉低时调用 `reset_target(halt=true)` 进行连线。
