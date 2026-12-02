# v1.3.10 串口高并发防卡顿、ANSI 颜色与交互体验升级

## 高吞吐数据流与大报文发送防卡顿

- **Rust 并发与背压优化**：`SerialManager::write_core` 与 `NetworkManager::write_data` 在获取克隆句柄后立即释放会话集合与状态互斥锁，再执行底层阻塞写 I/O，避免慢速或大报文发送期间冻结端口关闭、状态查询与捕获轮询；`SerialSession::write` 改为 4 KiB 分块可中断写入，关闭串口可即时中止超长发送。
- **IPC 合并限流与捕获索引化**：为原生串口 `open` 路径接入 `RxEventBatcher` 事件合并与 `UiBackpressureLimiter`，将高频碎包合并为稳定低频事件并同步强化 RTT/TCP/UDP UI 通道背压；`Capture::read` 改为按序号直接偏移，避免大环形队列线性扫描。
- **前端线性批处理与解耦持久化**：新增 `appendBoundedLogBatch`（复杂度由 $O(K \cdot N)$ 降至 $O(K + N)$）与无正则查表 HEX 解码 `hexToBytes`/`formatHexBytes`；修复 `SerialTerminal` 字节计数变化误触发同步 `localStorage` 刷盘问题；为 `guardedSend` 补充 32 KiB 分片发送并限制历史持久化单条长度；重做 `H4Decoder` 为线性游标与容量封顶 `Uint8Array`，消除后台标签页栈溢出与内存累积风险；优化 `WaveformPlotter` 多帧 JustFloat 连续解帧与批量点注入。

## 串口日志视图与发送体验升级

- **划选复制去除星号与右键复制修复**：书签星标改为无文本节点 SVG 图标并设置 `select-none`，划选复制不再带入 `☆`/`★`；统一剪贴板写入并补充 `execCommand` 回退与 Toast 提示，修复 Log 流与 VT100 模式下的右键「复制全部日志」「复制选中内容」「复制当前筛选日志」与「导出日志文件」。
- **重连保留历史与可选清屏**：关闭并重新打开串口默认保留原有收发日志与书签，工具栏新增可持久化复选框「重连清屏」（Log 流与 VT100 均生效），并为跨会话 RX 增加 `sessionId` 边界隔离。
- **Log 流 ANSI 彩色支持**：内置 ANSI SGR 解析器，支持标准 16 色、256 色、24 位真彩色、粗体/斜体/下划线/反显及跨包颜色延续，并自动剥离非 SGR 控制转义，同时支持去转义后的搜索过滤、高亮与纯文本复制导出。
- **双模式发送指令栏**：新增持久化发送模式切换——**Shell 模式**（回车即发、自动清空并保持输入焦点、支持 `↑`/`↓` 切换发送历史及空回车唤醒提示符）与 **保留输入**（发送后保留原文本/HEX 便于连续重复下发或微调重发）。
