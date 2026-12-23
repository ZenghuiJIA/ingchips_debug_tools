use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, px, relative, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    AppConfig, BackendEvent, DesktopBackend, ProbeSummary, SwdFlashOptions, WorkspaceContext,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const MAX_VIEW_LOGS: usize = 500;
const ERASE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) const TARGET_MCUS: [(&str, u32); 8] = [
    ("ing9188xx", 0x0200_0000),
    ("ing9168xx", 0x0200_0000),
    ("ing20xx", 0x0200_0000),
    ("ing926xx", 0x0200_0000),
    ("stm32f4xx", 0x0800_0000),
    ("stm32g4xx", 0x0800_0000),
    ("nrf52840", 0x0000_0000),
    ("cortex_m", 0x0800_0000),
];
const SWD_CLOCK_KHZ: [u32; 4] = [100, 1000, 4000, 10000];

/// Strictly parse a hexadecimal address input (accepting `0x02000000` or `02000000` with `_` separators).
/// Never falls back silently on invalid input and never misinterprets 8-digit hex like `08004000` as decimal!
pub(crate) fn parse_hex_addr_strict(raw: &str, default_addr: u32) -> Result<u32, String> {
    let trimmed = raw.trim().replace('_', "");
    if trimmed.is_empty() {
        return Ok(default_addr);
    }
    let clean = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(&trimmed);
    u32::from_str_radix(clean, 16)
        .map_err(|_| format!("非法十六进制基址 `{}`（示例: 0x02000000）", raw.trim()))
}

/// Parse flexible readout byte length (`4096`, `16K`, `64KB`, `0x10000`), bounded to `16..=4 MiB`.
pub(crate) fn parse_readout_length(raw: &str) -> Result<usize, String> {
    let s = raw.trim().replace('_', "").to_ascii_uppercase();
    if s.is_empty() {
        return Ok(4096);
    }
    let len = if let Some(hex_s) = s.strip_prefix("0X") {
        usize::from_str_radix(hex_s, 16)
            .map_err(|_| format!("非法十六进制长度 `{}`", raw.trim()))?
    } else if let Some(kb_s) = s.strip_suffix("KB").or_else(|| s.strip_suffix('K')) {
        let kb = kb_s
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("非法 KB 长度 `{}`", raw.trim()))?;
        kb.saturating_mul(1024)
    } else if let Some(mb_s) = s.strip_suffix("MB").or_else(|| s.strip_suffix('M')) {
        let mb = mb_s
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("非法 MB 长度 `{}`", raw.trim()))?;
        mb.saturating_mul(1024 * 1024)
    } else {
        s.parse::<usize>()
            .map_err(|_| format!("非法字节长度 `{}`（示例: 4096 / 64K / 0x10000）", raw.trim()))?
    };
    if !(16..=4 * 1024 * 1024).contains(&len) {
        return Err(format!("读出长度 {} 超出安全范围 (16 B ..= 4 MiB)", len));
    }
    Ok(len)
}

pub struct PyocdFlasherView {
    backend: DesktopBackend,
    probe_list: Vec<ProbeSummary>,
    selected_probe_idx: usize,
    firmware_input: Entity<InputState>,
    bin_base_input: Entity<InputState>,
    readout_len_input: Entity<InputState>,
    pack_path: Option<String>,
    target_idx: usize,
    swd_clock_idx: usize,
    after_flash_idx: usize, // 0=reset, 1=halt, 2=none
    verify_after_flash: bool,
    watch_auto_flash: bool,
    last_watched_sig: Option<(Option<SystemTime>, u64)>,
    is_busy: bool,
    confirm_erase_at: Option<Instant>,
    flash_progress: Option<(f32, String)>,
    live_progress_sink: Arc<Mutex<Option<(f32, String)>>>,
    recent_files: Vec<String>,
    probe_select: Entity<SelectState<Vec<String>>>,
    last_probe_items: Vec<String>,
    target_select: Entity<SelectState<Vec<String>>>,
    clock_select: Entity<SelectState<Vec<String>>>,
    after_flash_select: Entity<SelectState<Vec<String>>>,
    logs: Vec<String>,
    _event_sub_id: u64,
    _subscriptions: Vec<Subscription>,
}

impl Drop for PyocdFlasherView {
    fn drop(&mut self) {
        self.backend.events.unsubscribe(self._event_sub_id);
    }
}

impl PyocdFlasherView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = backend.config.get();
        let ws = backend.workspace.snapshot();
        let recent_files = cfg.recent_firmware_files.clone();
        let default_fw = ws
            .elf_path
            .as_ref()
            .map(|p| p.display().to_string())
            .or_else(|| recent_files.first().cloned())
            .unwrap_or_default();

        let target_idx = TARGET_MCUS
            .iter()
            .position(|(t, _)| t.eq_ignore_ascii_case(&ws.target_mcu))
            .unwrap_or(0);
        let swd_clock_idx = SWD_CLOCK_KHZ
            .iter()
            .position(|&k| k == ws.swd_clock_khz)
            .unwrap_or(2);
        let pack_path = ws.pack_path.map(|p| p.display().to_string());

        let firmware_input = cx.new(|cx| {
            let inp = InputState::new(window, cx).placeholder(loc_text(
                "选择固件、拖入窗口或粘贴路径 (.bin / .hex / .elf / .axf)...",
                "選擇韌體、拖入視窗或貼上路徑 (.bin / .hex / .elf / .axf)...",
                "Pick firmware, drag & drop, or paste path (.bin / .hex / .elf / .axf)...",
            ));
            if default_fw.is_empty() {
                inp
            } else {
                inp.default_value(default_fw)
            }
        });
        let bin_base_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(loc_text("十六进制基址 (默认按芯片)", "十六進位基址 (預設按晶片)", "Hex Base Addr"))
        });
        let readout_len_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("16K")
                .placeholder(loc_text("读出长度 (如 4K / 64K)", "讀出長度 (如 4K / 64K)", "Readout Size (e.g. 16K)"))
        });

        let init_probe_items: Vec<String> = vec!["自动探针".into()];
        let probe_select = cx.new(|cx| {
            SelectState::new(
                init_probe_items.clone(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let target_items: Vec<String> = TARGET_MCUS.iter().map(|(s, _)| (*s).to_string()).collect();
        let target_select = cx.new(|cx| {
            SelectState::new(
                target_items,
                Some(IndexPath::default().row(target_idx)),
                window,
                cx,
            )
        });
        let clock_items: Vec<String> = vec![
            "100 kHz".into(),
            "1 MHz".into(),
            "4 MHz".into(),
            "10 MHz".into(),
        ];
        let clock_select = cx.new(|cx| {
            SelectState::new(
                clock_items,
                Some(IndexPath::default().row(swd_clock_idx)),
                window,
                cx,
            )
        });
        let after_items: Vec<String> = vec![
            "烧后: 复位".into(),
            "烧后: 挂起".into(),
            "烧后: 保持".into(),
        ];
        let after_flash_select = cx.new(|cx| {
            SelectState::new(after_items, Some(IndexPath::default().row(0)), window, cx)
        });

        let p_sub = cx.subscribe_in(
            &probe_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = this
                        .probe_list
                        .iter()
                        .position(|p| format!("{} [{}]", p.identifier, p.probe_id()) == chosen.as_str())
                    {
                        this.selected_probe_idx = pos;
                        let id = this.probe_list[pos].probe_id();
                        this.backend.workspace.set_selected_probe_id(Some(id));
                        cx.notify();
                    }
                }
            },
        );
        let af_sub = cx.subscribe_in(
            &after_flash_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.after_flash_idx = match chosen.as_str() {
                        "烧后: 挂起" => 1,
                        "烧后: 保持" => 2,
                        _ => 0,
                    };
                    cx.notify();
                }
            },
        );

        let t_sub = cx.subscribe_in(
            &target_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = TARGET_MCUS.iter().position(|(t, _)| *t == chosen.as_str()) {
                        this.target_idx = pos;
                        this.backend.workspace.set_target_mcu(chosen.clone());
                    }
                    cx.notify();
                }
            },
        );
        let c_sub = cx.subscribe_in(
            &clock_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.swd_clock_idx = match chosen.as_str() {
                        "100 kHz" => 0,
                        "1 MHz" => 1,
                        "4 MHz" => 2,
                        _ => 3,
                    };
                    let khz = SWD_CLOCK_KHZ[this.swd_clock_idx];
                    this.backend.workspace.set_swd_clock_khz(khz);
                    cx.notify();
                }
            },
        );

        let live_progress_sink: Arc<Mutex<Option<(f32, String)>>> = Arc::new(Mutex::new(None));
        let prog_ref = Arc::clone(&live_progress_sink);
        let ws_dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ws_dirty_ref = Arc::clone(&ws_dirty);
        let event_sub_id = backend.events.subscribe(move |ev| match ev {
            BackendEvent::IngFlashProgress(p) => {
                let frac = (p.percentage / 100.0).clamp(0.02, 1.0);
                let stage = if p.message.trim().is_empty() {
                    p.stage.clone()
                } else {
                    format!("{}: {}", p.stage, p.message)
                };
                *prog_ref.lock().unwrap() = Some((frac, stage));
            }
            BackendEvent::WorkspaceChanged => {
                ws_dirty_ref.store(true, std::sync::atomic::Ordering::Release);
            }
            _ => {}
        });

        // Poll streaming progress & WorkspaceContext changes + Erase confirm timeout
        let prog_poll = Arc::clone(&live_progress_sink);
        cx.spawn(async move |view, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let next_prog = prog_poll.lock().unwrap().take();
            let sync_ws = ws_dirty.swap(false, std::sync::atomic::Ordering::AcqRel);
            let alive = view
                .update(cx, |v, cx| {
                    let mut changed = false;
                    if let Some(p) = next_prog {
                        if v.is_busy {
                            v.flash_progress = Some(p);
                            changed = true;
                        }
                    }
                    if let Some(t0) = v.confirm_erase_at {
                        if t0.elapsed() >= ERASE_CONFIRM_TIMEOUT {
                            v.confirm_erase_at = None;
                            changed = true;
                        }
                    }
                    if sync_ws {
                        let snap = v.backend.workspace.snapshot();
                        if let Some(pos) = TARGET_MCUS
                            .iter()
                            .position(|(t, _)| t.eq_ignore_ascii_case(&snap.target_mcu))
                        {
                            if v.target_idx != pos {
                                v.target_idx = pos;
                                changed = true;
                            }
                        }
                        if let Some(cpos) =
                            SWD_CLOCK_KHZ.iter().position(|&k| k == snap.swd_clock_khz)
                        {
                            if v.swd_clock_idx != cpos {
                                v.swd_clock_idx = cpos;
                                changed = true;
                            }
                        }
                        let ws_pack = snap.pack_path.map(|p| p.display().to_string());
                        if v.pack_path != ws_pack {
                            v.pack_path = ws_pack;
                            changed = true;
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        })
        .detach();

        // Anti-Brick Watch & Auto-Flash loop: requires non-zero file size & 500ms settle stability!
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let watch_info = view
                .update(cx, |v, cx| {
                    if !v.watch_auto_flash || v.is_busy {
                        return None;
                    }
                    let path = v.firmware_input.read(cx).value().trim().to_string();
                    if path.is_empty() {
                        return None;
                    }
                    Some((path, v.last_watched_sig))
                })
                .ok()
                .flatten();
            let Some((path, prev_sig)) = watch_info else {
                continue;
            };
            let settled_sig = cx
                .background_executor()
                .spawn(async move {
                    let p = Path::new(&path);
                    let meta = std::fs::metadata(p).ok()?;
                    if !meta.is_file() || meta.len() == 0 {
                        return None;
                    }
                    let sig = (meta.modified().ok(), meta.len());
                    if prev_sig.is_some() && prev_sig != Some(sig) {
                        // Wait until compiler/linker finishes writing (500ms stable size & mtime)
                        if !WorkspaceContext::wait_for_file_stability(
                            p,
                            Duration::from_millis(500),
                            Duration::from_secs(6),
                        ) {
                            return None;
                        }
                        let final_meta = std::fs::metadata(p).ok()?;
                        if final_meta.len() == 0 {
                            return None;
                        }
                        return Some(((final_meta.modified().ok(), final_meta.len()), true));
                    }
                    Some((sig, false))
                })
                .await;
            if let Some((new_sig, trigger_flash)) = settled_sig {
                let _ = view.update(cx, |v, cx| {
                    v.last_watched_sig = Some(new_sig);
                    if trigger_flash && v.watch_auto_flash && !v.is_busy {
                        v.push_log(format!(
                            "[AUTO-FLASH] 固件写入已稳定 ({} B, 500ms 防抖校验通过)，自动触发烧录...",
                            new_sig.1
                        ));
                        v.start_flash(cx);
                    }
                });
            }
        })
        .detach();

        Self {
            backend,
            probe_list: Vec::new(),
            selected_probe_idx: 0,
            firmware_input,
            bin_base_input,
            readout_len_input,
            pack_path,
            target_idx,
            swd_clock_idx,
            after_flash_idx: 0,
            verify_after_flash: true,
            watch_auto_flash: false,
            last_watched_sig: None,
            is_busy: false,
            confirm_erase_at: None,
            flash_progress: None,
            live_progress_sink,
            recent_files,
            probe_select,
            last_probe_items: init_probe_items,
            target_select,
            clock_select,
            after_flash_select,
            logs: vec![loc_text(
                "[SWD] 就绪 — 已接入全局板级上下文、500ms 文件防抖自动烧录、全镜像 CRC32 静态回读校验与可配长度读出。",
                "[SWD] 就緒 — 已接入全域板級上下文、500ms 檔案防抖自動燒錄、全映像 CRC32 靜態回讀校驗與可配長度讀出。",
                "[SWD] Ready — Shared board context, 500ms anti-brick auto-flash guard, full-image CRC32 verify & custom readout.",
            )
            .into()],
            _event_sub_id: event_sub_id,
            _subscriptions: vec![p_sub, af_sub, t_sub, c_sub],
        }
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > MAX_VIEW_LOGS {
            let drop_n = self.logs.len() - MAX_VIEW_LOGS;
            self.logs.drain(..drop_n);
        }
    }

    fn clear_erase_confirm(&mut self) {
        self.confirm_erase_at = None;
    }

    fn is_erase_confirm_armed(&self) -> bool {
        self.confirm_erase_at
            .map(|t| t.elapsed() < ERASE_CONFIRM_TIMEOUT)
            .unwrap_or(false)
    }

    fn current_flash_options(&self) -> SwdFlashOptions {
        let (target, _) = TARGET_MCUS[self.target_idx % TARGET_MCUS.len()];
        let swd_khz = SWD_CLOCK_KHZ[self.swd_clock_idx % SWD_CLOCK_KHZ.len()];
        let probe_id = self
            .probe_list
            .get(self.selected_probe_idx)
            .map(|p| p.probe_id())
            .or_else(|| self.backend.workspace.selected_probe_id());
        let after = match self.after_flash_idx % 3 {
            1 => "halt",
            2 => "none",
            _ => "reset",
        };
        SwdFlashOptions {
            probe_id,
            target_override: Some(target.to_string()),
            swd_khz: Some(swd_khz),
            pack_path: self.pack_path.clone(),
            after_flash: Some(after.into()),
            base_address: None,
        }
    }

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        if !cfg.recent_firmware_files.is_empty() {
            self.recent_files = cfg.recent_firmware_files.clone();
        }
        if let Some(pos) = TARGET_MCUS
            .iter()
            .position(|(t, _)| t.eq_ignore_ascii_case(&cfg.default_target_mcu))
        {
            self.target_idx = pos;
        }
        cx.notify();
    }

    pub fn load_firmware_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.clear_erase_confirm();
        self.firmware_input
            .update(cx, |st, cx| st.set_value(trimmed.to_string(), window, cx));
        self.last_watched_sig = std::fs::metadata(trimmed)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        self.record_recent_file(trimmed);
        // Share ELF/AXF path across all views via WorkspaceContext!
        let low = trimmed.to_ascii_lowercase();
        if low.ends_with(".elf") || low.ends_with(".axf") || low.ends_with(".out") {
            self.backend
                .workspace
                .set_elf_path(Some(PathBuf::from(trimmed)));
        }
        self.push_log(format!("[FILE] 已载入固件: {}", trimmed));
        self.backend.notify_info(format!("Firmware: {}", trimmed));
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_exercise_flasher(&mut self, cx: &mut Context<Self>) -> (bool, bool, bool) {
        let addr_ok = parse_hex_addr_strict("0x02004000", 0) == Ok(0x0200_4000)
            && parse_hex_addr_strict("not_hex", 0).is_err();
        let len_ok = parse_readout_length("64KB") == Ok(64 * 1024)
            && parse_readout_length("0x1000") == Ok(0x1000)
            && parse_readout_length("0").is_err();
        let opts = self.current_flash_options();
        let opts_ok = opts.swd_khz.unwrap_or(0) >= 100;
        self.confirm_erase_at = Some(Instant::now());
        assert!(self.is_erase_confirm_armed());
        self.clear_erase_confirm();
        assert!(!self.is_erase_confirm_armed());
        cx.notify();
        (addr_ok, len_ok, opts_ok)
    }

    fn record_recent_file(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != trimmed);
        self.recent_files.insert(0, trimmed.to_string());
        if self.recent_files.len() > 8 {
            self.recent_files.truncate(8);
        }
        let owned = trimmed.to_string();
        self.backend.config.update(|cfg| cfg.push_recent_firmware(&owned));
    }

    fn start_flash(&mut self, cx: &mut Context<Self>) {
        self.clear_erase_confirm();
        let path = self.firmware_input.read(cx).value().trim().to_string();
        if path.is_empty() {
            self.push_log("[WARN] 请先选择或输入固件文件路径 (.bin/.hex/.elf/.axf)".into());
            self.backend
                .notify_warn(loc_text("请先选择固件文件", "請先選擇韌體檔案", "Please select a firmware file"));
            cx.notify();
            return;
        }
        if self.is_busy {
            self.backend.notify_warn(loc_text(
                "当前已有 SWD 任务正在执行",
                "目前已有 SWD 任務正在執行",
                "An SWD operation is already in progress",
            ));
            return;
        }
        let low_path = path.to_ascii_lowercase();
        if low_path.ends_with(".elf") || low_path.ends_with(".axf") || low_path.ends_with(".out") {
            self.backend
                .workspace
                .set_elf_path(Some(PathBuf::from(&path)));
        }
        self.record_recent_file(&path);
        let (_, default_base) = TARGET_MCUS[self.target_idx % TARGET_MCUS.len()];
        let base_raw = self.bin_base_input.read(cx).value().to_string();
        let eff_base = match parse_hex_addr_strict(&base_raw, default_base) {
            Ok(a) => a,
            Err(e) => {
                self.backend.notify_error(e);
                return;
            }
        };

        let mut opts = self.current_flash_options();
        let is_bin = low_path.ends_with(".bin");
        if is_bin {
            opts.base_address = Some(eff_base);
        }
        let verify = self.verify_after_flash;
        let requested_after = opts.after_flash.clone().unwrap_or_else(|| "reset".into());

        let backend = self.backend.clone();
        self.is_busy = true;
        self.flash_progress = Some((
            0.15,
            format!(
                "1/2: SWD ({}) 下载中...",
                opts.target_override.as_deref().unwrap_or("ing9188xx")
            ),
        ));
        self.push_log(format!(
            "[FLASH] 开始烧录: {} | target={} | base=0x{:08X} | clock={} kHz | after={} | probe={} | Verify={}",
            path,
            opts.target_override.as_deref().unwrap_or("auto"),
            eff_base,
            opts.swd_khz.unwrap_or(4000),
            requested_after,
            opts.probe_id.as_deref().unwrap_or("auto"),
            verify
        ));
        cx.notify();

        let prog_sink = Arc::clone(&self.live_progress_sink);
        cx.spawn(async move |view, cx| {
            let path_c = path.clone();
            let backend_c = backend.clone();
            let res: Result<(String, String), String> = cx
                .background_executor()
                .spawn(async move {
                    // Single outer RAII exclusive guard covers Flash + Full CRC32 Verify + Final Reset!
                    let _exclusive = backend_c
                        .debug_probe
                        .enter_exclusive_operation("SWD 固件烧录与全量回读校验中");

                    // Hold MCU halted after programming while running static Flash readback verification
                    // so boot code cannot modify Flash/NVRAM or disable SWD pins before verify completes!
                    let mut flash_opts = opts.clone();
                    if verify && requested_after == "reset" {
                        flash_opts.after_flash = Some("halt".into());
                    }
                    let flash_out = backend_c
                        .debug_probe
                        .flash_firmware_with_options(&path_c, &flash_opts)?;

                    if verify {
                        *prog_sink.lock().unwrap() =
                            Some((0.75, "2/2: 正在执行全镜像 CRC32 静态回读校验...".into()));
                        let mut v_args = json!({
                            "file_path": path_c,
                        });
                        if is_bin {
                            v_args["base_address"] = json!(format!("0x{:08X}", eff_base));
                        }
                        if let Some(ref pid) = opts.probe_id {
                            v_args["probe_id"] = json!(pid);
                        }
                        if let Some(ref t) = opts.target_override {
                            v_args["target_override"] = json!(t);
                        }
                        if let Some(khz) = opts.swd_khz {
                            v_args["frequency"] = json!((khz as u64) * 1000);
                        }
                        if let Some(ref pack) = opts.pack_path {
                            v_args["pack_path"] = json!(pack);
                        }
                        let v_res = backend_c.daemon.call_tool("verify_flash", v_args)?;
                        let passed = v_res
                            .get("verified")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let verified_bytes = v_res
                            .get("verified_bytes")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let file_crc = v_res
                            .get("file_crc32")
                            .and_then(|v| v.as_str())
                            .unwrap_or("--");
                        if !passed {
                            let mm = v_res
                                .get("first_mismatch")
                                .map(|m| m.to_string())
                                .unwrap_or_else(|| v_res.to_string());
                            return Err(format!("全镜像回读校验失败 (MISMATCH): {}", mm));
                        }
                        // Now that static Flash verification passed, perform final target reset & run!
                        if requested_after == "reset" {
                            let _ = backend_c.debug_probe.reset_target(false, &opts)?;
                        }
                        let note = format!(
                            "烧录并全量校验通过 ({} B · CRC32 {})",
                            verified_bytes, file_crc
                        );
                        return Ok((
                            format!(
                                "{} | Verify({} B, CRC32={}): PASS",
                                flash_out, verified_bytes, file_crc
                            ),
                            note,
                        ));
                    }

                    Ok((flash_out.to_string(), "烧录完成 (未开启回读校验)".into()))
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                match res {
                    Ok((val, progress_label)) => {
                        v.flash_progress = Some((1.0, progress_label.clone()));
                        v.push_log(format!("[FLASH OK] {}", val));
                        backend.notify_success(progress_label);
                    }
                    Err(e) => {
                        v.flash_progress = None;
                        v.push_log(format!("[FLASH ERR] {}", e));
                        backend.notify_error(format!("Flash Failed: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for PyocdFlasherView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desired_probes: Vec<String> = if self.probe_list.is_empty() {
            vec!["自动探针".into()]
        } else {
            self.probe_list
                .iter()
                .map(|p| format!("{} [{}]", p.identifier, p.probe_id()))
                .collect()
        };
        if desired_probes != self.last_probe_items {
            let sel = self
                .selected_probe_idx
                .min(desired_probes.len().saturating_sub(1));
            self.last_probe_items = desired_probes.clone();
            self.probe_select.update(cx, |s, cx| {
                s.set_items(desired_probes, window, cx);
                s.set_selected_index(Some(IndexPath::default().row(sel)), window, cx);
            });
        }
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let amber: Hsla = sem.warning;
        let clocks = ["100 kHz", "1 MHz", "4 MHz", "10 MHz"];
        let active_probe_label = self
            .probe_list
            .get(self.selected_probe_idx)
            .map(|p| format!("{} [{}]", p.identifier, p.probe_id()))
            .or_else(|| self.backend.workspace.selected_probe_id())
            .unwrap_or_else(|| {
                loc_text("未扫描 / 自动单探针", "未掃描 / 自動單探針", "Auto Single Probe").into()
            });
        let erase_armed = self.is_erase_confirm_armed();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .w(rem_px(32.))
                                    .h(rem_px(32.))
                                    .rounded_lg()
                                    .bg(amber.opacity(0.14))
                                    .border_1()
                                    .border_color(amber.opacity(0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(IconName::ArrowUp).small().text_color(amber)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_bold().child(loc_text(
                                        "SWD 固件烧录器 (DAPLink & J-Link)",
                                        "SWD 韌體燒錄器 (DAPLink & J-Link)",
                                        "SWD Firmware Flasher (DAPLink & J-Link)",
                                    )))
                                    .child(
                                        div()
                                            .text_size(rem_px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(loc_text(
                                                "全局共享板级参数 · 全量 CRC32 静态回读校验 · 500ms 文件防抖编译自动烧录",
                                                "全域共享板級參數 · 全量 CRC32 靜態回讀校驗 · 500ms 檔案防抖編譯自動燒錄",
                                                "Shared workspace target · Full CRC32 static verify · 500ms anti-brick auto-flash",
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Tag::info()
                                    .small()
                                    .child(self.backend.debug_probe.mode().short_badge()),
                            )
                            .child(
                                Tag::warning()
                                    .small()
                                    .child(format!("SWD: {}", clocks[self.swd_clock_idx])),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_3()
                    .flex_wrap()
                    .items_center()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        Button::new("swd-scan")
                            .small()
                            .primary()
                            .disabled(self.is_busy)
                            .label(loc_text("扫描探针", "掃描探針", "Scan Probes"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_busy {
                                    return;
                                }
                                this.clear_erase_confirm();
                                this.is_busy = true;
                                let backend = this.backend.clone();
                                this.push_log("[PROBE] 正在后台扫描 SWD 探针...".into());
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move { backend.debug_probe.list_probes() })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_busy = false;
                                        match res {
                                            Ok(list) => {
                                                if list.is_empty() {
                                                    v.probe_list.clear();
                                                    v.selected_probe_idx = 0;
                                                    v.backend.workspace.set_selected_probe_id(None);
                                                    v.push_log(
                                                        "[PROBE] 未检测到 DAPLink / J-Link / ST-Link"
                                                            .into(),
                                                    );
                                                    v.backend.notify_warn("未检测到 SWD 调试探针");
                                                } else {
                                                    let desc: Vec<String> = list
                                                        .iter()
                                                        .map(|p| {
                                                            format!(
                                                                "{} [{} · {}]",
                                                                p.identifier,
                                                                p.probe_id(),
                                                                p.backend
                                                            )
                                                        })
                                                        .collect();
                                                    v.probe_list = list;
                                                    v.selected_probe_idx = 0;
                                                    if v.probe_list.len() == 1 {
                                                        let id = v.probe_list[0].probe_id();
                                                        v.backend
                                                            .workspace
                                                            .set_selected_probe_id(Some(id));
                                                        v.push_log(format!(
                                                            "[PROBE] 发现 1 个探针并已共享选中: {}",
                                                            desc[0]
                                                        ));
                                                        v.backend.notify_success(
                                                            "发现 1 个 SWD 探针并已全局绑定",
                                                        );
                                                    } else {
                                                        v.backend
                                                            .workspace
                                                            .set_selected_probe_id(None);
                                                        v.push_log(format!(
                                                            "[PROBE] 发现 {} 个探针，请点击探针按钮指定目标: {}",
                                                            v.probe_list.len(),
                                                            desc.join("; ")
                                                        ));
                                                        v.backend.notify_warn(format!(
                                                            "发现 {} 个探针，请显式选择目标",
                                                            v.probe_list.len()
                                                        ));
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                v.push_log(format!("[PROBE ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .when(!self.probe_list.is_empty(), |this| {
                        this.child(
                            div()
                                .w(rem_px(188.))
                                .child(Select::new(&self.probe_select).small()),
                        )
                    })
                    .child(
                        div()
                            .w(rem_px(138.))
                            .child(Select::new(&self.target_select).small()),
                    )
                    .child(
                        div()
                            .w(rem_px(105.))
                            .child(Select::new(&self.clock_select).small()),
                    )
                    .child(
                        Button::new("swd-pack")
                            .small()
                            .label(if self.pack_path.is_some() {
                                loc_text("已加载 .pack", "已載入 .pack", "Pack Loaded")
                            } else {
                                loc_text("导入 CMSIS-Pack", "匯入 CMSIS-Pack", "Import .pack")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_erase_confirm();
                                let backend = this.backend.clone();
                                cx.spawn(async move |view, cx| {
                                    let picked = crate::file_dialog::run_sta_file_dialog(
                                        cx,
                                        move || {
                                            rfd::FileDialog::new()
                                                .add_filter("CMSIS-Pack", &["pack"])
                                                .pick_file()
                                        },
                                    )
                                    .await;
                                    if let Some(p) = picked {
                                        let p_str = p.display().to_string();
                                        let _ = view.update(cx, |v, cx| {
                                            v.pack_path = Some(p_str.clone());
                                            v.backend.workspace.set_pack_path(Some(p.clone()));
                                            v.push_log(format!(
                                                "[PACK] 已全局共享 CMSIS-Pack: {}",
                                                p_str
                                            ));
                                            backend.notify_success(format!(
                                                "Pack: {}",
                                                p.file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("pack")
                                            ));
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        div()
                            .w(rem_px(108.))
                            .child(Select::new(&self.after_flash_select).small()),
                    )
                    .child(
                        Button::new("swd-reset")
                            .small()
                            .disabled(self.is_busy)
                            .label(loc_text("SWD 复位", "SWD 復位", "SWD Reset"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_busy {
                                    return;
                                }
                                this.clear_erase_confirm();
                                this.is_busy = true;
                                let backend = this.backend.clone();
                                let opts = this.current_flash_options();
                                this.push_log("[RESET] 正在执行 SWD 复位...".into());
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move {
                                            backend.debug_probe.reset_target(false, &opts)
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_busy = false;
                                        match res {
                                            Ok(val) => {
                                                v.push_log(format!("[RESET OK] {}", val));
                                                v.backend.notify_success("SWD 复位完成");
                                            }
                                            Err(e) => {
                                                v.push_log(format!("[RESET ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("swd-halt")
                            .small()
                            .disabled(self.is_busy)
                            .label(loc_text("复位并挂起", "復位並掛起", "Reset & Halt"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_busy {
                                    return;
                                }
                                this.clear_erase_confirm();
                                this.is_busy = true;
                                let backend = this.backend.clone();
                                let opts = this.current_flash_options();
                                this.push_log("[RESET+HALT] 正在执行复位并挂起...".into());
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move {
                                            backend.debug_probe.reset_target(true, &opts)
                                        })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_busy = false;
                                        match res {
                                            Ok(val) => {
                                                v.push_log(format!("[RESET+HALT OK] {}", val));
                                                v.backend.notify_success("目标已复位并挂起");
                                            }
                                            Err(e) => {
                                                v.push_log(format!("[RESET+HALT ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("swd-erase")
                            .small()
                            .danger()
                            .disabled(self.is_busy)
                            .label(if erase_armed {
                                loc_text("5秒内再点确认擦除!", "5秒內再點確認擦除!", "Confirm Erase (5s)!")
                            } else {
                                loc_text("全片擦除", "全片擦除", "Chip Erase")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_busy {
                                    return;
                                }
                                if !this.is_erase_confirm_armed() {
                                    this.confirm_erase_at = Some(Instant::now());
                                    this.backend.notify_warn(loc_text(
                                        "破坏性操作：请在 5 秒内再次点击确认全片擦除（超时自动取消）",
                                        "破壞性操作：請在 5 秒內再次點擊確認全片擦除（逾時自動取消）",
                                        "Destructive: Click again within 5s to confirm full chip erase",
                                    ));
                                    cx.notify();
                                    return;
                                }
                                this.clear_erase_confirm();
                                let backend = this.backend.clone();
                                let opts = this.current_flash_options();
                                let target = opts
                                    .target_override
                                    .clone()
                                    .unwrap_or_else(|| "ing9188xx".into());
                                this.is_busy = true;
                                this.flash_progress =
                                    Some((0.35, format!("正在擦除 {} Flash...", target)));
                                this.push_log(format!("[ERASE] 全片擦除 ({})...", target));
                                cx.notify();
                                cx.spawn(async move |view, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move { backend.debug_probe.erase_flash(&opts) })
                                        .await;
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_busy = false;
                                        match res {
                                            Ok(val) => {
                                                v.flash_progress =
                                                    Some((1.0, "全片擦除完成 (100%)".into()));
                                                v.push_log(format!("[ERASE OK] {}", val));
                                                v.backend.notify_success("全片擦除完成");
                                            }
                                            Err(e) => {
                                                v.flash_progress = None;
                                                v.push_log(format!("[ERASE ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .child(
                        div()
                            .w(rem_px(96.))
                            .child(Input::new(&self.readout_len_input).small()),
                    )
                    .child(
                        Button::new("swd-readout")
                            .small()
                            .disabled(self.is_busy)
                            .label(loc_text("读出 Flash (.bin)", "讀出 Flash (.bin)", "Read Flash (.bin)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.is_busy {
                                    return;
                                }
                                this.clear_erase_confirm();
                                let (target, default_base) =
                                    TARGET_MCUS[this.target_idx % TARGET_MCUS.len()];
                                let base_raw = this.bin_base_input.read(cx).value().to_string();
                                let base_addr = match parse_hex_addr_strict(&base_raw, default_base)
                                {
                                    Ok(a) => a,
                                    Err(e) => {
                                        this.backend.notify_error(e);
                                        return;
                                    }
                                };
                                let len_raw = this.readout_len_input.read(cx).value().to_string();
                                let total_len = match parse_readout_length(&len_raw) {
                                    Ok(n) => n,
                                    Err(e) => {
                                        this.backend.notify_error(e);
                                        return;
                                    }
                                };
                                if (base_addr as u64) + (total_len as u64) > 0x1_0000_0000 {
                                    this.backend.notify_error(format!(
                                        "读出区间 0x{:08X} + {} B 超出 32 位地址空间",
                                        base_addr, total_len
                                    ));
                                    return;
                                }
                                this.is_busy = true;
                                let backend = this.backend.clone();
                                let opts = this.current_flash_options();
                                this.flash_progress = Some((
                                    0.1,
                                    format!(
                                        "正在从 0x{:08X} ({}) 读出 {} B...",
                                        base_addr, target, total_len
                                    ),
                                ));
                                this.push_log(format!(
                                    "[READOUT] 从 0x{:08X} ({}) 读出 {} B ...",
                                    base_addr, target, total_len
                                ));
                                let prog_sink = Arc::clone(&this.live_progress_sink);
                                cx.notify();

                                cx.spawn(async move |view, cx| {
                                    let readout_res: Result<(Vec<u8>, &'static str), String> = cx
                                        .background_executor()
                                        .spawn(async move {
                                            let _guard = backend
                                                .debug_probe
                                                .enter_exclusive_operation("SWD Flash 读出");
                                            let mut dump = Vec::with_capacity(total_len);
                                            let mut off = 0usize;
                                            let mut backend_used = "SWD";
                                            while off < total_len {
                                                let chunk_n = (total_len - off).min(4096);
                                                let cur_addr = base_addr + (off as u32);
                                                let mem =
                                                    backend.debug_probe.read_memory_for_probe(
                                                        cur_addr,
                                                        chunk_n,
                                                        opts.swd_khz.unwrap_or(4000),
                                                        opts.probe_id.as_deref(),
                                                    )?;
                                                backend_used = mem.backend_used;
                                                dump.extend_from_slice(&mem.bytes);
                                                off += chunk_n;
                                                *prog_sink.lock().unwrap() = Some((
                                                    (off as f32 / total_len as f32).clamp(0.05, 1.0),
                                                    format!("已读出 {}/{} B...", off, total_len),
                                                ));
                                            }
                                            Ok((dump, backend_used))
                                        })
                                        .await;

                                    let res: Result<String, String> = match readout_res {
                                        Ok((dump, backend_used)) => {
                                            crate::file_dialog::spawn_sta_blocking(cx, move || {
                                                let save_p = rfd::FileDialog::new()
                                                    .add_filter("Flash Binary", &["bin"])
                                                    .set_file_name(format!(
                                                        "flash_0x{:08X}_{}B.bin",
                                                        base_addr, total_len
                                                    ))
                                                    .save_file();
                                                if let Some(p) = save_p {
                                                    std::fs::write(&p, &dump)
                                                        .map_err(|e| e.to_string())?;
                                                    Ok(format!(
                                                        "已读出 {} B ({}) → {}",
                                                        dump.len(),
                                                        backend_used,
                                                        p.display()
                                                    ))
                                                } else {
                                                    Ok(format!(
                                                        "已读出 {} B ({})，已取消保存",
                                                        dump.len(),
                                                        backend_used
                                                    ))
                                                }
                                            })
                                            .await
                                            .unwrap_or_else(|| {
                                                Err("无法启动独立 STA 文件保存对话框线程".into())
                                            })
                                        }
                                        Err(e) => Err(e),
                                    };
                                    let _ = view.update(cx, |v, cx| {
                                        v.is_busy = false;
                                        match res {
                                            Ok(msg) => {
                                                v.flash_progress =
                                                    Some((1.0, "Flash 读出完成".into()));
                                                v.push_log(format!("[READOUT OK] {}", msg));
                                                v.backend.notify_success(msg);
                                            }
                                            Err(e) => {
                                                v.flash_progress = None;
                                                v.push_log(format!("[READOUT ERR] {}", e));
                                                v.backend.notify_error(e);
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(format!(
                                        "{}: {}",
                                        loc_text("探针状态", "探針狀態", "Probe"),
                                        active_probe_label
                                    )),
                            )
                            .when_some(self.pack_path.clone(), |this, p| {
                                let short_pack = Path::new(&p)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(&p)
                                    .to_string();
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .min_w_0()
                                        .child(
                                            Tag::success()
                                                .xsmall()
                                                .child(format!("Pack: {}", short_pack)),
                                        )
                                        .child(
                                            Button::new("swd-pack-clear")
                                                .xsmall()
                                                .ghost()
                                                .label("×")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pack_path = None;
                                                    this.backend.workspace.set_pack_path(None);
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(rem_px(220.))
                                    .child(Input::new(&self.firmware_input).small()),
                            )
                            .child(
                                div()
                                    .w(rem_px(148.))
                                    .child(Input::new(&self.bin_base_input).small()),
                            )
                            .child(
                                Button::new("swd-pick-fw")
                                    .small()
                                    .label(loc_text("选择固件...", "選擇韌體...", "Browse..."))
                                    .on_click(cx.listener(|_this, _, window, cx| {
                                        cx.spawn_in(window, async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Firmware",
                                                            &["bin", "hex", "elf", "axf"],
                                                        )
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(p) = picked {
                                                let p_str = p.display().to_string();
                                                let _ = view.update_in(cx, |v, window, cx| {
                                                    v.load_firmware_path(p_str, window, cx);
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child({
                                let b = Button::new("swd-verify-tog")
                                    .small()
                                    .label(if self.verify_after_flash {
                                        loc_text("全量校验:开", "全量校驗:開", "Verify: On")
                                    } else {
                                        loc_text("全量校验:关", "全量校驗:關", "Verify: Off")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.verify_after_flash = !this.verify_after_flash;
                                        cx.notify();
                                    }));
                                if self.verify_after_flash {
                                    b.primary()
                                } else {
                                    b.ghost()
                                }
                            })
                            .child({
                                let b = Button::new("swd-watch-tog")
                                    .small()
                                    .label(if self.watch_auto_flash {
                                        loc_text("防抖自动烧录:开", "防抖自動燒錄:開", "Watch & Flash: On")
                                    } else {
                                        loc_text("防抖自动烧录:关", "防抖自動燒錄:關", "Watch & Flash: Off")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.watch_auto_flash = !this.watch_auto_flash;
                                        if this.watch_auto_flash {
                                            let p = this
                                                .firmware_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            this.last_watched_sig = std::fs::metadata(&p)
                                                .ok()
                                                .map(|m| (m.modified().ok(), m.len()));
                                            this.push_log(
                                                "[WATCH] 已开启防抖编译监听 (需文件大小 > 0 且连续 500ms 无写入变化才自动烧录)"
                                                    .into(),
                                            );
                                        }
                                        cx.notify();
                                    }));
                                if self.watch_auto_flash {
                                    b.primary()
                                } else {
                                    b.ghost()
                                }
                            })
                            .child(
                                Button::new("swd-flash")
                                    .small()
                                    .primary()
                                    .disabled(self.is_busy)
                                    .label(if self.is_busy {
                                        loc_text("执行中...", "執行中...", "Busy...")
                                    } else {
                                        loc_text("一键烧录", "一鍵燒錄", "Flash")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.start_flash(cx))),
                            )
                            .child(
                                Button::new("swd-log-copy")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Copy)
                                    .label(loc_text("复制日志", "複製日誌", "Copy"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            this.logs.join("\n"),
                                        ));
                                        this.backend.notify_success("Copied SWD log");
                                    })),
                            )
                            .child(
                                Button::new("swd-log-clr")
                                    .small()
                                    .ghost()
                                    .label(loc_text("清空", "清空", "Clear"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.clear();
                                        this.flash_progress = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when_some(self.flash_progress.clone(), |this, (pct, stage)| {
                        this.child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_size(rem_px(11.))
                                        .child(
                                            div()
                                                .text_color(sem.success)
                                                .font_semibold()
                                                .child(stage),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme.muted_foreground)
                                                .child(format!("{:.0}%", pct * 100.0)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(6.))
                                        .rounded_full()
                                        .bg(theme.background)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(pct.clamp(0.04, 1.0)))
                                                .bg(sem.success)
                                                .rounded_full(),
                                        ),
                                ),
                        )
                    })
                    .when(!self.recent_files.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .flex_wrap()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(rem_px(10.5))
                                        .text_color(theme.muted_foreground)
                                        .child(loc_text("最近固件:", "最近韌體:", "Recent:")),
                                )
                                .children(self.recent_files.iter().take(5).enumerate().map(
                                    |(idx, f)| {
                                        let short = Path::new(f)
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or(f)
                                            .to_string();
                                        let full = f.clone();
                                        Button::new(("swd-recent", idx))
                                            .xsmall()
                                            .ghost()
                                            .label(short)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.load_firmware_path(full.clone(), window, cx);
                                            }))
                                    },
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .id("swd-log-scroll")
                    .flex_1()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .font_family(theme.mono_font_family.clone())
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1()
                            .children(self.logs.iter().map(|l| div().text_xs().child(l.clone()))),
                    ),
            )
    }
}
