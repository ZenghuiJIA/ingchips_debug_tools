# AI-HIL Debugger 使用指南（User Guide）

> 适用版本：**v1.6.0+（GPUI Native 原生桌面版 + 纯 Rust 9 合 1 Compact MCP）**  
> 本指南系统介绍 AI-HIL Debugger 的全局操作、15 个专业嵌入式调试工作区、AI Agent MCP 协同以及常见问题排查。

---

## 目录

- [1. 安装启动与全局界面](#1-安装启动与全局界面)
- [2. 通信与协议分析（串口终端 / 实时波形 / BLE RF）](#2-通信与协议分析)
- [3. 固件烧录与镜像工具（SWD 烧录 / 固件合并 / 资源分析）](#3-固件烧录与镜像工具)
- [4. SWD 深度调试（SVD / RTOS / LCD / HardFault / 内存与 Live Watch / MCU 剖析）](#4-swd-深度调试)
- [5. 自动化与效率工具（HIL 编排 / 进制校验 / AI Copilot & MCP）](#5-自动化与效率工具)
- [6. 常见问题排查（FAQ）](#6-常见问题排查faq)

---

## 1. 安装启动与全局界面

### 1.1 获取与启动
- **Windows**：
  - 安装版：`*-setup.exe`（NSIS，支持当前用户或全机安装）或 `*.msi`（WiX）
  - 便携版：解压 `AI-HIL-Debugger-GPUI-*-windows-x64.zip` 后直接双击 `AI-HIL-Debugger.exe`
  - **内置进程保护**：Windows 端通过 Win32 Job Object（`KILL_ON_JOB_CLOSE`）在退出时自动级联回收后台子进程，杜绝关闭后探针或串口残留占用。
- **Linux**：提供 `.deb`、`.AppImage` 与便携 `.tar.gz`。

### 1.2 顶栏全局上下文（跨页面共享）
软件顶部状态栏维护全局共享上下文，切换任意工作区均自动复用，无需重复选择文件或芯片：
- **目标芯片预设**：内置 `ing9188xx`、`ing9168xx`、`ing20xx`、`ing926xx`、`stm32f4xx`、`stm32g4xx`、`nrf52840`。
- **SWD 时钟频率**：一键下拉切换 `1MHz / 2MHz / 4MHz / 8MHz`。
- **全局 ELF 载入（`+ 载入 ELF`）**：一次加载 `.elf` / `.axf`，**SWD 烧录、资源分析、Live Watch、实时波形 ELF 直采、HardFault 源码定位、RTOS 追踪、MCU 热点剖析** 全部自动共享同一份解析缓存。
- **内存监控与外观速切**：实时显示当前进程 RSS 内存占用，支持一键切换 9 套暗色/亮色主题、中简/中繁/英文界面，以及高分屏 UI 缩放。

### 1.3 全局快捷键速查
| 快捷键 | 功能说明 |
| :--- | :--- |
| `Ctrl + K` | 打开 **全功能模块快捷导航**（支持输入关键字实时过滤，回车直达 15 个工作区） |
| `Ctrl + ,` | 打开 / 关闭 **全局设置** 弹窗 |
| `Ctrl + 1` ~ `Ctrl + 9` | 快速切换前 9 个主工作区 |
| `Ctrl + F` | 在 **串口终端** 或 **SVD 寄存器** 页面快速聚焦搜索框 |
| `Ctrl + =` / `Ctrl + -` / `Ctrl + 0` | 放大 / 缩小 / 重置全局 UI 缩放（100% 独立于等宽代码字号，换肤绝不重置） |
| `Esc` | 关闭快捷导航、设置弹窗或悬浮菜单 |

### 1.4 全局设置核心选项（`Ctrl + ,`）
- **换肤、字体与终端外观**：支持暗色/亮色/跟随系统、自定义 `#RRGGBB` 强调色、独立调节 UI 字体与等宽字体/字号，以及 **串口终端单色配色预设**（经典终端绿 `#22C55E`、荧光绿 `#4ADE80`、琥珀金 `#F59E0B`、赛博青 `#06B6D4` 等，统一覆盖 `RX`/`TX`/`SYS`/`ERR` 日志）。
- **Debug 探针后端双轨引擎**：
  - **`PyOCD (常驻 Session)`**：纯 PyOCD 轨道，启用常驻探针 Session 池与 32-bit 块读，兼容全部传统烧录脚本；
  - **`probe-rs 混合兼容模式`（双轨并行）**：原生 Rust `probe-rs` 直连 SWD MEM-AP 低延迟读内存、免驱动 RTT 及 **CMSIS-Pack `.FLM` 原生烧录**；遇到未内置 `.FLM` 的目标芯片自动无缝回退 PyOCD。
- **AI 集成一键部署**：一键将 `embedded-hil-debugger` MCP（指向 `bin/hil-native`）与 `SKILL.md` 同步安装到本机 Antigravity / Claude Code / Cursor / Codex / OpenCode / CCSwitch 等 AI 客户端。
- **工程档案（`.hilproj.json`）**：支持一键导出/导入当前工程配置（不包含敏感 `API Key`）。
- **应用内更新（仅 Windows）**：支持自动检查 GitHub Releases 最新版本、自定义 HTTPS 镜像前缀、SHA-256 校验下载并一键启动安装程序。

---

## 2. 通信与协议分析

### 2.1 串口终端（串口 / TCP / UDP / 原生 SWD RTT）
![串口终端](screenshots/serial-terminal.png)

**适用场景**：日常串口调试、多设备同时观测、网络透传、免 J-Link Server 的原生 RTT 日志查看、VOFA+ 调参及 INGChips 串口烧录。

**核心用法**：
1. **连接与波特率**：支持自动枚举物理串口与内置 **`VCOM0` / `VCOM1` 虚拟回环串口**（无硬件即可互发联调）；波特率下拉覆盖 `1200` ~ `8M`，并支持自定义波特率及标准 `8N1` / `DTR` / `RTS` 线控。
2. **多标签与分屏**：点击顶部标签栏 `+` 新建会话，支持切换 **单屏 / 水平分屏 / 垂直分屏**，双击标签可自定义别名；每个标签可独立选择传输类型（串口 / TCP Client / TCP Server / UDP / SWD RTT）。
3. **正交显示与分帧控制**（三大维度完全解耦）：
   - **RX 分帧模式**：`按 \n`（文本行）、`超时 30ms`（二进制帧）、`连续流`；
   - **显示与换行**：支持 `ASCII` / `HEX` / `ADC` / `TTY 交互终端`（VT100），独立控制 `自动换行`、`时间戳 + Δt ms`、`显示 TX`、`ANSI 颜色渲染` 与字符编码（`UTF-8` / `GBK` / `Latin1`）。
4. **悬浮右键菜单与高效复制**：在接收区任意位置右键即可快速清屏、切换显示模式/编码/配色、显隐 TX，或一键 **`复制全部日志` / `全部(含时间戳)` / `全部 HEX`**（自动剥离 ANSI 控制码）；也支持单击/Shift 连选 + `Ctrl+C`、`Ctrl+A` 全选。
5. **六大右侧功能抽屉**（点击工具栏右侧图标随时展开/收起）：
   - **VOFA+ 控件面板**：自定义滑块、开关、数值步进器与快捷按钮，用模板语法将数值直接拼装为串口/HEX 指令下发；
   - **自定义二进制协议**：可视化配置帧头、字段（`u8/i16/u16/f32/bool` 等）、校验（SUM8/XOR8/CRC16/CRC32）与帧尾，支持双向组帧发送与 RX 实时解包入波形；
   - **指令分组**：保存常用 AT / 调试指令集，支持单发与循环定时发送；
   - **自动触发器**：命中关键词或正则后自动回发指令或记录事件；
   - **Modbus 工具**：快速组装并发送 Modbus RTU/ASCII 帧（自动计算 CRC16/LRC）；
   - **INGChips UART ISP**：原生 Rust 实现的 ING918/ING916 串口固件烧录器，支持 `.ini` 工程与多段 `.bin`。
6. **MCP 共享协同开关**：顶栏默认开启 **`MCP 共享`**，允许 AI Agent 并发读取日志与发送指令（AI 发送的帧会以 `[MCP]` 实时回显到当前窗口）；需要完全禁止外部写入时可一键切换为 **`独占锁定`**。

---

### 2.2 实时波形示波器（多数据源 & 免协议 ELF 直采）
![实时波形示波器](screenshots/waveform-plotter.png)

**适用场景**：传感器曲线观测、PID 闭环调参、电机/电源纹波 FFT 频谱分析、不改固件直接监测 MCU 全局变量波形。

**核心用法**：
1. **接入五大真实数据源**（启动默认干净空态，绝不混入虚假 `[SIM]` 通道）：
   - **流式协议源（串口 / RTT / TCP / UDP）**：在串口终端打开任意连接后自动推送到本页，顶栏按数据源独立选择解析协议：
     - `Auto`：自动识别 CSV、键值对（`temp:26.5, vbat:3.3`）、JSON（`{"v":3.3}`）与 FireWater，自动剥离 ANSI 彩色转义码；
     - `FireWater`：纯文本行流，忽略二进制噪声；
     - `JustFloat`：小端 IEEE-754 `f32` 数组 + `00 00 80 7F` 帧尾，支持跨包拆帧重组；
     - `Custom Binary`：直接复用串口自定义协议 Schema 跨源解包。
   - **免协议 ELF 变量直采（SWD 直读）**：点击顶栏 **`ELF 变量直采`**，加载 `.elf` 后勾选全局变量或结构体成员，通过 SWD 自动合并相邻地址批量读取 SRAM，**无需修改一行固件代码或占用串口带宽**。
   - **50Hz 演示模式**：无硬件时可点击 **`50Hz 演示`** 预览波形与 FFT，所有通道强制标注 `[SIM]` 并与真实采样严格隔离。
2. **坐标轴、刷新率与视图控制**：
   - **刷新率**：支持 `20 / 30 / 50 / 60 / 120 / 240Hz / 无限制`；
   - **Y 轴模式**：`自适应 Y` / `锁定当前 Y` / `自定义上下限`；
   - **X 轴模式**：`按点数` 或 **`按真实时间 (ms)`**（精准对齐不同采样率的异步多数据源）；
   - **模式与测量**：支持叠加/分图堆叠、暂停冻结、边沿/单次触发、滚轮缩放、左键拖拽平移、双游标 `Δt / Hz / ΔY` 测量、**Radix-2 FFT 频谱（线性/dB）**、**XY Lissajous 相位图**，以及 CSV / JSON / FFT 一键导出与摘要复制。

---

### 2.3 BLE 综合调试工作台（Central / RF-HCI-扫频-PCAP / 广播构造 / 参数计算 / FOTA 无线升级）
**适用场景**：PC 本机零硬件扫描与 GATT 调试、BLE 广播包解析与 SDK 代码生成、蓝牙产测 40 信道扫频与双板金机对测、HCI/ATT/空中 LL 包 PCAP 回放解码、连接参数合规评估，以及无线 FOTA 固件升级。

工作台顶部提供 **5 个纯 Rust 子标签页**（蓝牙 Central 采用惰性单线程设计，启动零内存/零线程开销）：
1. **蓝牙 Central（扫描 / GATT）**：
   - 直接调用电脑本机蓝牙（Windows WinRT / Linux BlueZ），支持名称/MAC/厂商/UUID 关键字过滤与 RSSI 门槛过滤；
   - 点击设备支持一键 **「推 RSSI 入波形」**，点击 **「连接」** 自动枚举 GATT Service / Characteristic 树（附 SIG 标准 UUID 名称与 `RD/WR/WNR/NTF/IND` 权限徽章）；
   - 支持 HEX / UTF-8 读写（`Write Req` / `Write NoRsp`）、Notify/Indicate 订阅、实时速率（`KB/s`）统计，以及一键 **「Notify → 波形」** 直接把无线传感器数据绘入示波器。
2. **RF / HCI / 扫频 / PCAP 控制台**：
   - **2-Wire DTM & HCI H4**：支持 2-Wire DTM（1M / `0..=63B`）与 HCI H4（含 BLE 5.2 ISO、`1M / 2M / Coded`、`0..=255B`）；
   - **40 信道自动扫频 & 双串口金机对测**：支持 `3点 (0/19/39)` / `广播 (37/38/39)` / `全40信道 (0..39)` 自动扫频，可选绑定第二路「金机 TX 串口」自动编排对测并一键复制 PER CSV 报告；
   - **Vendor HCI 快捷模板**：内置 `读 BD_ADDR`、`CW 单载波模板`、`TX Power +4dBm` 及任意自定义 H4 HEX 发送；
   - **实时协议解码 & PCAP 回放**：支持导出 Wireshark PCAP（LinkType 201），并支持 **`导入 PCAP 回放`**（原生解析 LinkType 201/187 HCI H4 及 LinkType 251/256 BLE LL 空中广播/数据抓包）。
3. **广播包解析 & 构造**：
   - 左侧离线解码任意十六进制 AD 广播包（自动识别 Flags、16/128-bit UUID、名称、厂商 ID 与 **Apple iBeacon**）；
   - 右侧可视化拼装传统（31B）/ 扩展（255B）广播载荷并实时检测超限，一键复制 HEX 或 **`static const uint8_t adv_data[]` C 语言数组**。
4. **连接参数 & 吞吐计算**：
   - 内置高速透传 / 低功耗传感 / 远距离 Coded S=8 / iOS 兼容 4 套场景预设，实时校验 Bluetooth Core Spec 合规性（如 `Supervision Timeout > (1 + Latency) × CI × 2`），输出单包空中耗时（µs）、射频占空比与理论最大应用吞吐率（`kbps` / `KB/s`）。
5. **FOTA 无线升级**：
   - 支持 **INGChips 标准 FOTA 协议**（4KB 页 CRC16-CCITT 校验头 + Commit 重启帧）与 **通用 GATT 分块 OTA**；
   - 可配置分块大小（`20–240 B`）、`Write NoRsp / Write Req`、包间节流，实时显示进度条、速率（`KB/s`）与 CRC16，支持随时中止。

---

## 3. 固件烧录与镜像工具

### 3.1 SWD 固件烧录器
**适用场景**：通过 DAPLink / CMSIS-DAP / J-Link 高速烧录 `.bin` / `.hex` / `.elf`。
- **多探针安全选择**：点击刷新扫描所有在线探针，存在多个探针时须明确选定目标探针，防误刷。
- **双轨引擎支持**：在「设置 → Debug 探针后端」选择 `probe-rs 混合兼容模式` 时，已内置或导入 `.pack` 的芯片（如 ING91800 / ING91600 / ING2000 / ING92600）优先走 **纯 Rust `.FLM` 原生烧录**，未适配芯片自动回退 PyOCD。
- **进阶功能**：
  - `.bin` 基址严格十六进制校验（如 `0x02004000`），避免把 8 位十六进制误解析为十进制；
  - **Watch & Auto-Flash**：勾选后监听固件文件修改时间，IDE 编译完自动触发烧录；
  - **整片擦除保护**：采用 5 秒二次点击确认机制防误触；
  - **Flash 回读**：支持指定起始地址与长度（如 `64KB` / `0x10000`）读出芯片 Flash 镜像。

### 3.2 多段固件合并器
**适用场景**：将 Bootloader、BLE Stack 与 Application 等多个 `.bin` / `.hex` 合并为单份产测烧录镜像。
- 支持添加多段 `.bin`（可自定义基址与 `±4K / ±64K` 微调）与 `.hex`（自动锁定内置绝对地址并识别稀疏空洞）；
- 合并前自动执行**精确区间重叠检测**并用可视化比例内存条展示地址分布，空洞区域按设定字节（默认 `0xFF`）填充，支持输出 `.bin` 或 `.hex`。

### 3.3 固件资源分析
**适用场景**：定位固件 Flash / SRAM 膨胀元凶，优化内存占用。
- **全纯 Rust 解析（0 Python）**：对 `.elf` / `.axf` 按真实 `SHF_ALLOC / SHF_WRITE / SHT_NOBITS` 段属性精确区分只读 Flash、读写 Data（双计 Flash+RAM）与 BSS（纯 RAM）；对链接 `.map` 文件亦优先走纯 Rust 解析。
- 支持「符号 Top 排行」与「段明细」双视图切换，并提供实时关键字过滤与占比进度条。

---

## 4. SWD 深度调试

### 4.1 SVD 外设寄存器检查器
![SVD 寄存器](screenshots/svd-inspector.png)

**适用场景**：查看与在线修改 MCU 外设寄存器位域（UART、GPIO、SPI、DMA、TIMER 等）。
- **零 Python 极速加载**：
  - 点击工具栏 **`一键加载内置 Pack`**（<5ms）即可载入内置 `INGChips` 全系列 4 款芯片的完整 SVD 外设定义；
  - 也可点击 **`导入 .svd/.pack`** 导入任意厂商的 ARM CMSIS-Pack（同时自动向原生烧录器注册包内 `.FLM` 算法）或独立 `.svd` 文件，多芯片 Pack 支持顶栏一键切换芯片型号。
- **硬件副作用保护**：严格遵守 SVD `access`、`readAction` 与 `modifiedWriteValues` 语义——批量「SWD 读取全部」会自动跳过 `write-only` 与 `readAction=clear`（如 UART DATA FIFO / 清中断标志寄存器），仅允许显式点击「单读（含副作用）」。
- **交互**：按 `Ctrl + F` 快速搜索外设/寄存器/位域；点击位域直接修改并暂存写入值，确认后下发 32-bit 写入。

### 4.2 RTOS 任务与栈水位追踪
**适用场景**：排查多任务卡死、优先级反转与栈溢出风险。
- 复用全局 ELF 自动识别 **FreeRTOS**（`pxCurrentTCB`、`pxReadyTasksLists` 等）与 **RT-Thread** 内核符号；
- 点击「SWD 在线读取任务 & 栈水位」通过探针遍历真实 TCB 链表并统计 `0xA5` / `'#'` 剩余栈高水位，低余量任务自动高亮预警。

### 4.3 LCD 帧缓冲镜面
**适用场景**：无外接屏或远程调试时，直接通过 SWD 读取目标 MCU 显存并实时渲染画面。
- 支持 `RGB565 (LE/BE)`、`ARGB8888 (LE)` 与 `Mono 1-bit`（支持水平线性与 SSD1306 页式纵向寻址）；
- 支持预设或自定义分辨率（如 `240x135`）、单次抓取/连续刷新（1/2/5 Hz）及原生分辨率 PNG 导出。

### 4.4 HardFault 崩溃诊断
**适用场景**：MCU 死机、跑飞或进入 `HardFault_Handler` 时一键定位崩溃根因与源码行号。
- 点击右上角 **`一键抓取并诊断`**，在同一把独占探针锁内读取 `R0–R12 / SP / LR / PC / xPSR / MSP / PSP` 与 SCB `CFSR / HFSR / BFAR / MMFAR`；
- 自动点亮命中的故障标志（如 `PRECISERR`、`BFARVALID`、`UNDEFINSTR`、`DIVBYZERO`、`FORCED`），并结合全局 ELF 执行 ARMv7-M / ARMv8-M 异常堆栈帧回溯，直接定位崩溃 `PC` / `LR` 对应的函数名与 `file:line`。

### 4.5 内存检视 & DWARF Live Watch
**适用场景**：查看/改写任意 SRAM/外设地址，或像专业 IDE 一样实时监控结构体成员变化。
- **16 字节对齐 Hex/ASCII 检视**：支持基址跳转、拍取快照 A 对比实时差异高亮、HEX/ASCII 字节流搜索以及 32-bit 在线写入。
- **DWARF Live Watch**：加载 `.elf` 后自动利用 `gimli` 展开全局结构体与数组成员，支持勾选加入监控表、合并块读高速轮询、在线原子改值，并与「实时波形」的 ELF 直采共享同一份变量列表。

### 4.6 MCU 性能剖析（PC 热点采样）
**适用场景**：定位 CPU 占用最高的热点函数与中断。
- 通过无侵入 SWD 连续采样 `DWT_PCSR` 程序计数器，并映射至全局 ELF 的完整函数地址区间统计热点占比；
- 支持一键导出 Markdown / CSV 报告。*(注：PC 采样反映采样分布概率，不等价于精确周期级函数耗时。)*

---

## 5. 自动化与效率工具

### 5.1 HIL 自动化测试编排器
**适用场景**：产线回归测试、版本发布前自动化冒烟验收。
- 内置常用步骤模板（计划校验、扫描探针、读取/校验内存、HardFault 断言、烧录、延时、串口断言、生成报告），支持新增、原地编辑、上下调序、禁用跳过与 Fail-Fast 开关；
- 支持标准 `.hiltest.yaml` / `.json` 导入导出，报告如实区分 `Pass / Fail / Skipped`，绝不将未执行或缺失输入的断言计为通过。

### 5.2 进制转换与实时校验计算器
**适用场景**：寄存器位域拼装、字节序换算、通信报文校验码计算。
- 支持 32-bit / 64-bit 切换，输入任意 `0xHEX` / 十进制 / `0bBIN` / 有符号整数或 **IEEE-754 浮点数反查机器码**；
- 提供可视化 **32/64 位可点击翻转矩阵**、`<< 1` / `>> 1` / `NOT` / `Swap Endian` 快捷运算，以及原生 Rust 实时校验计算器（`SUM8` / `XOR8` / `CRC16-Modbus` / `CRC32`）。

### 5.3 AI Copilot 与外部 AI Agent MCP 协同
![全功能快捷导航](screenshots/quick-nav.png)

- **桌面内置双模 AI Copilot**：
  - 未配 API Key 时，直接作为 **原生 MCP JSON-RPC 调试台** 使用，可点选工具并传入 JSON 参数立即调试硬件；
  - 点击右上角 **`API 设置`** 填入 OpenAI / DeepSeek / 本地 Ollama 接口后激活智能诊断：只读取证自动执行，任何写内存/烧录/复位/改串口动作均强制进入 **人工确认审批栏**，绝不私自改动硬件。
  - 点击 **`复制 MCP 配置`** 可一键复制指向本机 `bin/hil-native.exe` 的标准 JSON 配置。
- **外部 AI Coding Agent 接入（纯 Rust 9 合 1 Compact MCP）**：
  - 入口：`bin/hil-native --mode stdio-mcp`（常驻内存仅 **~11.7 MB**，日常 0 Python 子进程，仅回退 PyOCD 时按需拉起且空闲 60s 自动退出）；
  - 暴露 **9 个 Compact 工具**（`hil_diagnose`、`hil_probe`、`hil_serial` 含 `ble_dtm`、`hil_flash` 含 `list_targets` 与双轨 `.FLM`、`hil_svd`、`hil_analyze` 含精细资源过滤、`hil_stream`、`hil_test`、`hil_ble` 含离线协议解码与蓝牙 Central/GATT 协同）、**6 个零副作用 Resources**（`hil://status`、`hil://probes`、`hil://packs`、`hil://ui/state`、`hil://serial/ports`、`hil://capabilities`）与 **5 个内置 Prompts**；
  - 完整接入方式与 AI 调用配方见 [`mcp/README.md`](../mcp/README.md) 与 [`skills/embedded-hil-debugger/SKILL.md`](../skills/embedded-hil-debugger/SKILL.md)。

---

## 6. 常见问题排查（FAQ）

1. **AI Agent 调用串口返回 `resource_busy` 怎么办？**
   - 检查桌面端串口顶栏状态：若为「独占锁定」，点一下切回 **`MCP 共享`** 即可实现桌面端与 AI 共收共发，无需关闭桌面串口。
2. **多只 DAPLink / J-Link 同时插在电脑上，怎么防误刷？**
   - 桌面端在「SWD 烧录」页面先刷新并手动选定目标探针；MCP 侧先读 `hil://probes` 获取列表，并在写/烧录/复位调用中显式传入 `probe_id`。
3. **芯片进入深度睡眠（WFI / Standby）导致 SWD 连不上？**
   - 勾选复位挂起（或 MCP 调用 `hil_probe(action="reset", halt=true)`），在硬件 nRESET 拉低期间建立 SWD 连接。
4. **纯 Rust `.FLM` 烧录遇到特定板卡不兼容怎么办？**
   - 双轨并行设计支持随时切换回退：桌面端在「设置 → Debug 探针后端」一键切回 **`PyOCD (常驻 Session)`**；MCP 侧在 `hil_flash` 中传 `backend="pyocd"` 即可无缝对比验证。
5. **Windows 应用内更新下载 GitHub 慢或超时？**
   - 打开「设置 → 软件更新」，填入自建或可信的 HTTPS GitHub 加速镜像前缀（需 `https://` 开头），应用下载后仍会强制校验发布清单中的 SHA-256 哈希，确保安装包完整安全。
