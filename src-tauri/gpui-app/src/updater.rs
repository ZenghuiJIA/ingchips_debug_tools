//! Windows-only automatic release checker, WinHTTP streaming downloader,
//! SHA-256 verifier, and multi-format installer/updater (NSIS / MSI / Portable ZIP).
//!
//! This entire module is gated behind `#[cfg(target_os = "windows")]` so Linux
//! builds remain completely free of self-update code and dependencies.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, ERROR_SUCCESS};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
// WinHTTP INTERNET_SCHEME values from winhttp.h
const WINHTTP_SCHEME_HTTP: i32 = 1;
const WINHTTP_SCHEME_HTTPS: i32 = 2;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const GITHUB_REPO: &str = "ZenghuiJIA/ingchips_debug_tools";
pub const MANIFEST_URL: &str =
    "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/latest/download/latest-windows.json";
pub const GITHUB_API_LATEST_URL: &str =
    "https://api.github.com/repos/ZenghuiJIA/ingchips_debug_tools/releases/latest";
pub const GITHUB_RELEASES_URL: &str =
    "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/latest";
const OFFICIAL_GITHUB_PREFIX: &str = "https://github.com/ZenghuiJIA/ingchips_debug_tools/";
const USER_AGENT: &str = "AI-HIL-Debugger-Windows-Updater/1.0";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// Detected Windows distribution format for the currently running binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Nsis,
    Msi,
    PortableZip,
}

impl InstallKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            InstallKind::Nsis => "NSIS 安装版",
            InstallKind::Msi => "MSI 安装版",
            InstallKind::PortableZip => "便携版 ZIP",
        }
    }

    pub fn label_en(self) -> &'static str {
        match self {
            InstallKind::Nsis => "NSIS Installer",
            InstallKind::Msi => "MSI Installer",
            InstallKind::PortableZip => "Portable ZIP",
        }
    }
}

/// One downloadable asset entry inside `latest-windows.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct UpdateAssets {
    pub nsis: Option<UpdateAsset>,
    pub msi: Option<UpdateAsset>,
    pub portable_zip: Option<UpdateAsset>,
}

/// Zero-rate-limit Windows release manifest published alongside GitHub Release assets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub release_url: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub assets: UpdateAssets,
}

fn default_schema_version() -> u32 {
    1
}

/// Result of checking GitHub for updates.
#[derive(Debug, Clone)]
pub enum UpdateCheckOutcome {
    UpToDate {
        current_version: String,
        latest_tag: String,
    },
    Available {
        current_version: String,
        manifest: UpdateManifest,
        install_kind: InstallKind,
        /// Selected matching asset (None only if falling back to legacy release without manifest).
        asset: Option<UpdateAsset>,
    },
}

/// Real-time download progress snapshot emitted while streaming the update package.
#[derive(Debug, Clone, Copy, Default)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: f64,
}

impl DownloadProgress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.downloaded_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// Result of a verified download ready for installation.
#[derive(Debug, Clone)]
pub struct VerifiedDownload {
    pub version: String,
    pub install_kind: InstallKind,
    pub file_path: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// Parse semantic version strings like `"v1.5.2"`, `"1.5.2"`, `"v1.5.2-rc1"` into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// Returns true iff `remote` is strictly newer than `current`.
pub fn is_newer_version(remote: &str, current: &str) -> bool {
    match (parse_semver_tuple(remote), parse_semver_tuple(current)) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

/// Normalize and apply an optional user-configured GitHub mirror prefix.
///
/// Examples:
/// - `mirror = ""` -> validates official GitHub HTTPS URL and returns it unchanged.
/// - `mirror = "https://ghfast.top/"` -> `"https://ghfast.top/https://github.com/..."`
/// - `mirror = "https://mirror.example.com/proxy?u={url}"` -> replaces `{url}`.
pub fn apply_mirror_prefix(raw_url: &str, mirror_prefix: &str) -> Result<String, String> {
    let url = raw_url.trim();
    if !url.starts_with("https://") {
        return Err(format!("安全限制：拒绝非 HTTPS 更新地址 ({url})"));
    }

    let mirror = mirror_prefix.trim();
    if mirror.is_empty() {
        if !url.starts_with(OFFICIAL_GITHUB_PREFIX)
            && url != GITHUB_API_LATEST_URL
            && !url.starts_with("https://objects.githubusercontent.com/")
        {
            return Err(format!("安全限制：官方直连模式下仅允许访问本仓库 GitHub 地址 ({url})"));
        }
        return Ok(url.to_string());
    }

    let is_local_test =
        mirror.starts_with("http://127.0.0.1") || mirror.starts_with("http://localhost");
    if !mirror.starts_with("https://") && !is_local_test {
        return Err("安全限制：自定义镜像地址必须以 https:// 开头".into());
    }

    let final_url = if mirror.contains("{url}") {
        mirror.replace("{url}", url)
    } else if mirror.ends_with('/') {
        format!("{mirror}{url}")
    } else {
        format!("{mirror}/{url}")
    };

    Ok(final_url)
}

/// Select the best matching asset for `install_kind` from the manifest.
pub fn select_asset_for_kind(manifest: &UpdateManifest, kind: InstallKind) -> Option<UpdateAsset> {
    match kind {
        InstallKind::Nsis => manifest
            .assets
            .nsis
            .clone()
            .or_else(|| manifest.assets.msi.clone()),
        InstallKind::Msi => manifest
            .assets
            .msi
            .clone()
            .or_else(|| manifest.assets.nsis.clone()),
        InstallKind::PortableZip => manifest.assets.portable_zip.clone(),
    }
}

/// Detect the current Windows installation format (NSIS / MSI / Portable ZIP).
pub fn detect_install_kind() -> InstallKind {
    let Ok(exe_path) = std::env::current_exe() else {
        return InstallKind::PortableZip;
    };
    let exe_dir = exe_path.parent().unwrap_or_else(|| Path::new("."));
    let msi_registered = is_msi_registered_for_dir(exe_dir);
    detect_install_kind_for(&exe_path, msi_registered)
}

/// Pure, unit-testable install-mode classifier.
pub fn detect_install_kind_for(exe_path: &Path, msi_registered_for_dir: bool) -> InstallKind {
    let exe_name = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let exe_dir = exe_path.parent().unwrap_or_else(|| Path::new("."));

    // 1. NSIS installer places `uninstall.exe` alongside `ai-hil-debugger-gpui.exe`.
    if exe_dir.join("uninstall.exe").is_file() {
        return InstallKind::Nsis;
    }

    // 2. Portable ZIP names the main executable `AI-HIL-Debugger.exe`.
    if exe_name == "ai-hil-debugger.exe" {
        return InstallKind::PortableZip;
    }

    // 3. Registry explicitly confirms Windows Installer (MSI) for this install location.
    if msi_registered_for_dir {
        return InstallKind::Msi;
    }

    // 4. Installed under standard system/user Programs directory without NSIS uninstaller -> MSI.
    let dir_lower = exe_dir.to_string_lossy().to_ascii_lowercase();
    if dir_lower.contains("\\program files\\")
        || dir_lower.contains("\\program files (x86)\\")
        || dir_lower.contains("\\appdata\\local\\programs\\")
    {
        return InstallKind::Msi;
    }

    InstallKind::PortableZip
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn read_reg_string(hkey: HKEY, value_name: &str) -> Option<String> {
    let name_w = to_wide_null(value_name);
    let mut byte_len: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            hkey,
            std::ptr::null(),
            name_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS || byte_len < 2 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let status = unsafe {
        RegGetValueW(
            hkey,
            std::ptr::null(),
            name_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn read_reg_dword(hkey: HKEY, value_name: &str) -> Option<u32> {
    let name_w = to_wide_null(value_name);
    let mut val: u32 = 0;
    let mut byte_len: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            hkey,
            std::ptr::null(),
            name_w.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut val as *mut u32 as *mut c_void,
            &mut byte_len,
        )
    };
    if status == ERROR_SUCCESS {
        Some(val)
    } else {
        None
    }
}

fn normalize_win_path(p: &str) -> String {
    p.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Checks HKLM & HKCU Uninstall registry hives for an MSI registration matching `exe_dir`.
fn is_msi_registered_for_dir(exe_dir: &Path) -> bool {
    let target_dir = normalize_win_path(&exe_dir.to_string_lossy());
    let roots = [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER];
    let subpaths = [
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    ];

    for root in roots {
        for subpath in subpaths {
            let sub_w = to_wide_null(subpath);
            let mut hparent: HKEY = std::ptr::null_mut();
            let rc = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hparent) };
            if rc != ERROR_SUCCESS || hparent.is_null() {
                continue;
            }

            let mut idx: u32 = 0;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len: u32 = name_buf.len() as u32;
                let enum_rc = unsafe {
                    RegEnumKeyExW(
                        hparent,
                        idx,
                        name_buf.as_mut_ptr(),
                        &mut name_len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if enum_rc != ERROR_SUCCESS {
                    break;
                }
                idx += 1;

                let mut hchild: HKEY = std::ptr::null_mut();
                let open_rc =
                    unsafe { RegOpenKeyExW(hparent, name_buf.as_ptr(), 0, KEY_READ, &mut hchild) };
                if open_rc != ERROR_SUCCESS || hchild.is_null() {
                    continue;
                }

                let is_match = (|| {
                    let display_name = read_reg_string(hchild, "DisplayName")?;
                    if !display_name
                        .to_ascii_lowercase()
                        .contains("ai-hil debugger")
                    {
                        return Some(false);
                    }
                    let win_installer = read_reg_dword(hchild, "WindowsInstaller").unwrap_or(0);
                    if win_installer != 1 {
                        return Some(false);
                    }
                    if let Some(loc) = read_reg_string(hchild, "InstallLocation") {
                        let norm_loc = normalize_win_path(&loc);
                        if !norm_loc.is_empty() {
                            return Some(norm_loc == target_dir);
                        }
                    }
                    if let Some(icon) = read_reg_string(hchild, "DisplayIcon") {
                        let icon_norm = normalize_win_path(&icon);
                        if !icon_norm.is_empty() && icon_norm.starts_with(&target_dir) {
                            return Some(true);
                        }
                    }
                    // WiX packages sometimes omit InstallLocation; accept if exe lives in Programs.
                    Some(
                        target_dir.contains("\\program files\\")
                            || target_dir.contains("\\appdata\\local\\programs\\"),
                    )
                })()
                .unwrap_or(false);

                unsafe {
                    RegCloseKey(hchild);
                }
                if is_match {
                    unsafe {
                        RegCloseKey(hparent);
                    }
                    return true;
                }
            }

            unsafe {
                RegCloseKey(hparent);
            }
        }
    }
    false
}

/// RAII wrapper ensuring WinHTTP handles are always closed on drop.
struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct ParsedUrl {
    host: String,
    port: u16,
    path_and_query: String,
    is_https: bool,
}

fn crack_url(url: &str) -> Result<ParsedUrl, String> {
    let url_w = to_wide_null(url);
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 2048];
    let mut extra_buf = vec![0u16; 1024];

    let mut comps: URL_COMPONENTS = unsafe { std::mem::zeroed() };
    comps.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
    comps.lpszHostName = host_buf.as_mut_ptr();
    comps.dwHostNameLength = host_buf.len() as u32;
    comps.lpszUrlPath = path_buf.as_mut_ptr();
    comps.dwUrlPathLength = path_buf.len() as u32;
    comps.lpszExtraInfo = extra_buf.as_mut_ptr();
    comps.dwExtraInfoLength = extra_buf.len() as u32;

    let ok = unsafe { WinHttpCrackUrl(url_w.as_ptr(), (url_w.len() - 1) as u32, 0, &mut comps) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("无法解析更新 URL ({url}), Win32 错误码={err}"));
    }

    let is_https = match comps.nScheme {
        WINHTTP_SCHEME_HTTPS => true,
        WINHTTP_SCHEME_HTTP => false,
        other => return Err(format!("不支持的协议类型 ({other})")),
    };

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let mut path_and_query = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    path_and_query.push_str(&extra);

    Ok(ParsedUrl {
        host,
        port: comps.nPort,
        path_and_query,
        is_https,
    })
}

fn open_winhttp_request(
    url: &str,
    connect_timeout_ms: i32,
    recv_timeout_ms: i32,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), String> {
    let parsed = crack_url(url)?;
    let agent_w = to_wide_null(USER_AGENT);
    let session = WinHttpHandle::new(unsafe {
        WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    })
    .ok_or_else(|| format!("初始化 WinHTTP 会话失败 (错误码={})", unsafe { GetLastError() }))?;

    unsafe {
        WinHttpSetTimeouts(
            session.as_ptr(),
            connect_timeout_ms,
            connect_timeout_ms,
            30_000,
            recv_timeout_ms,
        );
    }

    let host_w = to_wide_null(&parsed.host);
    let connect = WinHttpHandle::new(unsafe {
        WinHttpConnect(session.as_ptr(), host_w.as_ptr(), parsed.port, 0)
    })
    .ok_or_else(|| format!("连接服务器 {} 失败 (错误码={})", parsed.host, unsafe {
        GetLastError()
    }))?;

    let verb_w = to_wide_null("GET");
    let path_w = to_wide_null(&parsed.path_and_query);
    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    let request = WinHttpHandle::new(unsafe {
        WinHttpOpenRequest(
            connect.as_ptr(),
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    })
    .ok_or_else(|| format!("创建 HTTP 请求失败 (错误码={})", unsafe { GetLastError() }))?;

    // Allow HTTPS -> HTTPS redirects (GitHub Releases 302 -> objects.githubusercontent.com)
    // while strictly blocking HTTPS -> HTTP protocol downgrade.
    let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    unsafe {
        WinHttpSetOption(
            request.as_ptr(),
            WINHTTP_OPTION_REDIRECT_POLICY,
            &policy as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    let headers_w = to_wide_null("Accept: application/json, application/octet-stream, */*\r\n");
    let sent = unsafe {
        WinHttpSendRequest(
            request.as_ptr(),
            headers_w.as_ptr(),
            (headers_w.len() - 1) as u32,
            std::ptr::null(),
            0,
            0,
            0,
        )
    };
    if sent == 0 {
        return Err(format!(
            "发送请求失败，请检查网络/系统代理或镜像配置 (WinHTTP 错误码={})",
            unsafe { GetLastError() }
        ));
    }

    let recvd = unsafe { WinHttpReceiveResponse(request.as_ptr(), std::ptr::null_mut()) };
    if recvd == 0 {
        return Err(format!(
            "接收响应失败，请检查网络连接 (WinHTTP 错误码={})",
            unsafe { GetLastError() }
        ));
    }

    let mut status_code: u32 = 0;
    let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status_code as *mut u32 as *mut c_void,
            &mut status_len,
            std::ptr::null_mut(),
        );
    }

    let mut cl_buf = [0u16; 64];
    let mut cl_bytes: u32 = (cl_buf.len() * 2) as u32;
    let content_length = unsafe {
        if WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            cl_buf.as_mut_ptr() as *mut c_void,
            &mut cl_bytes,
            std::ptr::null_mut(),
        ) != 0
        {
            let count = (cl_bytes as usize) / 2;
            let text = String::from_utf16_lossy(&cl_buf[..count]);
            text.trim().trim_end_matches('\0').parse::<u64>().unwrap_or(0)
        } else {
            0
        }
    };

    Ok((session, connect, request, status_code, content_length))
}

fn winhttp_get_bytes(url: &str, timeout_ms: i32) -> Result<(u32, Vec<u8>), String> {
    let (_session, _connect, request, status_code, content_length) =
        open_winhttp_request(url, timeout_ms, timeout_ms)?;

    let mut out = Vec::with_capacity(content_length.min(4 * 1024 * 1024) as usize);
    let mut chunk = vec![0u8; 32 * 1024];
    loop {
        let mut avail: u32 = 0;
        let ok = unsafe { WinHttpQueryDataAvailable(request.as_ptr(), &mut avail) };
        if ok == 0 {
            return Err(format!("读取响应长度失败 (WinHTTP 错误码={})", unsafe {
                GetLastError()
            }));
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(chunk.len()) as u32;
        let mut read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(
                request.as_ptr(),
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read,
            )
        };
        if ok == 0 {
            return Err(format!("读取响应内容失败 (WinHTTP 错误码={})", unsafe {
                GetLastError()
            }));
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
        if out.len() > 8 * 1024 * 1024 {
            return Err("更新清单体积异常 (>8MB)，已中止读取".into());
        }
    }
    Ok((status_code, out))
}

/// Check GitHub Releases for a newer Windows version.
///
/// Primary path: zero-rate-limit `latest-windows.json` asset.
/// Fallback path (when latest release predates `latest-windows.json`): GitHub Releases REST API.
pub fn check_for_updates(mirror_prefix: &str) -> Result<UpdateCheckOutcome, String> {
    let current_ver = env!("CARGO_PKG_VERSION").to_string();
    let install_kind = detect_install_kind();
    let manifest_url = apply_mirror_prefix(MANIFEST_URL, mirror_prefix)?;

    match winhttp_get_bytes(&manifest_url, 12_000) {
        Ok((200, body)) => {
            let manifest: UpdateManifest = serde_json::from_slice(&body)
                .map_err(|e| format!("解析 latest-windows.json 失败: {e}"))?;
            if is_newer_version(&manifest.version, &current_ver) {
                let asset = select_asset_for_kind(&manifest, install_kind);
                return Ok(UpdateCheckOutcome::Available {
                    current_version: current_ver,
                    manifest,
                    install_kind,
                    asset,
                });
            }
            return Ok(UpdateCheckOutcome::UpToDate {
                current_version: current_ver,
                latest_tag: manifest.tag,
            });
        }
        Ok((404, _)) => {
            // Gracefully fall back to GitHub Releases API when the latest release
            // does not yet include `latest-windows.json` (e.g. v1.5.1).
        }
        Ok((code, _)) => {
            return Err(format!("拉取更新清单失败 (HTTP {code})，请稍后重试或检查镜像设置"));
        }
        Err(err) => {
            return Err(err);
        }
    }

    // Legacy fallback via GitHub Releases API (direct HTTPS, never through file mirror)
    let (status, body) = winhttp_get_bytes(GITHUB_API_LATEST_URL, 10_000)?;
    if status != 200 {
        return Err(format!(
            "拉取 GitHub Release 信息失败 (HTTP {status})，请稍后重试"
        ));
    }
    let val: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("解析 GitHub Release JSON 失败: {e}"))?;
    let tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "GitHub Release 响应缺少 tag_name".to_string())?
        .to_string();
    let ver = tag.trim_start_matches(['v', 'V']).to_string();
    if is_newer_version(&ver, &current_ver) {
        let notes = val
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(500)
            .collect::<String>();
        let manifest = UpdateManifest {
            schema_version: 1,
            version: ver,
            tag: tag.clone(),
            published_at: val
                .get("published_at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            release_url: val
                .get("html_url")
                .and_then(|v| v.as_str())
                .unwrap_or(GITHUB_RELEASES_URL)
                .to_string(),
            notes,
            assets: UpdateAssets::default(),
        };
        Ok(UpdateCheckOutcome::Available {
            current_version: current_ver,
            manifest,
            install_kind,
            asset: None,
        })
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current_version: current_ver,
            latest_tag: tag,
        })
    }
}

/// Returns the temporary download cache directory for a release version.
pub fn update_cache_dir(version: &str) -> PathBuf {
    let safe_ver: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    std::env::temp_dir()
        .join("ai-hil-debugger-update")
        .join(if safe_ver.is_empty() {
            "latest".to_string()
        } else {
            safe_ver
        })
}

/// Remove stale temporary update caches older than the currently running version.
pub fn cleanup_stale_update_cache() {
    let root = std::env::temp_dir().join("ai-hil-debugger-update");
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let current = env!("CARGO_PKG_VERSION");
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_newer_version(&name, current) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

/// Compute lowercase hex SHA-256 of any file on disk.
pub fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("打开校验文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("读取校验文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

/// Verify that `path` matches `expected_sha256` (case-insensitive 64-hex string).
pub fn verify_file_sha256(path: &Path, expected_sha256: &str) -> Result<String, String> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("更新清单中的 SHA-256 摘要格式无效，已中止安装".into());
    }
    let actual = compute_file_sha256(path)?;
    if actual != expected {
        return Err(format!(
            "SHA-256 完整性校验失败（文件可能损坏或被篡改）\n期望: {expected}\n实际: {actual}"
        ));
    }
    Ok(actual)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

/// Stream-download an update asset via WinHTTP with real-time progress, cancellation,
/// and mandatory SHA-256 verification before committing to final cache path.
pub fn download_and_verify_asset<F>(
    version: &str,
    install_kind: InstallKind,
    asset: &UpdateAsset,
    mirror_prefix: &str,
    cancel_flag: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<VerifiedDownload, String>
where
    F: FnMut(DownloadProgress),
{
    let expected_sha = asset.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("更新清单缺少合法的 SHA-256 校验值，拒绝下载执行".into());
    }

    let safe_name = Path::new(&asset.name)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "更新资产文件名非法".to_string())?;
    let cache_dir = update_cache_dir(version);
    fs::create_dir_all(&cache_dir).map_err(|e| format!("创建临时下载目录失败: {e}"))?;
    let final_path = cache_dir.join(safe_name);

    // Reuse an already-downloaded file if its SHA-256 already matches!
    if final_path.is_file() {
        if let Ok(actual) = verify_file_sha256(&final_path, &expected_sha) {
            let size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(asset.size);
            on_progress(DownloadProgress {
                downloaded_bytes: size,
                total_bytes: size,
                bytes_per_sec: 0.0,
            });
            return Ok(VerifiedDownload {
                version: version.to_string(),
                install_kind,
                file_path: final_path,
                sha256: actual,
                size,
            });
        }
        let _ = fs::remove_file(&final_path);
    }

    let download_url = apply_mirror_prefix(&asset.url, mirror_prefix)?;
    let (_session, _connect, request, status_code, content_length) =
        open_winhttp_request(&download_url, 15_000, 60_000)?;
    if status_code != 200 {
        return Err(format!("下载更新包失败 (HTTP {status_code})"));
    }

    let total_bytes = if content_length > 0 {
        content_length
    } else {
        asset.size
    };

    let part_path = cache_dir.join(format!("{safe_name}.part"));
    let mut file = File::create(&part_path).map_err(|e| format!("创建临时下载文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let started = Instant::now();
    let mut last_report = Instant::now() - Duration::from_millis(200);

    loop {
        if cancel_flag.load(Ordering::Acquire) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("已取消下载".into());
        }

        let mut avail: u32 = 0;
        let ok = unsafe { WinHttpQueryDataAvailable(request.as_ptr(), &mut avail) };
        if ok == 0 {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("下载中断 (WinHTTP 错误码={})", unsafe {
                GetLastError()
            }));
        }
        if avail == 0 {
            break;
        }

        let to_read = (avail as usize).min(chunk.len()) as u32;
        let mut read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(
                request.as_ptr(),
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read,
            )
        };
        if ok == 0 {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("读取下载流失败 (WinHTTP 错误码={})", unsafe {
                GetLastError()
            }));
        }
        if read == 0 {
            break;
        }

        let slice = &chunk[..read as usize];
        file.write_all(slice)
            .map_err(|e| format!("写入临时安装包失败: {e}"))?;
        hasher.update(slice);
        downloaded += read as u64;

        if last_report.elapsed() >= Duration::from_millis(120) {
            let elapsed = started.elapsed().as_secs_f64().max(0.05);
            on_progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: total_bytes.max(downloaded),
                bytes_per_sec: downloaded as f64 / elapsed,
            });
            last_report = Instant::now();
        }
    }

    file.flush().map_err(|e| format!("刷新临时文件失败: {e}"))?;
    drop(file);

    let actual_sha = hex_encode(&hasher.finalize());
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 校验失败，已自动清理损坏文件\n期望: {expected_sha}\n实际: {actual_sha}"
        ));
    }

    fs::rename(&part_path, &final_path).map_err(|e| format!("保存安装包失败: {e}"))?;

    let elapsed = started.elapsed().as_secs_f64().max(0.05);
    on_progress(DownloadProgress {
        downloaded_bytes: downloaded,
        total_bytes: downloaded,
        bytes_per_sec: downloaded as f64 / elapsed,
    });

    Ok(VerifiedDownload {
        version: version.to_string(),
        install_kind,
        file_path: final_path,
        sha256: actual_sha,
        size: downloaded,
    })
}

/// Safely extract a portable ZIP archive into `staging_dir` (rejecting zip-slip paths)
/// and return the directory containing the portable executable (`AI-HIL-Debugger.exe`).
pub fn extract_portable_zip(zip_path: &Path, staging_dir: &Path) -> Result<PathBuf, String> {
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(staging_dir);
    }
    fs::create_dir_all(staging_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

    let file = File::open(zip_path).map_err(|e| format!("打开便携版 ZIP 失败: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("解析便携版 ZIP 失败: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err(format!("安全拒绝：ZIP 包含非法路径 ({})", entry.name()));
        };
        if rel_path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err(format!("安全拒绝：ZIP 存在路径穿越 ({})", entry.name()));
        }

        let out_path = staging_dir.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败: {e}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
            }
            let mut out_file =
                File::create(&out_path).map_err(|e| format!("解压文件失败: {e}"))?;
            io::copy(&mut entry, &mut out_file).map_err(|e| format!("写入解压文件失败: {e}"))?;
        }
    }

    // Locate the root folder containing `AI-HIL-Debugger.exe` (either staging root or 1 level nested).
    if staging_dir.join("AI-HIL-Debugger.exe").is_file() {
        return Ok(staging_dir.to_path_buf());
    }
    let mut top_dirs = Vec::new();
    if let Ok(entries) = fs::read_dir(staging_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.join("AI-HIL-Debugger.exe").is_file() {
                    return Ok(p);
                }
                top_dirs.push(p);
            }
        }
    }
    Err(format!(
        "便携版压缩包内未找到 AI-HIL-Debugger.exe (已扫描 {} 个顶层目录)",
        top_dirs.len()
    ))
}

/// Build the detached Windows batch helper script for atomic Portable ZIP replacement & relaunch.
pub fn build_portable_update_script(
    pid: u32,
    source_dir: &Path,
    target_dir: &Path,
    relaunch_exe: &Path,
    staging_root: &Path,
    zip_path: &Path,
) -> String {
    let src = source_dir.to_string_lossy();
    let dst = target_dir.to_string_lossy();
    let exe = relaunch_exe.to_string_lossy();
    let stage = staging_root.to_string_lossy();
    let zip = zip_path.to_string_lossy();

    format!(
        "@echo off\r\n\
chcp 65001 >nul\r\n\
setlocal\r\n\
set \"PID={pid}\"\r\n\
set \"SRC={src}\"\r\n\
set \"DST={dst}\"\r\n\
set \"EXE={exe}\"\r\n\
set \"STAGE={stage}\"\r\n\
set \"ZIP={zip}\"\r\n\
set /a RETRIES=0\r\n\
:wait_loop\r\n\
tasklist /FI \"PID eq %PID%\" /NH 2>nul | findstr /R /C:\"\\<%PID%\\>\" >nul\r\n\
if errorlevel 1 goto do_copy\r\n\
set /a RETRIES+=1\r\n\
if %RETRIES% GEQ 30 goto do_copy\r\n\
timeout /t 1 /nobreak >nul\r\n\
goto wait_loop\r\n\
:do_copy\r\n\
robocopy \"%SRC%\" \"%DST%\" /E /R:8 /W:1 /NFL /NDL /NJH /NJS /NP >nul\r\n\
if %ERRORLEVEL% GEQ 8 goto cleanup\r\n\
start \"\" /D \"%DST%\" \"%EXE%\"\r\n\
:cleanup\r\n\
rmdir /s /q \"%STAGE%\" 2>nul\r\n\
del /f /q \"%ZIP%\" 2>nul\r\n\
(goto) 2>nul & del /f /q \"%~f0\"\r\n"
    )
}

fn shell_execute_open(file: &Path, params: Option<&str>) -> Result<(), String> {
    let verb_w = to_wide_null("open");
    let file_w = to_wide_null(&file.to_string_lossy());
    let params_w = params.map(to_wide_null);
    let dir_w = file.parent().map(|p| to_wide_null(&p.to_string_lossy()));

    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w
                .as_ref()
                .map(|v| v.as_ptr())
                .unwrap_or(std::ptr::null()),
            dir_w.as_ref().map(|v| v.as_ptr()).unwrap_or(std::ptr::null()),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        return Err(format!(
            "启动安装程序失败 (ShellExecuteW 返回码={})",
            res as isize
        ));
    }
    Ok(())
}

/// Launch the verified update according to the detected Windows installation type.
///
/// Caller MUST invoke `backend.shutdown()` immediately before (or right around) calling
/// this function and then quit the GPUI app cleanly so executables are unlocked on disk.
pub fn launch_verified_update(download: &VerifiedDownload) -> Result<(), String> {
    if !download.file_path.is_file() {
        return Err("已下载的更新文件不存在，请重新下载".into());
    }
    // Double-check SHA-256 right before execution to guard against TOCTOU corruption.
    verify_file_sha256(&download.file_path, &download.sha256)?;

    match download.install_kind {
        InstallKind::Nsis => {
            // Interactive NSIS wizard: lets user confirm scope/directory/UAC and auto-relaunch.
            shell_execute_open(&download.file_path, None)
        }
        InstallKind::Msi => {
            let msiexec = std::env::var_os("SystemRoot")
                .map(|r| PathBuf::from(r).join("System32").join("msiexec.exe"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("msiexec.exe"));
            let params = format!("/i \"{}\" /passive", download.file_path.to_string_lossy());
            shell_execute_open(&msiexec, Some(&params))
        }
        InstallKind::PortableZip => {
            let current_exe = std::env::current_exe()
                .map_err(|e| format!("获取当前可执行文件路径失败: {e}"))?;
            let app_dir = current_exe
                .parent()
                .ok_or_else(|| "无法定位便携版安装目录".to_string())?;
            let cache_dir = update_cache_dir(&download.version);
            let staging_root = cache_dir.join("staging");
            let source_dir = extract_portable_zip(&download.file_path, &staging_root)?;

            // Relaunch `AI-HIL-Debugger.exe` inside the portable directory.
            let relaunch_exe = if source_dir.join("AI-HIL-Debugger.exe").is_file() {
                app_dir.join("AI-HIL-Debugger.exe")
            } else {
                current_exe.clone()
            };

            let script_content = build_portable_update_script(
                std::process::id(),
                &source_dir,
                app_dir,
                &relaunch_exe,
                &staging_root,
                &download.file_path,
            );
            let script_path = cache_dir.join("apply-portable-update.cmd");
            fs::write(&script_path, script_content.as_bytes())
                .map_err(|e| format!("写入便携版更新脚本失败: {e}"))?;

            let mut cmd = std::process::Command::new("cmd.exe");
            cmd.args(["/C", &script_path.to_string_lossy()]);
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
            cmd.spawn()
                .map_err(|e| format!("启动便携版更新器失败: {e}"))?;
            Ok(())
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.0} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prefixes_and_prerelease() {
        assert_eq!(parse_semver_tuple("v1.5.2"), Some((1, 5, 2)));
        assert_eq!(parse_semver_tuple("1.10.0-beta.1"), Some((1, 10, 0)));
        assert!(is_newer_version("v1.5.2", "1.5.1"));
        assert!(is_newer_version("2.0.0", "1.9.9"));
        assert!(!is_newer_version("v1.5.1", "1.5.1"));
        assert!(!is_newer_version("v1.4.9", "1.5.1"));
    }

    #[test]
    fn mirror_prefix_enforces_https_and_formats_correctly() {
        let direct = apply_mirror_prefix(MANIFEST_URL, "").expect("official url allowed");
        assert_eq!(direct, MANIFEST_URL);

        // Reject untrusted host when mirror is empty
        assert!(apply_mirror_prefix("https://evil.example.com/setup.exe", "").is_err());
        assert!(apply_mirror_prefix("http://github.com/ZenghuiJIA/ingchips_debug_tools/a", "").is_err());

        // Mirror prefix without trailing slash
        let mirrored = apply_mirror_prefix(MANIFEST_URL, "https://ghfast.top").unwrap();
        assert_eq!(mirrored, format!("https://ghfast.top/{MANIFEST_URL}"));

        // Mirror prefix with trailing slash
        let mirrored2 = apply_mirror_prefix(MANIFEST_URL, "https://gh-proxy.com/").unwrap();
        assert_eq!(mirrored2, format!("https://gh-proxy.com/{MANIFEST_URL}"));

        // Template mirror with {url}
        let templ = apply_mirror_prefix(MANIFEST_URL, "https://proxy.corp.local/?target={url}")
            .unwrap();
        assert_eq!(templ, format!("https://proxy.corp.local/?target={MANIFEST_URL}"));

        // Non-HTTPS remote mirror rejected
        assert!(apply_mirror_prefix(MANIFEST_URL, "http://insecure.example.com/").is_err());
        // Localhost HTTP allowed for tests
        assert!(apply_mirror_prefix(MANIFEST_URL, "http://127.0.0.1:8080/").is_ok());
    }

    #[test]
    fn install_kind_detection_covers_nsis_msi_and_portable() {
        let tmp = std::env::temp_dir().join(format!(
            "ai_hil_upd_detect_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // 1. Portable ZIP executable name
        let portable_exe = tmp.join("AI-HIL-Debugger.exe");
        assert_eq!(
            detect_install_kind_for(&portable_exe, false),
            InstallKind::PortableZip
        );
        // Even if MSI is registered elsewhere, AI-HIL-Debugger.exe without uninstall.exe is portable
        assert_eq!(
            detect_install_kind_for(&portable_exe, true),
            InstallKind::PortableZip
        );

        // 2. MSI when registry matches and no uninstall.exe
        let installed_exe = tmp.join("ai-hil-debugger-gpui.exe");
        assert_eq!(
            detect_install_kind_for(&installed_exe, true),
            InstallKind::Msi
        );

        // 3. Program Files fallback without uninstall.exe -> MSI (use synthetic path to avoid real install)
        let pf_exe = PathBuf::from(
            r"C:\Program Files\AI-HIL-Debugger-UnitTest-MsiOnly\ai-hil-debugger-gpui.exe",
        );
        assert_eq!(detect_install_kind_for(&pf_exe, false), InstallKind::Msi);

        // 4. NSIS when uninstall.exe exists alongside executable
        fs::write(tmp.join("uninstall.exe"), b"nsis").unwrap();
        assert_eq!(
            detect_install_kind_for(&installed_exe, false),
            InstallKind::Nsis
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn manifest_deserialization_and_asset_selection_works() {
        let json = r#"{
            "schema_version": 1,
            "version": "1.6.0",
            "tag": "v1.6.0",
            "published_at": "2026-12-20T12:00:00Z",
            "release_url": "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/tag/v1.6.0",
            "notes": "- Windows 自动更新\n- 性能优化",
            "assets": {
                "nsis": {
                    "name": "ai-hil-debugger-gpui_1.6.0_x64-setup.exe",
                    "url": "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/download/v1.6.0/ai-hil-debugger-gpui_1.6.0_x64-setup.exe",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size": 40000000
                },
                "msi": {
                    "name": "ai-hil-debugger-gpui_1.6.0_x64_en-US.msi",
                    "url": "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/download/v1.6.0/ai-hil-debugger-gpui_1.6.0_x64_en-US.msi",
                    "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "size": 41000000
                },
                "portable_zip": {
                    "name": "AI-HIL-Debugger-GPUI-v1.6.0-windows-x64.zip",
                    "url": "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases/download/v1.6.0/AI-HIL-Debugger-GPUI-v1.6.0-windows-x64.zip",
                    "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                    "size": 42000000
                }
            }
        }"#;
        let m: UpdateManifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.version, "1.6.0");
        assert_eq!(
            select_asset_for_kind(&m, InstallKind::Nsis).unwrap().name,
            "ai-hil-debugger-gpui_1.6.0_x64-setup.exe"
        );
        assert_eq!(
            select_asset_for_kind(&m, InstallKind::Msi).unwrap().name,
            "ai-hil-debugger-gpui_1.6.0_x64_en-US.msi"
        );
        assert_eq!(
            select_asset_for_kind(&m, InstallKind::PortableZip)
                .unwrap()
                .name,
            "AI-HIL-Debugger-GPUI-v1.6.0-windows-x64.zip"
        );
    }

    #[test]
    fn sha256_verification_and_portable_zip_extraction_work() {
        let tmp = std::env::temp_dir().join(format!(
            "ai_hil_upd_zip_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let zip_path = tmp.join("portable.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("AI-HIL-Debugger-GPUI-v1.6.0-windows-x64/AI-HIL-Debugger.exe", opts)
                .unwrap();
            zw.write_all(b"MZ-fake-exe").unwrap();
            zw.start_file("AI-HIL-Debugger-GPUI-v1.6.0-windows-x64/bin/hil-native.exe", opts)
                .unwrap();
            zw.write_all(b"MZ-sidecar").unwrap();
            zw.finish().unwrap();
        }

        let digest = compute_file_sha256(&zip_path).unwrap();
        assert_eq!(digest.len(), 64);
        assert!(verify_file_sha256(&zip_path, &digest.to_uppercase()).is_ok());
        assert!(verify_file_sha256(
            &zip_path,
            "0000000000000000000000000000000000000000000000000000000000000000"
        )
        .is_err());

        let staging = tmp.join("staging");
        let extracted_root = extract_portable_zip(&zip_path, &staging).unwrap();
        assert!(extracted_root.join("AI-HIL-Debugger.exe").is_file());
        assert!(extracted_root.join("bin").join("hil-native.exe").is_file());

        let script = build_portable_update_script(
            12345,
            &extracted_root,
            &tmp,
            &tmp.join("AI-HIL-Debugger.exe"),
            &staging,
            &zip_path,
        );
        assert!(script.contains("set \"PID=12345\""));
        assert!(script.contains("robocopy"));
        assert!(script.contains("AI-HIL-Debugger.exe"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
