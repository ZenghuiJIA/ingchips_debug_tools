# AI-HIL 工程约束

本项目为原生 **Rust GPUI** 嵌入式调试与 HIL 上位机，4-crate 工作区位于 `src-tauri/`：
- `hil-debug-core`：通用协议、校验与调试基础库
- `hil-runtime`：原生串口/TCP/UDP/RTT、CMSIS-Pack `.FLM` 烧录、纯 Rust 9 合 1 Compact MCP（`hil-native`）
- `hil-desktop-core`：桌面会话、多源波形、SWD/ELF Live Watch、Windows 更新器与可选 PyOCD 兼容回退
- `ai-hil-debugger-gpui`：GPUI 原生界面与交互视图

## 核心红线
1. **硬件安全**：多探针场景禁止默认选第一只执行写入、烧录或复位；内存/寄存器写入前必须校验地址、位宽、对齐与溢出；SVD 必须严格遵守 `WO`/`readAction`/`modifiedWriteValues`，读清零或混合权限寄存器不得按普通读改写批量读取。
2. **数据真实性**：严格区分“单元测试通过”“离线算法验证通过”与“真实目标板上板验收”；仿真/演示数据必须显式标注 `[SIM]` 且禁止混入真实硬件测试通过率或报告。
3. **跨层契约一致**：修改调用链时同步核对 GPUI 视图 → `hil-desktop-core` → `hil-runtime` / MCP (`hil-native`) → PyOCD 回退（如有）的参数单位、进制、错误结构与返回语义。
4. **线程与并发安全**：禁止在 GPUI 主线程执行阻塞 I/O 或同步硬件操作；Windows 上 `rfd` 文件对话框必须通过专用 STA 线程（`file_dialog.rs`）调用；禁止按进程名全局强杀进程，后台子进程通过 Job Object / 句柄生命周期回收。
5. **布局与性能纪律**：GPUI 横向拉伸容器显式使用 `div().flex().flex_row()`（避免 `h_flex()` 默认 `items_center()` 导致子面板塌陷）；MCP 日常工具保持纯 Rust 低内存（无活跃烧录/PyOCD 时 Python Worker 60s 自动退出）。
6. **最小改动原则**：修改前检查 `git status`，保留无关未提交改动；不随意全仓格式化、降级依赖或把局部修复扩大为重写。

## 标准验证命令
```powershell
# 1. Rust 全工作区单元测试（hil-debug-core 含环境隔离测试需单线程）
cargo test --manifest-path src-tauri/Cargo.toml --workspace --lib --exclude hil-debug-core
cargo test --manifest-path src-tauri/Cargo.toml -p hil-debug-core --lib -- --test-threads=1

# 2. 全二进制编译检查（零告警）
cargo check --manifest-path src-tauri/Cargo.toml --workspace --bins

# 3. Skill 与 Python 兼容层回归（修改 daemon / MCP / skills 时）
python scripts/check_skills.py
python scripts/test_daemon_logic.py
```

## 交付要求
- 交付二进制更新时，须区分“源码变更 / target release / 便携 Release 目录 / 当前运行进程”，不要在旧进程锁死 EXE 时宣称已生效。
- 涉及版本升级时同步更新 `src-tauri/Cargo.toml` 及各 crate 版本与发布说明；仅修改文档不升版。
