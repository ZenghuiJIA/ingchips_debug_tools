use crate::probe_backend::DebugBackendMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

fn default_window_width() -> f32 {
    1440.0
}
fn default_window_height() -> f32 {
    900.0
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
fn default_proto_header() -> String {
    "AA 55".into()
}
fn default_proto_tail() -> String {
    "0D 0A".into()
}
fn default_proto_checksum() -> String {
    "Sum8".into()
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
    /// "U8" | "I8" | "U16Le" | "I16Le" | "U32Le" | "I32Le" | "F32Le"
    pub var_type: String,
    pub channel_name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    pub theme_id: String,
    pub locale_id: String,
    pub font_size_px: u8,
    pub debug_backend: DebugBackendMode,
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    #[serde(default = "default_window_height")]
    pub window_height: f32,
    #[serde(default = "default_last_tab")]
    pub last_tab: String,
    #[serde(default = "default_pinned_tabs")]
    pub pinned_tabs: Vec<String>,
    #[serde(default = "default_true")]
    pub silent_update_check: bool,
    #[serde(default = "default_baud")]
    pub serial_default_baud: u32,
    #[serde(default = "default_framing")]
    pub serial_default_framing: String,
    #[serde(default = "default_data_bits")]
    pub serial_default_data_bits: u8,
    #[serde(default = "default_flow_control")]
    pub serial_default_flow_control: String,
    #[serde(default)]
    pub cmd_history: Vec<String>,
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
    pub live_watch_vars: Vec<PersistedWatchVar>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme_id: "DarkSlate".into(),
            locale_id: "zh-CN".into(),
            font_size_px: 13,
            debug_backend: DebugBackendMode::PyOcd,
            window_width: default_window_width(),
            window_height: default_window_height(),
            last_tab: default_last_tab(),
            pinned_tabs: default_pinned_tabs(),
            silent_update_check: true,
            serial_default_baud: default_baud(),
            serial_default_framing: default_framing(),
            serial_default_data_bits: default_data_bits(),
            serial_default_flow_control: default_flow_control(),
            cmd_history: Vec::new(),
            recent_firmware_files: Vec::new(),
            custom_widgets: Vec::new(),
            custom_triggers: Vec::new(),
            highlight_rules: default_highlight_rules(),
            custom_protocol_header: default_proto_header(),
            custom_protocol_tail: default_proto_tail(),
            custom_protocol_checksum: default_proto_checksum(),
            custom_protocol_fields: Vec::new(),
            live_watch_vars: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        let base = std::env::var_os("APPDATA").map(PathBuf::from);
        #[cfg(not(target_os = "windows"))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));

        base.map(|dir| dir.join("ai-hil-debugger").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<Self>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::config_path() else {
            return Err("无法定位用户配置目录".into());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, json).map_err(|e| format!("写入配置文件失败: {}", e))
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
    pub serial_baud: u32,
    pub serial_framing: String,
    pub serial_data_bits: u8,
    pub serial_flow_control: String,
    #[serde(default)]
    pub cmd_history: Vec<String>,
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
    pub recent_firmware_files: Vec<String>,
    #[serde(default)]
    pub live_watch_vars: Vec<PersistedWatchVar>,
}

impl WorkspaceProfile {
    pub fn from_config(cfg: &AppConfig, project_name: impl Into<String>, target_mcu: impl Into<String>) -> Self {
        Self {
            schema_version: 1,
            project_name: project_name.into(),
            target_mcu: target_mcu.into(),
            serial_baud: cfg.serial_default_baud,
            serial_framing: cfg.serial_default_framing.clone(),
            serial_data_bits: cfg.serial_default_data_bits,
            serial_flow_control: cfg.serial_default_flow_control.clone(),
            cmd_history: cfg.cmd_history.clone(),
            custom_widgets: cfg.custom_widgets.clone(),
            custom_triggers: cfg.custom_triggers.clone(),
            highlight_rules: cfg.highlight_rules.clone(),
            custom_protocol_header: cfg.custom_protocol_header.clone(),
            custom_protocol_tail: cfg.custom_protocol_tail.clone(),
            custom_protocol_checksum: cfg.custom_protocol_checksum.clone(),
            custom_protocol_fields: cfg.custom_protocol_fields.clone(),
            recent_firmware_files: cfg.recent_firmware_files.clone(),
            live_watch_vars: cfg.live_watch_vars.clone(),
        }
    }

    pub fn apply_to_config(&self, cfg: &mut AppConfig) {
        cfg.serial_default_baud = self.serial_baud;
        cfg.serial_default_framing = self.serial_framing.clone();
        cfg.serial_default_data_bits = self.serial_data_bits;
        cfg.serial_default_flow_control = self.serial_flow_control.clone();
        cfg.cmd_history = self.cmd_history.clone();
        if !self.custom_widgets.is_empty() {
            cfg.custom_widgets = self.custom_widgets.clone();
        }
        cfg.custom_triggers = self.custom_triggers.clone();
        if !self.highlight_rules.is_empty() {
            cfg.highlight_rules = self.highlight_rules.clone();
        }
        cfg.custom_protocol_header = self.custom_protocol_header.clone();
        cfg.custom_protocol_tail = self.custom_protocol_tail.clone();
        cfg.custom_protocol_checksum = self.custom_protocol_checksum.clone();
        cfg.custom_protocol_fields = self.custom_protocol_fields.clone();
        cfg.recent_firmware_files = self.recent_firmware_files.clone();
        cfg.live_watch_vars = self.live_watch_vars.clone();
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| format!("保存工程文件失败: {}", e))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("读取工程文件失败: {}", e))?;
        serde_json::from_str::<Self>(&raw).map_err(|e| format!("工程文件 JSON 解析失败: {}", e))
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
        assert_eq!(parsed.serial_default_baud, 115200);
        assert_eq!(parsed.serial_default_data_bits, 8);
        assert_eq!(parsed.serial_default_flow_control, "None");
        assert!(!parsed.highlight_rules.is_empty());
        assert_eq!(parsed.window_width, 1440.0);
    }

    #[test]
    fn workspace_profile_roundtrip_and_apply() {
        let mut cfg = AppConfig::default();
        cfg.serial_default_baud = 921600;
        cfg.serial_default_flow_control = "RTS/CTS".into();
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
        assert_eq!(target_cfg.live_watch_vars.len(), 1);
    }
}
