# v1.3.12 前端多语言标准化、MCP 串口硬件协同桥与 Windows 构建修复

## 前端国际化规范化与全界面提取
- 将语言包拆分为标准化 `src/locales/{zh,zh-TW,en}.json` 资源字典，重构 `src/utils/i18n.ts` 支持 `AVAILABLE_LOCALES`、`LOCALE_DISPLAY_ORDER` 元数据注册、自动系统语言探测以及 `en -> zh -> fallback` 回退链。
- 全局设置语言选择器由配置列表动态驱动，主题字体预设标签接入翻译键，`scripts/sync_i18n_tw.py` 与 `scripts/check_i18n.mjs` 升级为按 JSON 校验并在构建阶段强制检查 `.vue` 组件零硬编码中文文本。
- 完成全部 Vue 功能模块与 HIL 编排器界面文案提取，支持运行时动态切换语言。

## MCP 桌面硬件桥协同共享与串口在线控制
- 默认开启桌面串口硬件桥协同模式（`control_mode: "shared"`）：UI 持有串口期间，MCP Agent 可共收共发（支持 `include_tx=true` 查看双向事件）、以 `access_mode="control"/"shared"` 安全挂载或代开会话、实时发送数据、控制 `DTR`/`RTS` 引脚、触发 DAPLink 复位以及分离会话而不中断 UI 连接。
- 新增 `set_serial_lines` 与 `reconfigure_serial` 工具（覆盖 `hil-native`、`daemon_entry.py` 与 `mcp-tools.json`），支持不断开会话在线修改波特率、数据位、停止位与校验位，并将 MCP 的发送字节、`DTR`/`RTS` 状态和波特率变更实时同步回串口终端界面；完善严格十六进制解析对 `0x`/`0X` 前缀的处理。
- 在串口终端工具栏新增一键切换 **MCP 协同 / MCP 只读** 保护开关，只读锁定模式下精确拦截写与引脚控制并返回结构化 `resource_busy`（`isError: true`），同时保持日志与快照只读共享。

## Skills、MCP 工具目录与 Windows 测试兼容修复
- 更新 `skills/embedded-hil-debugger/SKILL.md` 及 `.agents/skills/embedded-hil-debugger/SKILL.md` 镜像，补齐共享桥接规程、串口控制示例以及全部 54 个 MCP 工具索引。
- 新增 `scripts/check_skills.py` 自动核对 Skill 文档与 `mcp-tools.json` 工具清单一致性；更新 `scripts/deploy_mcp_to_agents.py` 支持 Linux 平台二进制发现与注册。
- 为 Windows MSVC 单元测试链接阶段嵌入 `Microsoft.Windows.Common-Controls` v6 清单（`src-tauri/windows-test-manifest.xml`），解决 `cargo test` 链接 Tauri 符号时触发 `STATUS_ENTRYPOINT_NOT_FOUND` 的问题。
