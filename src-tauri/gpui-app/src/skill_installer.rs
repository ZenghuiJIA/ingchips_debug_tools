use serde_json::{json, Map, Value};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SKILL_SLUG: &str = "embedded-hil-debugger";
pub const EMBEDDED_SKILL_MD: &str =
    include_str!("../../../skills/embedded-hil-debugger/SKILL.md");

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillInstallReport {
    pub skill_paths: Vec<PathBuf>,
    pub mcp_config_paths: Vec<PathBuf>,
    pub backup_paths: Vec<PathBuf>,
    pub detected_daemon_exe: Option<PathBuf>,
    pub used_embedded_fallback: bool,
    pub warnings: Vec<String>,
}

impl SkillInstallReport {
    pub fn summary_line(&self) -> String {
        if self.mcp_config_paths.is_empty() {
            format!(
                "已部署 {} 个 AI Skills 目录（未检测到本地 hil-native/daemon，仅安装 SKILL.md）",
                self.skill_paths.len()
            )
        } else {
            format!(
                "已一键部署 {} 个 AI Skills 目录 + {} 个 MCP 客户端配置",
                self.skill_paths.len(),
                self.mcp_config_paths.len()
            )
        }
    }

    pub fn detailed_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("[OK] {}\n", self.summary_line()));
        out.push_str(&format!(
            "Skill Source: {}\n",
            if self.used_embedded_fallback {
                "built-in embedded SKILL.md"
            } else {
                "packaged skills/embedded-hil-debugger/SKILL.md"
            }
        ));
        if let Some(ref exe) = self.detected_daemon_exe {
            out.push_str(&format!("MCP Binary  : {}\n", exe.display()));
        }
        for p in &self.skill_paths {
            out.push_str(&format!("  + [Skill] {}\n", p.display()));
        }
        for p in &self.mcp_config_paths {
            out.push_str(&format!("  + [MCP]   {}\n", p.display()));
        }
        for b in &self.backup_paths {
            out.push_str(&format!("  ~ [Backup] {}\n", b.display()));
        }
        for w in &self.warnings {
            out.push_str(&format!("  ! [Warn]  {}\n", w));
        }
        out
    }
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn atomic_write_str(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 `{}` 失败: {}", parent.display(), e))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    let mut file = fs::File::create(&tmp)
        .map_err(|e| format!("创建临时文件 `{}` 失败: {}", tmp.display(), e))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("写入 `{}` 失败: {}", tmp.display(), e))?;
    let _ = file.sync_all();
    drop(file);

    fs::rename(&tmp, path)
        .or_else(|_| {
            let res = fs::copy(&tmp, path).map(|_| ());
            let _ = fs::remove_file(&tmp);
            res
        })
        .map_err(|e| format!("替换目标文件 `{}` 失败: {}", path.display(), e))
}

/// Resolve canonical `SKILL.md`: prefer `<exe_dir>/skills/embedded-hil-debugger/SKILL.md`
/// when present and non-empty, seamlessly falling back to compile-time `EMBEDDED_SKILL_MD`.
pub fn resolve_skill_markdown(exe_dir: Option<&Path>) -> (String, bool) {
    if let Some(dir) = exe_dir {
        let candidates = [
            dir.join("skills").join(SKILL_SLUG).join("SKILL.md"),
            dir.join("..")
                .join("lib")
                .join("ai-hil-debugger-gpui")
                .join("skills")
                .join(SKILL_SLUG)
                .join("SKILL.md"),
            dir.join("..")
                .join("share")
                .join("ai-hil-debugger-gpui")
                .join("skills")
                .join(SKILL_SLUG)
                .join("SKILL.md"),
        ];
        for cand in candidates {
            if let Ok(raw) = fs::read_to_string(&cand) {
                if !raw.trim().is_empty() && raw.contains(SKILL_SLUG) {
                    return (raw, false);
                }
            }
        }
    }
    (EMBEDDED_SKILL_MD.to_string(), true)
}

/// Auto-detect the companion MCP stdio executable (`hil-native` preferred, `hil-daemon` fallback)
/// relative to the running installation directory.
pub fn detect_mcp_daemon_exe(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let owned_dir = exe_dir
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        })?;

    let names: &[&str] = if cfg!(target_os = "windows") {
        &[
            "hil-native.exe",
            "hil-daemon-x86_64-pc-windows-msvc.exe",
            "hil-daemon.exe",
        ]
    } else {
        &[
            "hil-native",
            "hil-daemon-x86_64-unknown-linux-gnu",
            "hil-daemon",
        ]
    };

    let search_dirs = [
        owned_dir.join("bin"),
        owned_dir.clone(),
        owned_dir.join("..").join("lib").join("ai-hil-debugger-gpui"),
        owned_dir.join("..").join("binaries"),
    ];

    for d in &search_dirs {
        for name in names {
            let candidate = d.join(name);
            if candidate.is_file() {
                let resolved = fs::canonicalize(&candidate).unwrap_or(candidate);
                return Some(strip_windows_verbatim_prefix(resolved));
            }
        }
    }
    None
}

/// Idempotently merge `mcpServers.embedded-hil-debugger` into an existing or new JSON config file.
/// Creates a `<file>.bak` backup whenever modifying a pre-existing file whose content changes,
/// and never overwrites unrelated user settings or other MCP servers.
fn merge_mcp_server_into_json(
    config_path: &Path,
    command_str: &str,
    report: &mut SkillInstallReport,
) -> Result<(), String> {
    let desired_entry = json!({
        "command": command_str,
        "args": ["--mode", "stdio-mcp"]
    });

    let existed = config_path.is_file();
    let mut root_obj: Map<String, Value> = if existed {
        let raw = fs::read_to_string(config_path)
            .map_err(|e| format!("读取 `{}` 失败: {}", config_path.display(), e))?;
        if raw.trim().is_empty() {
            Map::new()
        } else {
            match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(map)) => map,
                Ok(_) => {
                    report.warnings.push(format!(
                        "跳过 `{}`：根节点不是 JSON Object，已保留原文件未修改",
                        config_path.display()
                    ));
                    return Ok(());
                }
                Err(e) => {
                    report.warnings.push(format!(
                        "跳过 `{}`：原文件 JSON 语法异常 ({})，已保留原文件未修改",
                        config_path.display(),
                        e
                    ));
                    return Ok(());
                }
            }
        }
    } else {
        Map::new()
    };

    let already_up_to_date = root_obj
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get(SKILL_SLUG))
        .map(|existing| existing == &desired_entry)
        .unwrap_or(false);

    if existed && already_up_to_date {
        report.mcp_config_paths.push(config_path.to_path_buf());
        return Ok(());
    }

    if !matches!(root_obj.get("mcpServers"), Some(Value::Object(_))) {
        root_obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }
    if let Some(Value::Object(servers)) = root_obj.get_mut("mcpServers") {
        servers.insert(SKILL_SLUG.to_string(), desired_entry);
    }

    if existed {
        let bak_name = match config_path.file_name().and_then(|s| s.to_str()) {
            Some(fname) => format!("{}.bak", fname),
            None => "mcp.json.bak".to_string(),
        };
        let bak_path = config_path.with_file_name(bak_name);
        fs::copy(config_path, &bak_path).map_err(|e| {
            format!(
                "备份原有配置 `{}` -> `{}` 失败: {}",
                config_path.display(),
                bak_path.display(),
                e
            )
        })?;
        report.backup_paths.push(bak_path);
    }

    let serialized =
        serde_json::to_string_pretty(&Value::Object(root_obj)).map_err(|e| e.to_string())?;
    atomic_write_str(config_path, &(serialized + "\n"))?;
    report.mcp_config_paths.push(config_path.to_path_buf());
    Ok(())
}

/// Install `embedded-hil-debugger/SKILL.md` across all mainstream AI coding agents under `home_dir`,
/// and idempotently register `mcpServers.embedded-hil-debugger` when `daemon_exe` is provided.
pub fn install_global_skills_and_mcp(
    home_dir: &Path,
    appdata_dir: Option<&Path>,
    daemon_exe: Option<&Path>,
) -> Result<SkillInstallReport, String> {
    install_global_skills_and_mcp_with_exe_dir(home_dir, appdata_dir, daemon_exe, None)
}

pub fn install_global_skills_and_mcp_with_exe_dir(
    home_dir: &Path,
    appdata_dir: Option<&Path>,
    daemon_exe: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Result<SkillInstallReport, String> {
    let (skill_md, used_embedded) = resolve_skill_markdown(exe_dir);
    let mut report = SkillInstallReport {
        detected_daemon_exe: daemon_exe.map(Path::to_path_buf),
        used_embedded_fallback: used_embedded,
        ..Default::default()
    };

    let skill_targets = [
        // 1. Antigravity / Universal `.agents` standard
        home_dir
            .join(".agents")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md"),
        // 2. Claude Code
        home_dir
            .join(".claude")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md"),
        // 3. OpenAI Codex CLI
        home_dir
            .join(".codex")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md"),
        // 4. Cursor
        home_dir
            .join(".cursor")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md"),
        // 5. Gemini CLI / AGY
        home_dir
            .join(".gemini")
            .join("config")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md"),
    ];

    for target in &skill_targets {
        atomic_write_str(target, &skill_md)?;
        report.skill_paths.push(target.clone());
    }

    if let Some(exe) = daemon_exe {
        let cmd_str = exe.to_string_lossy().to_string();

        // Standard global MCP client configs under <HOME>
        let always_mcp_targets = [
            home_dir.join(".claude.json"),
            home_dir.join(".cursor").join("mcp.json"),
            home_dir.join(".gemini").join("settings.json"),
        ];
        for cfg_path in &always_mcp_targets {
            merge_mcp_server_into_json(cfg_path, &cmd_str, &mut report)?;
        }

        // Windsurf: update if `~/.codeium` or `~/.codeium/windsurf` exists
        let windsurf_cfg = home_dir
            .join(".codeium")
            .join("windsurf")
            .join("mcp_config.json");
        if windsurf_cfg.is_file()
            || home_dir.join(".codeium").is_dir()
        {
            merge_mcp_server_into_json(&windsurf_cfg, &cmd_str, &mut report)?;
        }

        // Claude Desktop (`%APPDATA%/Claude/claude_desktop_config.json`)
        if let Some(appdata) = appdata_dir {
            let claude_desktop_dir = appdata.join("Claude");
            let claude_desktop_cfg = claude_desktop_dir.join("claude_desktop_config.json");
            if claude_desktop_cfg.is_file() || claude_desktop_dir.is_dir() {
                merge_mcp_server_into_json(&claude_desktop_cfg, &cmd_str, &mut report)?;
            }
        }
    }

    Ok(report)
}

/// Deploy `.agents/skills/embedded-hil-debugger/SKILL.md` and `.mcp.json` into a specific
/// customer firmware workspace/repository directory.
pub fn install_workspace_skills(
    project_dir: &Path,
    daemon_exe: Option<&Path>,
) -> Result<SkillInstallReport, String> {
    install_workspace_skills_with_exe_dir(project_dir, daemon_exe, None)
}

pub fn install_workspace_skills_with_exe_dir(
    project_dir: &Path,
    daemon_exe: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Result<SkillInstallReport, String> {
    if !project_dir.exists() {
        fs::create_dir_all(project_dir)
            .map_err(|e| format!("无法访问或创建工程目录 `{}`: {}", project_dir.display(), e))?;
    }
    let (skill_md, used_embedded) = resolve_skill_markdown(exe_dir);
    let mut report = SkillInstallReport {
        detected_daemon_exe: daemon_exe.map(Path::to_path_buf),
        used_embedded_fallback: used_embedded,
        ..Default::default()
    };

    let ws_skill = project_dir
        .join(".agents")
        .join("skills")
        .join(SKILL_SLUG)
        .join("SKILL.md");
    atomic_write_str(&ws_skill, &skill_md)?;
    report.skill_paths.push(ws_skill);

    let cmd_str = match daemon_exe {
        Some(exe) => exe.to_string_lossy().to_string(),
        None => {
            if cfg!(target_os = "windows") {
                "hil-native.exe".to_string()
            } else {
                "hil-native".to_string()
            }
        }
    };
    let ws_mcp = project_dir.join(".mcp.json");
    merge_mcp_server_into_json(&ws_mcp, &cmd_str, &mut report)?;

    Ok(report)
}

pub fn resolve_host_home_and_appdata() -> Result<(PathBuf, Option<PathBuf>), String> {
    let home = std::env::var_os("USERPROFILE")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| "无法识别当前系统用户主目录 (HOME / USERPROFILE)".to_string())?;

    let appdata = std::env::var_os("APPDATA")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()))
        .map(PathBuf::from);

    Ok((home, appdata))
}

pub fn install_global_for_current_host() -> Result<SkillInstallReport, String> {
    let (home, appdata) = resolve_host_home_and_appdata()?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let daemon_exe = detect_mcp_daemon_exe(exe_dir.as_deref());
    install_global_skills_and_mcp_with_exe_dir(
        &home,
        appdata.as_deref(),
        daemon_exe.as_deref(),
        exe_dir.as_deref(),
    )
}

pub fn install_workspace_for_current_host(project_dir: &Path) -> Result<SkillInstallReport, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let daemon_exe = detect_mcp_daemon_exe(exe_dir.as_deref());
    install_workspace_skills_with_exe_dir(project_dir, daemon_exe.as_deref(), exe_dir.as_deref())
}

/// Headless CLI handler for `--install-skills [--workspace <dir>] [--report-file <path>]`.
/// Returns `Some(exit_code)` when `--install-skills` was requested so `main()` can exit cleanly
/// without opening a GUI window or spawning background hardware daemons.
pub fn try_handle_cli_args(args: &[String]) -> Option<i32> {
    if !args.iter().any(|a| a == "--install-skills") {
        return None;
    }

    #[cfg(target_os = "windows")]
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(dw_process_id: u32) -> i32;
        }
        // Best-effort attach to parent console in Windows GUI subsystem release builds
        let _ = AttachConsole(0xFFFF_FFFF);
    }

    let mut workspace_dir: Option<PathBuf> = None;
    let mut report_file: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--workspace" {
            if let Some(val) = args.get(i + 1) {
                workspace_dir = Some(PathBuf::from(val));
                i += 2;
                continue;
            }
        } else if let Some(val) = a.strip_prefix("--workspace=") {
            workspace_dir = Some(PathBuf::from(val));
        } else if a == "--report-file" {
            if let Some(val) = args.get(i + 1) {
                report_file = Some(PathBuf::from(val));
                i += 2;
                continue;
            }
        } else if let Some(val) = a.strip_prefix("--report-file=") {
            report_file = Some(PathBuf::from(val));
        }
        i += 1;
    }

    let res = match workspace_dir.as_deref() {
        Some(ws) => install_workspace_for_current_host(ws),
        None => install_global_for_current_host(),
    };

    let (code, output_msg) = match res {
        Ok(rep) => (0, rep.detailed_text()),
        Err(err) => (1, format!("[ERROR] AI Skills 安装失败: {}\n", err)),
    };

    if code == 0 {
        print!("{}", output_msg);
    } else {
        eprint!("{}", output_msg);
    }

    if let Some(ref rf) = report_file {
        let _ = atomic_write_str(rf, &output_msg);
    }

    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_temp_sandbox(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ai_hil_skill_installer_{}_{}_{}",
            tag,
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn embedded_skill_markdown_is_complete_and_valid() {
        assert!(EMBEDDED_SKILL_MD.contains("name: embedded-hil-debugger"));
        assert!(EMBEDDED_SKILL_MD.contains("hil_diagnose"));
        assert!(EMBEDDED_SKILL_MD.contains("hil_probe"));
        assert!(EMBEDDED_SKILL_MD.contains("hil_serial"));
        assert!(EMBEDDED_SKILL_MD.contains("hil_flash"));
        assert!(EMBEDDED_SKILL_MD.len() > 4000);
    }

    #[test]
    fn global_installer_populates_all_agents_preserves_existing_mcp_and_creates_backups() {
        let sandbox = create_temp_sandbox("global");
        let fake_home = sandbox.join("home");
        let fake_appdata = sandbox.join("appdata");
        fs::create_dir_all(fake_home.join(".codeium").join("windsurf")).unwrap();
        fs::create_dir_all(fake_appdata.join("Claude")).unwrap();

        // Pre-populate `.claude.json` and `claude_desktop_config.json` with user's existing MCP servers
        // and unrelated top-level preferences to prove zero data loss + `.bak` backup generation.
        let claude_json = fake_home.join(".claude.json");
        fs::write(
            &claude_json,
            r#"{
  "theme": "dark",
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"]
    }
  }
}"#,
        )
        .unwrap();

        let fake_bin_dir = sandbox.join("install").join("bin");
        fs::create_dir_all(&fake_bin_dir).unwrap();
        let fake_daemon = fake_bin_dir.join(if cfg!(target_os = "windows") {
            "hil-native.exe"
        } else {
            "hil-native"
        });
        fs::write(&fake_daemon, b"stub").unwrap();

        let detected = detect_mcp_daemon_exe(Some(&sandbox.join("install"))).unwrap();
        assert!(detected.ends_with(if cfg!(target_os = "windows") {
            "hil-native.exe"
        } else {
            "hil-native"
        }));

        let report =
            install_global_skills_and_mcp(&fake_home, Some(&fake_appdata), Some(&detected))
                .unwrap();

        // All 5 global AI skill locations must be populated with canonical SKILL.md
        assert_eq!(report.skill_paths.len(), 5);
        for p in &report.skill_paths {
            let content = fs::read_to_string(p).unwrap();
            assert_eq!(content, EMBEDDED_SKILL_MD);
        }

        // All 5 MCP client configs (.claude.json, .cursor/mcp.json, .gemini/settings.json,
        // .codeium/windsurf/mcp_config.json, %APPDATA%/Claude/claude_desktop_config.json) updated
        assert_eq!(report.mcp_config_paths.len(), 5);
        assert_eq!(report.backup_paths.len(), 1);
        assert!(fake_home.join(".claude.json.bak").is_file());

        let merged: Value =
            serde_json::from_str(&fs::read_to_string(&claude_json).unwrap()).unwrap();
        assert_eq!(merged["theme"], "dark");
        assert_eq!(merged["mcpServers"]["github"]["command"], "npx");
        assert_eq!(
            merged["mcpServers"][SKILL_SLUG]["args"],
            json!(["--mode", "stdio-mcp"])
        );

        // Second idempotent run must NOT create unnecessary extra backups when unchanged
        let report2 =
            install_global_skills_and_mcp(&fake_home, Some(&fake_appdata), Some(&detected))
                .unwrap();
        assert!(report2.backup_paths.is_empty());

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn workspace_installer_writes_project_skill_and_merges_dot_mcp_json() {
        let sandbox = create_temp_sandbox("workspace");
        let project = sandbox.join("ing918_firmware");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join(".mcp.json"),
            r#"{"mcpServers":{"existing-tool":{"command":"node","args":["s.js"]}}}"#,
        )
        .unwrap();

        let fake_exe = sandbox.join("hil-native");
        let rep = install_workspace_skills(&project, Some(&fake_exe)).unwrap();
        assert_eq!(rep.skill_paths.len(), 1);
        assert_eq!(rep.mcp_config_paths.len(), 1);
        assert!(project.join(".mcp.json.bak").is_file());

        let skill_file = project
            .join(".agents")
            .join("skills")
            .join(SKILL_SLUG)
            .join("SKILL.md");
        assert!(fs::read_to_string(skill_file)
            .unwrap()
            .contains("embedded-hil-debugger"));

        let mcp_val: Value =
            serde_json::from_str(&fs::read_to_string(project.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(mcp_val["mcpServers"]["existing-tool"]["command"], "node");
        assert_eq!(
            mcp_val["mcpServers"][SKILL_SLUG]["command"],
            fake_exe.to_string_lossy().as_ref()
        );

        let _ = fs::remove_dir_all(&sandbox);
    }
}
