# Release Notes: v1.5.2 (Native GPUI Edition)

## AI-HIL Debugger v1.5.2 正式发布说明

`v1.5.2` 为 **Windows 平台** 带来了完整的 Release 自动检测、流式下载、SHA-256 完整性校验与一键升级能力，同时在编译期将自动更新逻辑与依赖从 **Linux 平台** 彻底剥离，保持 Linux 通过 `.deb` / `AppImage` / 发行版包管理器独立分发的纯粹性。

---

### 1. Windows 专属原生自动更新引擎（NSIS / MSI / 便携版全覆盖）
- **自动识别三种 Windows 分发形态**：
  - **NSIS 安装版（`*-setup.exe`）**：自动识别安装目录中的 `uninstall.exe`，校验后通过 `ShellExecuteW` 拉起精简交互式安装向导（原生适配 Per-User 与需 UAC 的 All-Users 目录）。
  - **MSI 安装版（`*.msi`）**：通过注册表 `WindowsInstaller` 与安装路径识别，校验后通过 `msiexec /i <msi> /passive` 无缝覆盖升级。
  - **便携版 ZIP（`AI-HIL-Debugger-GPUI-v*-windows-x64.zip`）**：Rust 原生解压并内置 Zip-Slip 路径穿越防护，启动独立隐藏更新脚本等待主进程退出 → `robocopy` 原子更新程序与 `bin/skills/mcp`（完整保留 `%APPDATA%` 用户配置）→ 自动重启 `AI-HIL-Debugger.exe` 并清理临时缓存。
- **原生 WinHTTP 流式下载与强制 SHA-256 校验**：
  - 使用 Windows 原生 WinHTTP（`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`），自动遵循 Windows 系统代理，无需手动配置 `HTTPS_PROXY` 环境变量；强制禁止 `HTTPS -> HTTP` 降级重定向。
  - 实时上报下载进度、速率与已下载体积，支持随时取消下载与本地已校验缓存复用；安装前强制校验 64 位 SHA-256，校验不通过自动清理损坏文件。
  - 支持在「设置 → 版本与自动更新」中配置可选的 `https://` GitHub 下载镜像前缀（默认留空直连 GitHub）。
- **免限流更新清单与安全退场**：
  - Windows 发版流水线新增 `latest-windows.json` 更新清单及 `*-setup.exe.sha256` / `*.msi.sha256` 伴生校验文件，直链拉取不受 GitHub REST API 60 次/小时限流影响（兼容降级旧版本 Release）。
  - 支持启动延迟 4 秒后台静默检查（`silent_update_check`）、顶栏更新状态徽标（`↑ vX.Y.Z` / 下载百分比 / `安装`）与「跳过此版本」。
  - 执行安装前自动检测活动串口/SWD 会话并提示，调用 `backend.shutdown()` 落盘配置并释放串口、探针与 sidecar 子进程，避免文件占用导致升级失败。

### 2. Linux 平台严格编译隔离
- 全部自动更新模块、网络下载依赖（`windows-sys` / `sha2` / `zip`）与 UI 控件均通过 `#[cfg(target_os = "windows")]` 严格隔离。
- Linux 版本移除应用内版本检查与自更新逻辑，仅保留「关于」版本号与发布页外链，完全交由 `.deb` / `AppImage` / 系统包管理器管理升级。
