use crate::probe_backend::DebugBackendMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn config_io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("创建临时文件失败: {}", e))?
    };
    #[cfg(not(unix))]
    let mut f = fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败: {}", e))?;
    f.write_all(data)
        .map_err(|e| format!("写入临时文件失败: {}", e))?;
    let _ = f.sync_all();
    drop(f);
    fs::rename(&tmp, path)
        .or_else(|_| {
            // Fallback if target is temporarily locked on Windows
            let res = fs::copy(&tmp, path).map(|_| ());
            let _ = fs::remove_file(&tmp);
            res
        })
        .map_err(|e| format!("原子替换文件失败: {}", e))
}

fn default_ui_scale_percent() -> u16 {
    100
}
fn default_ui_font_family() -> String {
    ".SystemUIFont".into()
}
fn default_mono_font_family() -> String {
    "JetBrains Mono".into()
}
fn default_mono_font_size_px() -> f32 {
    13.0
}
fn default_appearance_mode() -> String {
    "Dark".into()
}
fn default_window_width() -> f32 {
    1440.0
}
fn default_window_height() -> f32 {
    900.0
}
fn default_window_state() -> String {
    "Windowed".into()
}
fn default_last_tab() -> String {
    "serial".into()
}
fn default_pinned_tabs() -> Vec<String> {
    vec![
        "serial".into(),
        "waveform".into(),
        "flasher".into(),
        "memory".into(),
    ]
}
fn default_true() -> bool {
    true
}
fn default_baud() -> u32 {
    115200
}
fn default_framing() -> String {
    "8N1".into()
}
fn default_data_bits() -> u8 {
    8
}
fn default_flow_control() -> String {
    "None".into()
}
fn default_serial_split_mode() -> String {
    "Single".into()
}
fn default_serial_split_ratio() -> f32 {
    0.5
}
fn default_serial_drawer() -> String {
    "None".into()
}
fn default_serial_drawer_width() -> f32 {
    270.0
}
fn default_proto_header() -> String {
    "AA 55".into()
}
fn default_proto_tail() -> String {
    "0D 0A".into()
}
fn default_proto_checksum() -> String {
    "Sum8".into()
}
fn default_target_mcu() -> String {
    "ing9188xx".into()
}
fn default_swd_clock_khz() -> u32 {
    4000
}

pub fn default_highlight_rules() -> Vec<PersistedHighlightRule> {
    vec![
        PersistedHighlightRule {
            keyword: "ERROR|HardFault|FAIL|PANIC".into(),
            color_hex: 0xef4444,
            is_regex: true,
            enabled: true,
        },
        PersistedHighlightRule {
            keyword: "WARN|TIMEOUT|RETRY".into(),
            color_hex: 0xf59e0b,
            is_regex: true,
            enabled: true,
        },
        PersistedHighlightRule {
            keyword: "OK|PASS|READY|CONNECTED".into(),
            color_hex: 0x10b981,
            is_regex: true,
            enabled: true,
        },
        PersistedHighlightRule {
            keyword: "BLE|HCI|SWD|FLASH".into(),
            color_hex: 0x06b6d4,
            is_regex: true,
            enabled: true,
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersistedControlWidget {
    pub id: u64,
    pub name: String,
    /// "Button" | "Slider" | "Toggle"
    pub kind: String,
    pub template: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub toggle_on: String,
    pub toggle_off: String,
    pub send_hex: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedTriggerRule {
    pub keyword: String,
    pub reply: String,
    pub sound_beep: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedHighlightRule {
    pub keyword: String,
    pub color_hex: u32,
    pub is_regex: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersistedProtoField {
    pub name: String,
    /// "U8" | "I8" | "U16Le" | "I16Le" | "F32Le" | "Bool"
    pub kind: String,
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedWatchVar {
    pub name: String,
    pub address: u64,
    /// "U8" | "I8" | "U16Le" | "I16Le" | "U32Le" | "I32Le" | "F32Le" | "U64Le" | "I64Le" | "F64Le"
    pub var_type: String,
    pub channel_name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedCommandGroupItem {
    pub name: String,
    pub payload: String,
    pub mode: String, // "CRLF" | "LF" | "RAW" | "HEX"
    pub delay_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedCommandGroup {
    pub name: String,
    pub items: Vec<PersistedCommandGroupItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    pub theme_id: String,
    pub locale_id: String,
    pub font_size_px: u8,
    pub debug_backend: DebugBackendMode,
    // Dual-track HiDPI / UI Zoom & Independent Fonts (Option A)
    #[serde(default = "default_ui_scale_percent")]
    pub ui_scale_percent: u16,
    #[serde(default = "default_ui_font_family")]
    pub ui_font_family: String,
    #[serde(default = "default_mono_font_family")]
    pub mono_font_family: String,
    #[serde(default = "default_mono_font_size_px")]
    pub mono_font_size_px: f32,
    // Skinning & Terminal Appearance (Option A)
    #[serde(default = "default_appearance_mode")]
    pub appearance_mode: String,
    #[serde(default)]
    pub custom_accent_hex: Option<u32>,
    #[serde(default)]
    pub force_dark_terminal: bool,
    // Complete Multi-Monitor Window & Layout Memory (Option A)
    #[serde(default)]
    pub window_x: Option<f32>,
    #[serde(default)]
    pub window_y: Option<f32>,
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    #[serde(default = "default_window_height")]
    pub window_height: f32,
    #[serde(default = "default_window_state")]
    pub window_state: String,
    #[serde(default)]
    pub window_display_uuid: Option<String>,
    #[serde(default = "default_last_tab")]
    pub last_tab: String,
    #[serde(default = "default_pinned_tabs")]
    pub pinned_tabs: Vec<String>,
    #[serde(default)]
    pub auto_connect_on_startup: bool,
    #[serde(default = "default_serial_split_mode")]
    pub serial_split_mode: String,
    #[serde(default = "default_serial_split_ratio")]
    pub serial_split_ratio: f32,
    #[serde(default = "default_serial_drawer")]
    pub serial_drawer: String,
    #[serde(default = "default_serial_drawer_width")]
    pub serial_drawer_width: f32,
    #[serde(default)]
    pub serial_show_mini_wave: bool,
    #[serde(default)]
    pub memory_show_live_watch: bool,
    #[serde(default = "default_true")]
    pub silent_update_check: bool,
    #[serde(default)]
    pub update_mirror_url: String,
    #[serde(default)]
    pub ignored_update_version: String,
    // Serial & Protocol Preferences
    #[serde(default = "default_baud")]
    pub serial_default_baud: u32,
    #[serde(default = "default_framing")]
    pub serial_default_framing: String,
    #[serde(default = "default_data_bits")]
    pub serial_default_data_bits: u8,
    #[serde(default = "default_flow_control")]
    pub serial_default_flow_control: String,
    #[serde(default)]
    pub serial_clear_on_open: bool,
    #[serde(default)]
    pub serial_shell_send_mode: bool,
    #[serde(default = "default_true")]
    pub serial_ansi_color: bool,
    #[serde(default)]
    pub serial_rx_color_hex: Option<u32>,
    #[serde(default = "default_true")]
    pub serial_show_tx: bool,
    #[serde(default)]
    pub cmd_history: Vec<String>,
    #[serde(default)]
    pub command_groups: Vec<PersistedCommandGroup>,
    #[serde(default)]
    pub recent_firmware_files: Vec<String>,
    #[serde(default)]
    pub custom_widgets: Vec<PersistedControlWidget>,
    #[serde(default)]
    pub custom_triggers: Vec<PersistedTriggerRule>,
    #[serde(default = "default_highlight_rules")]
    pub highlight_rules: Vec<PersistedHighlightRule>,
    #[serde(default = "default_proto_header")]
    pub custom_protocol_header: String,
    #[serde(default = "default_proto_tail")]
    pub custom_protocol_tail: String,
    #[serde(default = "default_proto_checksum")]
    pub custom_protocol_checksum: String,
    #[serde(default)]
    pub custom_protocol_fields: Vec<PersistedProtoField>,
    #[serde(default)]
    pub custom_protocol_rx_decode: bool,
    #[serde(default)]
    pub custom_protocol_include_header_crc: bool,
    // Shared Board / SWD Workspace Defaults (Option A)
    #[serde(default = "default_target_mcu")]
    pub default_target_mcu: String,
    #[serde(default = "default_swd_clock_khz")]
    pub default_swd_clock_khz: u32,
    #[serde(default)]
    pub last_elf_path: Option<String>,
    #[serde(default)]
    pub last_pack_path: Option<String>,
    #[serde(default)]
    pub live_watch_vars: Vec<PersistedWatchVar>,
    /// Local-only optional LLM API settings (NEVER exported into shared .hilproj.json)
    #[serde(default)]
    pub ai_api_base_url: String,
    #[serde(default)]
    pub ai_api_model: String,
    #[serde(default)]
    pub ai_api_key: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme_id: "DarkSlate".into(),
            locale_id: "zh-CN".into(),
            font_size_px: 13,
            debug_backend: DebugBackendMode::PyOcd,
            ui_scale_percent: default_ui_scale_percent(),
            ui_font_family: default_ui_font_family(),
            mono_font_family: default_mono_font_family(),
            mono_font_size_px: default_mono_font_size_px(),
            appearance_mode: default_appearance_mode(),
            custom_accent_hex: None,
            force_dark_terminal: false,
            window_x: None,
            window_y: None,
            window_width: default_window_width(),
            window_height: default_window_height(),
            window_state: default_window_state(),
            window_display_uuid: None,
            last_tab: default_last_tab(),
            pinned_tabs: default_pinned_tabs(),
            auto_connect_on_startup: false,
            serial_split_mode: default_serial_split_mode(),
            serial_split_ratio: default_serial_split_ratio(),
            serial_drawer: default_serial_drawer(),
            serial_drawer_width: default_serial_drawer_width(),
            serial_show_mini_wave: false,
            memory_show_live_watch: false,
            silent_update_check: true,
            update_mirror_url: String::new(),
            ignored_update_version: String::new(),
            serial_default_baud: default_baud(),
            serial_default_framing: default_framing(),
            serial_default_data_bits: default_data_bits(),
            serial_default_flow_control: default_flow_control(),
            serial_clear_on_open: false,
            serial_shell_send_mode: false,
            serial_ansi_color: true,
            serial_rx_color_hex: None,
            serial_show_tx: true,
            cmd_history: Vec::new(),
            command_groups: Vec::new(),
            recent_firmware_files: Vec::new(),
            custom_widgets: Vec::new(),
            custom_triggers: Vec::new(),
            highlight_rules: default_highlight_rules(),
            custom_protocol_header: default_proto_header(),
            custom_protocol_tail: default_proto_tail(),
            custom_protocol_checksum: default_proto_checksum(),
            custom_protocol_fields: Vec::new(),
            custom_protocol_rx_decode: false,
            custom_protocol_include_header_crc: false,
            default_target_mcu: default_target_mcu(),
            default_swd_clock_khz: default_swd_clock_khz(),
            last_elf_path: None,
            last_pack_path: None,
            live_watch_vars: Vec::new(),
            ai_api_base_url: String::new(),
            ai_api_model: String::new(),
            ai_api_key: String::new(),
        }
    }
}

impl AppConfig {
    pub fn config_dir() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        let base = std::env::var_os("APPDATA").map(PathBuf::from);
        #[cfg(not(target_os = "windows"))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));

        base.map(|dir| dir.join("ai-hil-debugger"))
    }

    pub fn config_path() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("config.json"))
    }

    pub fn themes_dir() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("themes"))
    }

    pub fn clamped_ui_scale_percent(&self) -> u16 {
        self.ui_scale_percent.clamp(80, 200)
    }

    pub fn clamped_mono_font_size_px(&self) -> f32 {
        if self.mono_font_size_px.is_finite() {
            self.mono_font_size_px.clamp(10.0, 24.0)
        } else {
            13.0
        }
    }

    pub fn load_from_file(path: &Path) -> Self {
        let _guard = config_io_lock().lock().unwrap_or_else(|e| e.into_inner());
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let bak = path.with_extension("json.bak");
                    let _ = fs::copy(path, &bak);
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        let _guard = config_io_lock().lock().unwrap_or_else(|e| e.into_inner());
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write_bytes(path, json.as_bytes())
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        Self::load_from_file(&path)
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::config_path() else {
            return Err("无法定位用户配置目录".into());
        };
        self.save_to_file(&path)
    }

    /// Atomic locked read-modify-write helper so concurrent view mutations never clobber each other.
    pub fn update<F>(mutate: F) -> Result<Self, String>
    where
        F: FnOnce(&mut Self),
    {
        let _guard = config_io_lock().lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = Self::config_path() else {
            return Err("无法定位用户配置目录".into());
        };
        let mut cfg = match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let bak = path.with_extension("json.bak");
                    let _ = fs::copy(&path, &bak);
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        mutate(&mut cfg);
        let json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
        atomic_write_bytes(&path, json.as_bytes())?;
        Ok(cfg)
    }

    pub fn push_cmd_history(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        self.cmd_history.retain(|c| c != trimmed);
        self.cmd_history.insert(0, trimmed.to_string());
        if self.cmd_history.len() > 60 {
            self.cmd_history.truncate(60);
        }
    }

    pub fn push_recent_firmware(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_firmware_files.retain(|p| p != trimmed);
        self.recent_firmware_files.insert(0, trimmed.to_string());
        if self.recent_firmware_files.len() > 12 {
            self.recent_firmware_files.truncate(12);
        }
    }
}

/// Portable board/project workspace profile (`.hilproj.json`) for one-click backup & team sharing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceProfile {
    pub schema_version: u32,
    pub project_name: String,
    pub target_mcu: String,
    #[serde(default = "default_swd_clock_khz")]
    pub swd_clock_khz: u32,
    pub serial_baud: u32,
    pub serial_framing: String,
    pub serial_data_bits: u8,
    pub serial_flow_control: String,
    #[serde(default)]
    pub cmd_history: Vec<String>,
    #[serde(default)]
    pub command_groups: Vec<PersistedCommandGroup>,
    #[serde(default)]
    pub custom_widgets: Vec<PersistedControlWidget>,
    #[serde(default)]
    pub custom_triggers: Vec<PersistedTriggerRule>,
    #[serde(default)]
    pub highlight_rules: Vec<PersistedHighlightRule>,
    #[serde(default = "default_proto_header")]
    pub custom_protocol_header: String,
    #[serde(default = "default_proto_tail")]
    pub custom_protocol_tail: String,
    #[serde(default = "default_proto_checksum")]
    pub custom_protocol_checksum: String,
    #[serde(default)]
    pub custom_protocol_fields: Vec<PersistedProtoField>,
    #[serde(default)]
    pub custom_protocol_rx_decode: bool,
    #[serde(default)]
    pub custom_protocol_include_header_crc: bool,
    #[serde(default)]
    pub memory_show_live_watch: bool,
    #[serde(default)]
    pub recent_firmware_files: Vec<String>,
    #[serde(default)]
    pub live_watch_vars: Vec<PersistedWatchVar>,
}

impl WorkspaceProfile {
    pub fn from_config(
        cfg: &AppConfig,
        project_name: impl Into<String>,
        target_mcu: impl Into<String>,
    ) -> Self {
        // Strip potentially sensitive local command history entries (passwords/tokens/PSKs)
        // and omit machine-specific local paths from team-shared .hilproj.json files.
        let safe_history: Vec<String> = cfg
            .cmd_history
            .iter()
            .filter(|cmd| {
                let low = cmd.to_ascii_lowercase();
                !(low.contains("pass")
                    || low.contains("psk")
                    || low.contains("token")
                    || low.contains("secret")
                    || low.contains("apikey")
                    || low.contains("api_key"))
            })
            .cloned()
            .collect();
        let mcu: String = target_mcu.into();
        let eff_mcu = if mcu.trim().is_empty() {
            cfg.default_target_mcu.clone()
        } else {
            mcu
        };
        Self {
            schema_version: 1,
            project_name: project_name.into(),
            target_mcu: eff_mcu,
            swd_clock_khz: cfg.default_swd_clock_khz,
            serial_baud: cfg.serial_default_baud,
            serial_framing: cfg.serial_default_framing.clone(),
            serial_data_bits: cfg.serial_default_data_bits,
            serial_flow_control: cfg.serial_default_flow_control.clone(),
            cmd_history: safe_history,
            command_groups: cfg.command_groups.clone(),
            custom_widgets: cfg.custom_widgets.clone(),
            custom_triggers: cfg.custom_triggers.clone(),
            highlight_rules: cfg.highlight_rules.clone(),
            custom_protocol_header: cfg.custom_protocol_header.clone(),
            custom_protocol_tail: cfg.custom_protocol_tail.clone(),
            custom_protocol_checksum: cfg.custom_protocol_checksum.clone(),
            custom_protocol_fields: cfg.custom_protocol_fields.clone(),
            custom_protocol_rx_decode: cfg.custom_protocol_rx_decode,
            custom_protocol_include_header_crc: cfg.custom_protocol_include_header_crc,
            memory_show_live_watch: cfg.memory_show_live_watch,
            recent_firmware_files: Vec::new(),
            live_watch_vars: cfg.live_watch_vars.clone(),
        }
    }

    pub fn apply_to_config(&self, cfg: &mut AppConfig) {
        if !self.target_mcu.trim().is_empty() {
            cfg.default_target_mcu = self.target_mcu.clone();
        }
        if self.swd_clock_khz > 0 {
            cfg.default_swd_clock_khz = self.swd_clock_khz;
        }
        cfg.serial_default_baud = self.serial_baud;
        cfg.serial_default_framing = self.serial_framing.clone();
        cfg.serial_default_data_bits = self.serial_data_bits;
        cfg.serial_default_flow_control = self.serial_flow_control.clone();
        cfg.cmd_history = self.cmd_history.clone();
        if !self.command_groups.is_empty() {
            cfg.command_groups = self.command_groups.clone();
        }
        cfg.custom_widgets = self.custom_widgets.clone();
        cfg.custom_triggers = self.custom_triggers.clone();
        cfg.highlight_rules = self.highlight_rules.clone();
        cfg.custom_protocol_header = self.custom_protocol_header.clone();
        cfg.custom_protocol_tail = self.custom_protocol_tail.clone();
        cfg.custom_protocol_checksum = self.custom_protocol_checksum.clone();
        cfg.custom_protocol_fields = self.custom_protocol_fields.clone();
        cfg.custom_protocol_rx_decode = self.custom_protocol_rx_decode;
        cfg.custom_protocol_include_header_crc = self.custom_protocol_include_header_crc;
        cfg.memory_show_live_watch = self.memory_show_live_watch;
        if !self.recent_firmware_files.is_empty() {
            cfg.recent_firmware_files = self.recent_firmware_files.clone();
        }
        cfg.live_watch_vars = self.live_watch_vars.clone();
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write_bytes(path, json.as_bytes())
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("读取工程文件失败: {}", e))?;
        let profile = serde_json::from_str::<Self>(&raw)
            .map_err(|e| format!("工程文件 JSON 解析失败: {}", e))?;
        if profile.schema_version != 1 {
            return Err(format!(
                "不支持的工程文件 schema_version={}（当前支持版本: 1）",
                profile.schema_version
            ));
        }
        Ok(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_json() {
        let mut cfg = AppConfig {
            theme_id: "DarkNavy".into(),
            locale_id: "en".into(),
            font_size_px: 15,
            debug_backend: DebugBackendMode::ProbeRsHybrid,
            ui_scale_percent: 125,
            mono_font_size_px: 14.5,
            window_x: Some(120.0),
            window_y: Some(80.0),
            window_state: "Maximized".into(),
            custom_protocol_include_header_crc: true,
            ..Default::default()
        };
        cfg.push_cmd_history("AT+VER");
        cfg.push_cmd_history("PWM=500");
        cfg.push_recent_firmware("build/app.bin");
        let s = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.cmd_history[0], "PWM=500");
        assert_eq!(parsed.recent_firmware_files[0], "build/app.bin");
        assert_eq!(parsed.clamped_ui_scale_percent(), 125);
    }

    #[test]
    fn legacy_v140_four_field_config_loads_compatibly() {
        let legacy_json = r#"{
            "theme_id": "DarkSlate",
            "locale_id": "zh-CN",
            "font_size_px": 14,
            "debug_backend": "PyOcd"
        }"#;
        let parsed: AppConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.font_size_px, 14);
        assert_eq!(parsed.ui_scale_percent, 100);
        assert_eq!(parsed.ui_font_family, ".SystemUIFont");
        assert_eq!(parsed.mono_font_family, "JetBrains Mono");
        assert!((parsed.mono_font_size_px - 13.0).abs() < 1e-6);
        assert_eq!(parsed.appearance_mode, "Dark");
        assert_eq!(parsed.window_state, "Windowed");
        assert!(!parsed.auto_connect_on_startup);
        assert_eq!(parsed.serial_default_baud, 115200);
        assert_eq!(parsed.serial_default_data_bits, 8);
        assert_eq!(parsed.serial_default_flow_control, "None");
        assert!(!parsed.highlight_rules.is_empty());
        assert_eq!(parsed.window_width, 1440.0);
        assert_eq!(parsed.default_target_mcu, "ing9188xx");
        assert_eq!(parsed.default_swd_clock_khz, 4000);
    }

    #[test]
    fn workspace_profile_roundtrip_and_apply() {
        let mut cfg = AppConfig::default();
        cfg.serial_default_baud = 921600;
        cfg.serial_default_flow_control = "RTS/CTS".into();
        cfg.custom_protocol_include_header_crc = true;
        cfg.default_swd_clock_khz = 1000;
        cfg.push_cmd_history("BOOT");
        cfg.live_watch_vars.push(PersistedWatchVar {
            name: "g_motor_rpm".into(),
            address: 0x2000_0100,
            var_type: "F32Le".into(),
            channel_name: "RPM".into(),
            enabled: true,
        });

        let profile = WorkspaceProfile::from_config(&cfg, "ING918-Motor", "ing9188xx");
        let tmp = std::env::temp_dir().join("test_ai_hil_profile.hilproj.json");
        profile.save_to_path(&tmp).unwrap();
        let loaded = WorkspaceProfile::load_from_path(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);

        assert_eq!(loaded, profile);
        let mut target_cfg = AppConfig::default();
        loaded.apply_to_config(&mut target_cfg);
        assert_eq!(target_cfg.serial_default_baud, 921600);
        assert_eq!(target_cfg.serial_default_flow_control, "RTS/CTS");
        assert!(target_cfg.custom_protocol_include_header_crc);
        assert_eq!(target_cfg.default_swd_clock_khz, 1000);
        assert_eq!(target_cfg.live_watch_vars.len(), 1);
    }
}
