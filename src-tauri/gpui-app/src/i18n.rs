#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    ZhCn,
    ZhTw,
    En,
}

impl Locale {
    pub fn label(self) -> &'static str {
        match self {
            Self::ZhCn => "简体",
            Self::ZhTw => "繁體",
            Self::En => "EN",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
            Self::En => "English",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::ZhCn => Self::ZhTw,
            Self::ZhTw => Self::En,
            Self::En => Self::ZhCn,
        }
    }

    pub fn as_id(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::En => "en",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "zh-TW" => Self::ZhTw,
            "en" => Self::En,
            _ => Self::ZhCn,
        }
    }
}

pub fn tr(locale: Locale, key: &'static str) -> &'static str {
    match (locale, key) {
        // Brand & Header
        (Locale::ZhCn, "app_title") => "AI-HIL Debugger",
        (Locale::ZhTw, "app_title") => "AI-HIL Debugger",
        (Locale::En, "app_title") => "AI-HIL Debugger",

        (Locale::ZhCn, "waiting_hardware") => "等待硬件设备连接...",
        (Locale::ZhTw, "waiting_hardware") => "等待硬體裝置連線...",
        (Locale::En, "waiting_hardware") => "Waiting for hardware...",

        (Locale::ZhCn, "hardware_online") => "硬件在线",
        (Locale::ZhTw, "hardware_online") => "硬體在線",
        (Locale::En, "hardware_online") => "Hardware Online",

        (Locale::ZhCn, "pin_notice") => "DAPLink 专属硬件时序安全隔离 · 单会话独占锁",
        (Locale::ZhTw, "pin_notice") => "DAPLink 專屬硬體時序安全隔離 · 單工作階段獨佔鎖",
        (Locale::En, "pin_notice") => "DAPLink Hardware Reset Isolation · Single-Session Lock",

        (Locale::ZhCn, "footer_truth") => "基于真实硬件现场 · 原生 GPU 零 WebView2 渲染",
        (Locale::ZhTw, "footer_truth") => "基於真實硬體現場 · 原生 GPU 零 WebView2 渲染",
        (Locale::En, "footer_truth") => "Real Hardware Truth · Native GPU Zero-WebView2",

        (Locale::ZhCn, "quick_nav") => "全部模块",
        (Locale::ZhTw, "quick_nav") => "全部模組",
        (Locale::En, "quick_nav") => "All Modules",

        (Locale::ZhCn, "settings") => "设置",
        (Locale::ZhTw, "settings") => "設定",
        (Locale::En, "settings") => "Settings",

        // Categories
        (Locale::ZhCn, "cat_comm") => "通信与协议分析",
        (Locale::ZhTw, "cat_comm") => "通訊與協定分析",
        (Locale::En, "cat_comm") => "Communication & Protocol",

        (Locale::ZhCn, "cat_firmware") => "固件烧录与镜像",
        (Locale::ZhTw, "cat_firmware") => "韌體燒錄與映像",
        (Locale::En, "cat_firmware") => "Firmware & Flashing",

        (Locale::ZhCn, "cat_swd") => "SWD 深度调试",
        (Locale::ZhTw, "cat_swd") => "SWD 深度除錯",
        (Locale::En, "cat_swd") => "SWD Hardware Debug",

        (Locale::ZhCn, "cat_tool") => "自动化与效率工具",
        (Locale::ZhTw, "cat_tool") => "自動化與效率工具",
        (Locale::En, "cat_tool") => "Automation & Utilities",

        // 15 Tabs
        (Locale::ZhCn, "tab_terminal") => "串口终端",
        (Locale::ZhTw, "tab_terminal") => "序列埠終端",
        (Locale::En, "tab_terminal") => "Serial Terminal",

        (Locale::ZhCn, "tab_plotter") => "实时波形",
        (Locale::ZhTw, "tab_plotter") => "即時波形",
        (Locale::En, "tab_plotter") => "Waveform Plotter",

        (Locale::ZhCn, "tab_ble_rf") => "BLE RF / HCI",
        (Locale::ZhTw, "tab_ble_rf") => "BLE RF / HCI",
        (Locale::En, "tab_ble_rf") => "BLE RF / HCI",

        (Locale::ZhCn, "tab_flasher") => "SWD 烧录",
        (Locale::ZhTw, "tab_flasher") => "SWD 燒錄",
        (Locale::En, "tab_flasher") => "SWD Flasher",

        (Locale::ZhCn, "tab_merger") => "固件合并",
        (Locale::ZhTw, "tab_merger") => "韌體合併",
        (Locale::En, "tab_merger") => "Firmware Merger",

        (Locale::ZhCn, "tab_analyzer") => "资源分析",
        (Locale::ZhTw, "tab_analyzer") => "資源分析",
        (Locale::En, "tab_analyzer") => "Resource Analyzer",

        (Locale::ZhCn, "tab_svd") => "SVD 寄存器",
        (Locale::ZhTw, "tab_svd") => "SVD 暫存器",
        (Locale::En, "tab_svd") => "SVD Registers",

        (Locale::ZhCn, "tab_rtos") => "RTOS 追踪",
        (Locale::ZhTw, "tab_rtos") => "RTOS 追蹤",
        (Locale::En, "tab_rtos") => "RTOS Tracer",

        (Locale::ZhCn, "tab_lcd") => "LCD 镜像",
        (Locale::ZhTw, "tab_lcd") => "LCD 鏡像",
        (Locale::En, "tab_lcd") => "LCD Mirror",

        (Locale::ZhCn, "tab_hardfault") => "HardFault 诊断",
        (Locale::ZhTw, "tab_hardfault") => "HardFault 診斷",
        (Locale::En, "tab_hardfault") => "HardFault",

        (Locale::ZhCn, "tab_memory") => "内存检视",
        (Locale::ZhTw, "tab_memory") => "記憶體檢視",
        (Locale::En, "tab_memory") => "Memory Inspector",

        (Locale::ZhCn, "tab_profiler") => "MCU 剖析",
        (Locale::ZhTw, "tab_profiler") => "MCU 剖析",
        (Locale::En, "tab_profiler") => "MCU Profiler",

        (Locale::ZhCn, "tab_sequencer") => "HIL 自动化",
        (Locale::ZhTw, "tab_sequencer") => "HIL 自動化",
        (Locale::En, "tab_sequencer") => "HIL Sequencer",

        (Locale::ZhCn, "tab_calculator") => "进制/校验",
        (Locale::ZhTw, "tab_calculator") => "進制/校驗",
        (Locale::En, "tab_calculator") => "Radix & CRC",

        (Locale::ZhCn, "tab_ai") => "AI Copilot",
        (Locale::ZhTw, "tab_ai") => "AI Copilot",
        (Locale::En, "tab_ai") => "AI Copilot",

        // 15 Tab Descriptions (for Ctrl+K Quick Nav cards)
        (_, "desc_terminal") => "高波特率多会话串口终端、DTR/RTS 硬件复位、命令组与 Modbus 抽屉",
        (_, "desc_plotter") => "GPU 60FPS 多通道实时示波器、50Hz 仿真信号与实时 DSP/FFT 频谱",
        (_, "desc_ble_rf") => "BLE 射频 DTM 定频发射/接收测试与 HCI 命令交互控制台",
        (_, "desc_flasher") => "PyOCD / DAPLink / J-Link SWD 一键固件烧录与 Reset & Halt 控制",
        (_, "desc_merger") => "多段 BIN / HEX 按物理基址合并、空洞 0xFF 填充与镜像预览",
        (_, "desc_analyzer") => "ELF / AXF / MAP 静态 Flash & SRAM 占用分析与符号排行",
        (_, "desc_svd") => "CMSIS-Pack / SVD 外设寄存器树状浏览、位域解析与实时读写",
        (_, "desc_rtos") => "FreeRTOS / Zephyr 任务状态、优先级与栈高水位线监控",
        (_, "desc_lcd") => "SWD 读取目标 MCU 显存并实时镜像渲染 RGB565 / ARGB8888 画面",
        (_, "desc_hardfault") => "一键抓取 Cortex-M 核心寄存器与 CFSR/HFSR/BFAR 崩溃溯源诊断",
        (_, "desc_memory") => "16 字节对齐 Hex/ASCII 内存检视、Dump 导出与快照差异对比",
        (_, "desc_profiler") => "无侵入 SWD PC 采样热点函数占比分析与性能瓶颈定位",
        (_, "desc_sequencer") => "YAML/JSON 自动化 HIL 测试计划校验、步进执行与报告生成",
        (_, "desc_calculator") => "32 位寄存器位翻转矩阵、HEX/DEC/OCT/Float32 与 CRC/SUM 校验",
        (_, "desc_ai") => "原生 MCP stdio JSON-RPC 2.0 硬件工具集与 AI Agent 协同调试",

        // Common actions
        (Locale::ZhCn, "connect") => "打开串口",
        (Locale::ZhTw, "connect") => "開啟序列埠",
        (Locale::En, "connect") => "Connect",

        (Locale::ZhCn, "disconnect") => "断开串口",
        (Locale::ZhTw, "disconnect") => "中斷連線",
        (Locale::En, "disconnect") => "Disconnect",

        (Locale::ZhCn, "refresh") => "刷新",
        (Locale::ZhTw, "refresh") => "重新整理",
        (Locale::En, "refresh") => "Refresh",

        (Locale::ZhCn, "send") => "发送",
        (Locale::ZhTw, "send") => "傳送",
        (Locale::En, "send") => "Send",

        (Locale::ZhCn, "clear") => "清空",
        (Locale::ZhTw, "clear") => "清除",
        (Locale::En, "clear") => "Clear",

        (Locale::ZhCn, "close") => "完成",
        (Locale::ZhTw, "close") => "完成",
        (Locale::En, "close") => "Done",

        _ => key,
    }
}
