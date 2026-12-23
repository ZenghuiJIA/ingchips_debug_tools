---
name: embedded-hil-debugger
description: >-
  Expert skill for Embedded Hardware-in-the-Loop (HIL) debugging and testing via AI-HIL Debugger's pure-Rust 9-in-1 Compact MCP (`hil-native`).
  Use when interacting with DAPLink/CMSIS-DAP/J-Link hardware probes, diagnosing Cortex-M HardFault crashes,
  reading/writing MCU registers, SRAM or ELF variables, flashing firmware via CMSIS-Pack .FLM/PyOCD/ING UART ISP,
  running BLE 2-Wire DTM / HCI H4 RF tests, analyzing ELF/MAP resources, or coordinating shared UART serial sessions.
---

# Embedded HIL Debugger — Pure-Rust 9-in-1 Compact MCP Skill

## 1. 首选调用心法：Compact-First + 零副作用 Resources

MCP 服务默认运行于纯 Rust **`hil-native --mode stdio-mcp`（Compact 模式，常驻内存 ~11.7 MB、日常 0 Python 子进程）**：
- 日常 **SWD 探针/内存、SVD/CMSIS-Pack、HardFault 诊断、RTT/J-Scope 流、ELF/MAP 分析、串口桥接、BLE DTM 以及纯 Rust `.FLM` 烧录** 均直接由原生 Rust 执行；仅回退 PyOCD 或复杂编排时按需拉起 Python Worker，空闲 **60s 自动回收**。
- 默认暴露 **9 个高内聚路由工具**（省 ~69% Schema Token，并附带 `annotations` 只读/破坏性提示）；如需传统 68 个扁平工具列表可传 `--mcp-profile=full`，且全部 68 个旧工具名在 `tools/call` 中始终 100% 向后兼容。

### 1.1 开局零副作用资源（优先挂载 `resources/read`）
| Resource URI | 内容 | 适用场景 |
| --- | --- | --- |
| `hil://status` | 运行态总览（`hil-native` 版本、Python Worker 状态、UI 桥状态、串口列表、活跃流） | 首次接入或排查占用 |
| `hil://probes` | 在线 SWD 探针列表（不暂停目标核） | 多探针场景确认显式 `probe_id` |
| `hil://packs` | 内置 + 已导入 CMSIS-Pack 芯片、纯 Rust `.FLM` 就绪状态与 SVD 绑定 | 烧录/SVD 查询前确认芯片名 |
| `hil://ui/state` | 桌面 UI 活跃串口、`control_mode`（`shared` / `ui_locked`）、能力矩阵 | 串口操作前确认读写权限 |
| `hil://serial/ports` | 系统串口清单（VID/PID/序列号/开关状态） | 选定串口号 |
| `hil://capabilities` | 完整硬件与分析能力声明 | 能力探测 |

### 1.2 内置工作流模板（`prompts/list`）
`triage_hardfault` · `flash_and_verify` · `serial_command_test` · `inspect_peripheral_svd` · `live_watch_var_debug`

### 1.3 9 合 1 Compact 工具路由总览
| 工具 | 关键 `action` 与高频参数 | 推荐用途 |
| --- | --- | --- |
| **`hil_diagnose`** | 单轮体检：`probe_id` / `target_override` / `axf_path` / `port_name` / `allow_halt`（默认 `true`，时序敏感目标传 `false`） | 死机/HardFault 一键收集探针 + 串口尾部 + SCB `CFSR`/`HFSR`/`BFAR` + 异常栈回溯 |
| **`hil_probe`** | `list` / `read_mem` / **`batch_read_mem`**（默认 `format="hexdump"` 省 70% Token，亦支持 `u32`/`b64`/`raw`）/ **`read_var`** / **`read_vars`** / **`write_var`** / **`search_mem`** / `write_mem` / `write_byte` / `core_regs` / `halt` / `resume` / `step` / `set_breakpoint` / `clear_breakpoint` / `backtrace` / `capture_lcd` / `reset` / `dump` / `load` | SWD 批量读内存、免协议按 ELF 符号读写变量、核控/断点/回溯、抓 LCD 显存、复位 |
| **`hil_serial`** | `list` / `open` / `close` / `send` / `read`（支持 `port`/`port_name`、`client_id` 独立游标、`tail` 首次默认取最新尾部、`from_start`、`include_tx`）/ **`send_and_expect`** / **`ble_dtm`**（`dtm_mode="two_wire"\|"hci_h4"`, `dtm_cmd="reset"\|"rx_test"\|"tx_test"\|"test_end"`, `channel`, `length`, `payload`, `phy`, `dry_run`）/ `snapshot` / `reset` / `lines` / `reconfigure` / `ui_state` | 桌面共享串口收发、AT 握手、DTR/RTS 线控与 BLE 射频 DTM/HCI 测试 |
| **`hil_flash`** | **`list_targets`** / `flash` / **`flash_and_verify`** / `verify` / `erase`（双轨参数 **`backend="auto"\|"probe-rs"\|"native"\|"pyocd"`**、`base_address`、`pack_path`、`verify`）/ **`ing_uart_flash`** / `inspect` / `merge_bin` / `merge_hex` / `recover` | 纯 Rust CMSIS-Pack `.FLM` 双轨烧录与校验、INGChips 串口 ISP 烧录、固件合并 |
| **`hil_svd`** | `devices` / `peripherals` / `registers` / `read` / `read_all` / `write` / `write_field` / `import_pack` | CMSIS-SVD 外设寄存器与安全位域读写（内置 `.pack` 零 Python 解析） |
| **`hil_analyze`** | `capabilities` / **`resources`**（细分参数：`group_by="all"\|"section"\|"symbol"\|"module"`, **`sort_by="total"\|"flash"\|"ram"\|"name"`**, `min_bytes`, `top_n`, `filter_keyword`, `include_sections`, `include_symbols`）/ `symbols` / `functions` / `rtos` / `pc_trace` / `instrumentation` / `crash` / `power` / `start_job` / `job_status` / `job_result` / `stop_job` | ELF/MAP 静态占用精细分析、符号定位、RTOS 识别、PC 采样热点与离线分析 |
| **`hil_stream`** | `status` / `start_rtt` / `read_rtt` / `send_rtt` / `rtt_send_and_expect` / `stop_rtt` / `start_jscope` / `read_jscope` / `stop_jscope` | 原生 SWD SEGGER RTT 收发握手与 J-Scope 采样缓冲统计（独占 SWD 前须先停止活跃流） |
| **`hil_test`** | `validate` / `run` / `status` / `events` / `report` / `stop` | 自动化 HIL YAML/JSON 测试计划校验、运行与报告查询（桌面编排器同时支持 `ble.scan_assert` / `ble.gatt_write` / `ble.gatt_expect_notify` 无线步骤） |
| **`hil_ble`** | 离线零依赖：`adv_decode` / `adv_build`（生成 C 数组）/ `hci_decode` / `param_calc` / `dtm_encode`；桌面桥联动：`scan_start` / `scan_stop` / `devices` / `connect` / `disconnect` / `gatt_read` / `gatt_write` / `gatt_subscribe` | BLE 广播解析构造、HCI 解码、参数合规计算及 PC 原生蓝牙 Central 扫描/GATT 调试 |

---

## 2. 桌面 UI 协同桥与权限契约（Desktop Bridge）

MCP 与原生 GPUI 桌面端共享同一套 `SerialManager`、环形捕获缓冲（`Capture`）及 SWD 租约仲裁：
1. **先查状态再操作**：串口或板级操作前优先读 `hil://ui/state` 或调用 `hil_serial(action="ui_state")` 核对 `control_mode`（默认 `"shared"`，或只读锁定 `"ui_locked"`）。
2. **串口共享协同（`control_mode="shared"`）**：
   - `open` 支持 `access_mode="shared" | "control" | "observe"`；当串口已由桌面 UI 打开且波特率一致时，MCP 直接协同挂载不打断 UI，若波特率不同须显式调用 `reconfigure`，禁止静默篡改。
   - **发送实时回显**：MCP 调用 `send` / `send_and_expect` / `ble_dtm` 发送的帧会以 `[MCP]` 实时回显至桌面串口窗口；`set_serial_lines`（`dtr`/`rts`）、`reconfigure_serial` 与 `reset_serial` 均通过事务锁串行执行并同步桌面状态灯。
   - **增量游标与尾部读取**：`read`（`read_serial_data`）支持独立 `client_id`（多 Agent 不互相推进游标），首次读取默认 `tail=true` 取最新尾部日志（如需从最早缓冲开始传 `from_start=true`），传 `include_tx=true` 可同步获取带 `[TX]`/`[RX]` 方向标签的完整交互记录；`get_serial_snapshot` 若返回 `gap` 或新 `session_id` 必须如实向用户汇报断档/重连。
   - **无损分离**：对桌面端持有（`ui_attached=true`）的串口调用 `close` 仅分离 MCP 句柄（`status: "detached"`），绝不断开桌面连接。
3. **只读保护（`control_mode="ui_locked"` -> `resource_busy`）**：
   - 当用户在桌面端点击「独占锁定」或串口正在烧录时，所有写入/控制调用均返回结构化 `resource_busy`（`isError=true`）。**严禁循环重试抢占**，仅保留 `ui_state`、`snapshot`、`read` 只读观测。
4. **SWD 互斥仲裁**：执行 `hil_probe` / `hil_flash` / `hil_diagnose` / `hil_svd(read/write)` 前，若存在活跃 RTT / J-Scope 流须先调用 `hil_stream(action="stop_rtt" | "stop_jscope")`。

---

## 3. 七大高频实战配方（Compact JSON 示例）

### 配方 1：HardFault / 死机一键溯源
```json
// Step 1: 一键体检（读取 SCB CFSR/HFSR/BFAR/MMFAR + 异常栈回溯 + 串口尾部）
{"name": "hil_diagnose", "arguments": {"axf_path": "build/app.axf", "port_name": "COM3", "allow_halt": true}}
// Step 2: 若 BFARVALID=1，读取非法地址与栈顶附近内存（单次批量读取省 Token）
{"name": "hil_probe", "arguments": {"action": "batch_read_mem", "format": "hexdump", "reads": [
  {"address": "0x20003FC0", "count": 64, "label": "stack_top"},
  {"address": "0x40001000", "count": 32, "label": "fault_region"}
]}}
```
*解码要点*：`MMFSR`（`IACCVIOL`/`DACCVIOL`/`MMARVALID`）、`BFSR`（`PRECISERR`/`IMPRECISERR`/`BFARVALID`）、`UFSR`（`UNDEFINSTR`/`INVSTATE`/`UNALIGNED`/`NOCP`）、`HFSR`（`FORCED`/`VECTTBL`）。

### 配方 2：纯 Rust `.FLM` 双轨烧录与校验（默认零 Python）
```json
// Step 1: 确认芯片是否在纯 Rust CMSIS-Pack .FLM 支持列表
{"name": "hil_flash", "arguments": {"action": "list_targets"}}
// Step 2: 优先纯 Rust .FLM 烧录并回读校验（未适配芯片自动回退 PyOCD；也可显式指定 backend="probe-rs" 或 "pyocd"）
{"name": "hil_flash", "arguments": {"action": "flash_and_verify", "file_path": "build/app.bin", "target_override": "ING91800", "base_address": "0x02004000", "backend": "auto", "after_flash": "reset"}}
```

### 配方 3：串口 AT 握手与带独立游标的协同日志读取
```json
// 单轮原子发送并等待正则/关键词回复
{"name": "hil_serial", "arguments": {"action": "send_and_expect", "port_name": "COM3", "data": "AT+VER", "append_crlf": true, "expect": "OK", "timeout_ms": 2000}}
// 多 Agent 独立游标读取最新尾部（含 TX 回显）
{"name": "hil_serial", "arguments": {"action": "read", "port_name": "COM3", "client_id": "triage-agent", "tail": true, "include_tx": true}}
```

### 配方 4：BLE 2-Wire DTM / HCI H4 射频测试
```json
// 离线预演组帧（dry_run=true，不碰硬件）
{"name": "hil_serial", "arguments": {"action": "ble_dtm", "dtm_mode": "two_wire", "dtm_cmd": "tx_test", "channel": 19, "length": 37, "payload": 0, "dry_run": true}}
// 实机 2-Wire DTM 结束并读取真实控制器计包（严禁用串口分包数冒充收包数）
{"name": "hil_serial", "arguments": {"action": "ble_dtm", "port_name": "COM5", "dtm_mode": "two_wire", "dtm_cmd": "test_end", "timeout_ms": 1500}}
// HCI H4 2M PHY 扩展定频发射
{"name": "hil_serial", "arguments": {"action": "ble_dtm", "port_name": "COM5", "dtm_mode": "hci_h4", "dtm_cmd": "tx_test", "channel": 20, "length": 255, "payload": 2, "phy": 2}}
```

### 配方 5：SVD 外设寄存器安全检查与位域改写
```json
// Step 1: 查询外设寄存器元数据（确认 access 与 readAction）
{"name": "hil_svd", "arguments": {"action": "registers", "device_name": "ING91800", "peripheral_name": "UART0"}}
// Step 2: 跳过 WO 与 readAction=clear 寄存器，只读安全状态/控制寄存器
{"name": "hil_svd", "arguments": {"action": "read_all", "addresses": ["0x40001018", "0x4000102C", "0x40001030"]}}
// Step 3: 精确修改指定位域
{"name": "hil_svd", "arguments": {"action": "write_field", "address": "0x40001030", "bit_offset": 0, "bit_width": 1, "value": "1"}}
```

### 配方 6：ELF 免协议变量直读 & 精细固件资源分析
```json
// 按 RAM 降序、过滤 >= 256B 的 Top 15 占用符号与段
{"name": "hil_analyze", "arguments": {"action": "resources", "file_path": "build/app.elf", "chip_flash_size": 524288, "chip_ram_size": 65536, "sort_by": "ram", "min_bytes": 256, "top_n": 15}}
// 免改固件直接按 C 符号名批量读 SRAM 变量
{"name": "hil_probe", "arguments": {"action": "read_vars", "elf_path": "build/app.elf", "symbols": ["g_ble_state", {"symbol_name": "g_motor_rpm", "var_type": "f32"}]}}
```

### 配方 7：SEGGER RTT 交互与 J-Scope 实时流
```json
{"name": "hil_stream", "arguments": {"action": "start_rtt", "ram_start": "0x20000000", "ram_size": "0x10000"}}
{"name": "hil_stream", "arguments": {"action": "rtt_send_and_expect", "data": "stat\n", "expect": "heap_free", "timeout_ms": 2000}}
// 执行 SWD 烧录或内存读前务必停止流
{"name": "hil_stream", "arguments": {"action": "stop_rtt"}}
```

---

## 4. 硬件安全红线与错误自愈速查

1. **多探针严禁盲选**：`hil://probes` 返回多只探针时，执行写入、烧录、复位或擦除**必须显式指定 `probe_id`**。
2. **禁止裸写 Flash 与非对齐外设寄存器**：Flash 必须走 `hil_flash`；Cortex-M 32-bit 外设寄存器写入须严格 4 字节对齐（末位 `0/4/8/C`），且确认外设总线时钟已使能。
3. **SVD 副作用保护**：严禁对 `write-only`（`WO`）或 `readAction=clear`（如 UART DATA FIFO / 清中断标志寄存器）盲目批量读取或按普通读改写处理。
4. **BLE DTM 参数边界与真实统计**：2-Wire DTM 仅支持 1M PHY、`channel 0..=39`、`length 0..=63`、`payload 0..=3`（扩展参数请切 `dtm_mode="hci_h4"`）；测试收包数以控制器应答为准，禁止用串口接收字节块数替代。
5. **Token 预算与自引导 `hint`**：默认返回上限 `max_chars=8000`，超长输出自动保留关键头尾并将完整结果落盘至 `full_output_path`。遇到 `isError=true` 时按返回 `hint` 自愈：
   - `resource_busy`（UI 独占锁定）→ 停止写重试，提示用户切换桌面端为「MCP 共享」或仅做只读观测；
   - RTT/J-Scope 占锁 → 先调用 `hil_stream(action="stop_rtt" | "stop_jscope")`；
   - 低功耗 `WFI`/Standby 无法连接 SWD → 调用 `hil_probe(action="reset", halt=true)` 复位挂起后连线；
   - `.FLM` 烧录未适配目标或异常 → 传 `backend="pyocd"` 切换兼容回退轨。

---

## 5. 附录：68 个 Legacy 工具向后兼容索引

以下 68 个历史扁平工具名在 `tools/call` 与 `--mcp-profile=full` 中保持 100% 兼容（日常请优先使用第 1 节 Compact `hil_*` 工具）：

| 领域（对应 Compact 工具） | Legacy 工具名列表 |
| --- | --- |
| **UI 桥接与串口控制**（`hil_serial`） | `get_ui_state`, `get_serial_snapshot`, `list_serial_ports`, `open_serial_port`, `close_serial_port`, `send_serial_data`, `read_serial_data`, `set_serial_lines`, `reconfigure_serial`, `reset_serial` |
| **SWD 探针、核控与内存**（`hil_probe`） | `list_probes`, `begin_probe_scope`, `read_core_registers`, `halt_target`, `resume_target`, `step_target`, `set_breakpoint`, `clear_breakpoint`, `backtrace`, `read_memory`, `write_memory`, `write_memory_byte`, `dump_memory_to_file`, `load_file_to_memory` |
| **烧录、校验、复位与诊断**（`hil_flash` / `hil_diagnose`） | `flash_firmware`, `verify_flash`, `erase_flash`, `acknowledge_flash_recovery`, `reset_target`, `diagnose_hardfault`, `capture_hil_evidence`, `analyze_crash_bundle` |
| **RTT / J-Scope / RTOS / LCD / 符号**（`hil_stream` / `hil_analyze` / `hil_probe`） | `start_rtt`, `read_rtt`, `send_rtt`, `stop_rtt`, `start_jscope_sampling`, `read_jscope_samples`, `stop_jscope_sampling`, `detect_rtos_kernel`, `capture_lcd_framebuffer`, `read_framebuffer_raw`, `parse_axf_symbols`, `parse_firmware_functions`, `resolve_symbol`, `analyze_firmware_resources`, `sample_pc_trace` |
| **SVD 与 CMSIS-Pack**（`hil_svd`） | `svd_import_pack`, `svd_get_devices`, `svd_get_peripherals`, `svd_get_registers`, `svd_read_register`, `svd_read_all_registers`, `svd_write_register`, `svd_write_field`, `native_svd_assert` |
| **固件镜像解析与合并**（`hil_flash`） | `read_memory_image`, `inspect_firmware_file`, `merge_hex_files`, `merge_bin_files` |
| **离线仪器测量与协议插件**（`hil_analyze`） | `get_debug_capabilities`, `analyze_power_capture`, `start_debug_analysis`, `get_debug_analysis_status`, `stop_debug_analysis`, `get_debug_analysis_result`, `analyze_instrumentation`, `protocol_plugin_analyze` |
| **HIL 自动化编排**（`hil_test`） | `validate_hiltest`, `run_hiltest`, `get_hiltest_status`, `get_hiltest_events`, `get_hiltest_report`, `stop_hiltest` |
