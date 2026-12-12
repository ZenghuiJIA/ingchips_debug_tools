# Release Notes: v1.4.0 (Native GPUI Edition)

详见根目录 [RELEASE_NOTES.md](../RELEASE_NOTES.md)。
- 架构：纯 Rust GPUI + gpui-component 原生 GPU 渲染（零 WebView2 / 零 Tauri / 净删 44,988 行旧前端代码）
- 串口：多标签拖拽分屏 + TCP/UDP/RTT + 1200–8M 及自定义波特率下拉框 + VOFA+ 控件发指令 + 自定义二进制协议 + ANSI 彩色 + Linux 交互式 TTY + 内置 `VCOM0 ↔ VCOM1` 虚拟串口 + TXT/CSV/BIN 导出与点击复制
- 波形：20Hz–无限制可调刷新率 + Min-Max 峰值保留降采样 + Radix-2 FFT + JustFloat 二进制流 + CSV/JSON/FFT 导出与 KPI 复制
- Debug：PyOCD 常驻 Session 池 + 原生 Rust `probe-rs` 混合兼容模式（15s 空闲自动释放）
- MCP：8 合 1 AI 友好 Compact 模式（省 ~69% Token）+ `hil_diagnose` / `batch_read_mem` / `send_and_expect` + Token 防爆仓与错误自引导
- 打包：Windows（便携 ZIP + NSIS 双用户模式安装器 + WiX MSI）& Linux（tar.gz + DEB + AppImage）
