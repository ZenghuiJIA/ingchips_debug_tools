use super::common::{now_ms_u64, parse_hex_u32_strict, section_header, workspace_context_tags};
use super::live_watch::STREAM_INTERVALS_MS;
use crate::theme::SemanticColors;
use crate::typography::{mono_font_size, rem_px};
use gpui::{
    div, prelude::*, px, ClipboardItem, Context, Entity, Hsla, Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::parse_hex_bytes, is_swd_paused_error, search_bytes_in_memory, AppConfig,
    DesktopBackend, ElfSymbolInfo, WatchVarType, WorkspaceContext,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const READ_SIZES: [usize; 4] = [192, 512, 1024, 4096];

/// Format 16-byte chunk as printable ASCII preserving `0x20` (`' '`) instead of turning spaces into `'.'`.
pub fn format_ascii_row(chunk: &[u8]) -> String {
    chunk
        .iter()
        .map(|&b| if (32..=126).contains(&b) { b as char } else { '.' })
        .collect()
}

#[derive(Debug, Clone)]
struct MemorySnapshot {
    base_addr: u32,
    bytes: Vec<u8>,
    #[allow(dead_code)]
    captured_ms: u64,
}

pub struct MemoryInspectorView {
    pub(super) backend: DesktopBackend,
    pub(super) base_addr: u32,
    pub(super) write_addr: u32,
    read_size_idx: usize,
    sample_bytes: Vec<u8>,
    snapshot_a: Option<MemorySnapshot>,
    changed_mask: Vec<bool>,
    addr_input: Entity<InputState>,
    write_val_input: Entity<InputState>,
    mem_search_input: Entity<InputState>,
    mem_search_hex: bool,
    search_hits: Vec<usize>,
    pub(super) show_live_watch: bool,
    pub(super) elf_file_path: Option<PathBuf>,
    pub(super) elf_file_mtime: Option<SystemTime>,
    pub(super) elf_has_dwarf: bool,
    pub(super) elf_symbols: Vec<ElfSymbolInfo>,
    pub(super) elf_sym_filter: Entity<InputState>,
    pub(super) watch_name_input: Entity<InputState>,
    pub(super) watch_addr_input: Entity<InputState>,
    pub(super) watch_write_input: Entity<InputState>,
    pub(super) watch_type_idx: usize,
    pub(super) watch_type_select: Entity<SelectState<Vec<String>>>,
    pub(super) watch_prefer_hex: bool,
    last_lw_rev: u64,
    pub(super) is_streaming: bool,
    stream_gen: u64,
    stream_paused_notice: Option<String>,
    pub(super) interval_idx: usize,
    read_size_select: Entity<SelectState<Vec<String>>>,
    interval_select: Entity<SelectState<Vec<String>>>,
    last_elapsed_ms: Option<f32>,
    last_backend: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl MemoryInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = backend.config.get();
        let addr_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("基址/写地址 如 0x20000004"));
        let write_val_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("写入值如 0x12345678"));
        let mem_search_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("搜索字节 (HEX 如 0A 0B 或 ASCII)..."));
        let elf_sym_filter = cx
            .new(|cx| InputState::new(window, cx).placeholder("筛选 ELF/DWARF 全局变量与结构体成员..."));
        let watch_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("变量名 (如 g_motor.rpm)"));
        let watch_addr_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("地址 (如 0x20000100)"));
        let watch_write_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("在线原子改值 (64b 整数 / 浮点 / 0xHEX)")
        });

        let last_lw_rev = backend.live_watch.revision();
        let read_size_items: Vec<String> = READ_SIZES.iter().map(|s| format!("{} B", s)).collect();
        let read_size_select = cx.new(|cx| {
            SelectState::new(read_size_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let interval_items: Vec<String> = STREAM_INTERVALS_MS
            .iter()
            .map(|ms| format!("{}ms ({}Hz)", ms, 1000 / ms))
            .collect();
        let interval_select = cx.new(|cx| {
            SelectState::new(interval_items, Some(IndexPath::default().row(1)), window, cx)
        });
        let watch_type_items: Vec<String> = WatchVarType::ALL
            .iter()
            .map(|t| t.label().to_string())
            .collect();
        let watch_type_select = cx.new(|cx| {
            SelectState::new(
                watch_type_items,
                Some(IndexPath::default().row(4)),
                window,
                cx,
            )
        });

        let initial_elf = backend.workspace.current_elf();
        let (elf_file_path, elf_file_mtime, elf_has_dwarf, elf_symbols) =
            if let Some(ref art) = initial_elf {
                (
                    Some(art.path.clone()),
                    art.mtime,
                    art.watch_summary.has_dwarf,
                    art.watch_summary.symbols.clone(),
                )
            } else {
                (None, None, false, Vec::new())
            };

        let sub = cx.subscribe_in(
            &addr_input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let raw = input.read(cx).value().to_string();
                    match parse_hex_u32_strict(&raw) {
                        Ok(addr) => {
                            this.navigate_to_address(addr, window, cx);
                            this.backend.notify_info(format!(
                                "已切换至 0x{:08X}（精确写址 0x{:08X}），旧数据已清空，请点击「单次读取」",
                                this.base_addr, this.write_addr
                            ));
                        }
                        Err(e) if !raw.trim().is_empty() => {
                            this.backend.notify_error(e);
                        }
                        _ => {}
                    }
                }
            },
        );
        let search_sub = cx.subscribe_in(
            &mem_search_input,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Change) {
                    this.run_memory_search(cx);
                }
            },
        );
        let read_size_sub = cx.subscribe_in(
            &read_size_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = READ_SIZES
                        .iter()
                        .position(|s| format!("{} B", s) == chosen.as_str())
                    {
                        this.read_size_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        let interval_sub = cx.subscribe_in(
            &interval_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = STREAM_INTERVALS_MS
                        .iter()
                        .position(|ms| format!("{}ms ({}Hz)", ms, 1000 / ms) == chosen.as_str())
                    {
                        this.interval_idx = pos;
                        this.backend
                            .live_watch
                            .set_interval_ms(STREAM_INTERVALS_MS[pos]);
                        cx.notify();
                    }
                }
            },
        );
        let watch_type_sub = cx.subscribe_in(
            &watch_type_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = WatchVarType::ALL
                        .iter()
                        .position(|t| t.label() == chosen.as_str())
                    {
                        this.watch_type_idx = pos;
                        cx.notify();
                    }
                }
            },
        );

        // Background ELF file mtime auto-reload watcher with linker stability settle check
        let ws_for_watch = Arc::clone(&backend.workspace);
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let info = view
                .update(cx, |v, _| {
                    v.elf_file_path
                        .clone()
                        .or_else(|| v.backend.workspace.elf_path())
                        .map(|p| (p, v.elf_file_mtime))
                })
                .ok()
                .flatten();
            let Some((elf_path, prev_mtime)) = info else {
                continue;
            };
            let ws_clone = Arc::clone(&ws_for_watch);
            let check = cx
                .background_executor()
                .spawn(async move {
                    let mtime = std::fs::metadata(&elf_path)
                        .and_then(|m| m.modified())
                        .ok()?;
                    let should_reload = match prev_mtime {
                        Some(p) => mtime > p,
                        None => true,
                    };
                    if !should_reload {
                        return None;
                    }
                    if !WorkspaceContext::wait_for_file_stability(
                        &elf_path,
                        Duration::from_millis(120),
                        Duration::from_millis(1500),
                    ) {
                        return None;
                    }
                    let latest_mtime = std::fs::metadata(&elf_path)
                        .and_then(|m| m.modified())
                        .ok()?;
                    Some((latest_mtime, ws_clone.load_or_get_elf(&elf_path)))
                })
                .await;
            if let Some((new_mtime, Ok(art))) = check {
                let _ = view.update(cx, |v, cx| {
                    let was_initial = v.elf_file_mtime.is_none();
                    v.elf_file_path = Some(art.path.clone());
                    v.elf_file_mtime = Some(new_mtime);
                    v.elf_has_dwarf = art.watch_summary.has_dwarf;
                    let updated_cnt = v
                        .backend
                        .live_watch
                        .rebind_from_elf_symbols(&art.watch_summary.symbols);
                    v.elf_symbols = art.watch_summary.symbols.clone();
                    if !was_initial {
                        v.backend.notify_success(format!(
                            "检测到 ELF 重新编译且写入稳定，已热重载 {} 个符号（自动同步 {} 个监控地址）",
                            v.elf_symbols.len(),
                            updated_cnt
                        ));
                    }
                    cx.notify();
                });
            }
        })
        .detach();

        // Sync live values & streaming state from shared backend LiveWatchService
        cx.spawn(async move |view, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let keep = view
                .update(cx, |v, cx| {
                    let rev = v.backend.live_watch.revision();
                    if rev != v.last_lw_rev {
                        v.last_lw_rev = rev;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();

        Self {
            backend,
            base_addr: 0x2000_0000,
            write_addr: 0x2000_0000,
            read_size_idx: 0,
            sample_bytes: Vec::new(),
            snapshot_a: None,
            changed_mask: Vec::new(),
            addr_input,
            write_val_input,
            mem_search_input,
            mem_search_hex: true,
            search_hits: Vec::new(),
            show_live_watch: cfg.memory_show_live_watch,
            elf_file_path,
            elf_file_mtime,
            elf_has_dwarf,
            elf_symbols,
            elf_sym_filter,
            watch_name_input,
            watch_addr_input,
            watch_write_input,
            watch_type_idx: 4,
            watch_type_select,
            watch_prefer_hex: false,
            last_lw_rev,
            is_streaming: false,
            stream_gen: 0,
            stream_paused_notice: None,
            interval_idx: 1,
            read_size_select,
            interval_select,
            last_elapsed_ms: None,
            last_backend: "未读取",
            _subscriptions: vec![sub, search_sub, read_size_sub, interval_sub, watch_type_sub],
        }
    }

    pub fn reload_from_config(&mut self, cfg: &AppConfig, cx: &mut Context<Self>) {
        self.show_live_watch = cfg.memory_show_live_watch;
        self.backend.live_watch.reload_from_config(cfg);
        self.last_lw_rev = self.backend.live_watch.revision();
        cx.notify();
    }

    fn run_memory_search(&mut self, cx: &mut Context<Self>) {
        let q = self.mem_search_input.read(cx).value().trim().to_string();
        if q.is_empty() {
            self.search_hits.clear();
            cx.notify();
            return;
        }
        let pat = if self.mem_search_hex {
            parse_hex_bytes(&q).unwrap_or_default()
        } else {
            q.into_bytes()
        };
        self.search_hits = search_bytes_in_memory(&self.sample_bytes, &pat);
        cx.notify();
    }

    fn recompute_diff(&mut self, new_bytes: &[u8]) {
        let baseline = match self.snapshot_a.as_ref() {
            Some(snap) if snap.base_addr == self.base_addr => snap.bytes.as_slice(),
            _ => &self.sample_bytes,
        };
        self.changed_mask = new_bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| baseline.get(i).copied() != Some(b))
            .collect();
    }

    fn current_read_len(&self) -> usize {
        READ_SIZES[self.read_size_idx % READ_SIZES.len()]
    }

    fn trigger_single_read(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let addr = self.base_addr;
        let read_len = self.current_read_len();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        let probe_id = self.backend.workspace.selected_probe_id();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    backend.debug_probe.read_memory_for_probe(
                        addr,
                        read_len,
                        swd_khz,
                        probe_id.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(r) => {
                        view.recompute_diff(&r.bytes);
                        view.sample_bytes = r.bytes;
                        view.last_elapsed_ms = Some(r.elapsed_ms);
                        view.last_backend = r.backend_used;
                        view.stream_paused_notice = None;
                        view.run_memory_search(cx);
                        view.backend.notify_success(format!(
                            "读取 {} B 成功 · {} ({:.1} ms)",
                            read_len, r.backend_used, r.elapsed_ms
                        ));
                    }
                    Err(e) => {
                        view.backend.notify_warn(format!("读取失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn navigate_to_address(&mut self, addr: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.write_addr = addr;
        self.base_addr = addr & !0xF;
        self.sample_bytes.clear();
        self.changed_mask.clear();
        self.last_elapsed_ms = None;
        self.search_hits.clear();
        let formatted = format!("0x{:08X}", addr);
        self.addr_input.update(cx, |inp, cx| {
            inp.set_value(formatted, window, cx);
        });
        cx.notify();
    }

    fn trigger_write_u32(&mut self, cx: &mut Context<Self>) {
        let raw_val = self.write_val_input.read(cx).value().trim().to_string();
        let Ok(val) = parse_hex_u32_strict(&raw_val) else {
            self.backend
                .notify_warn("请输入合法的 32-bit 十六进制值 (如 0x12345678)");
            return;
        };
        let raw_addr = self.addr_input.read(cx).value().trim().to_string();
        let addr = if !raw_addr.is_empty() {
            match parse_hex_u32_strict(&raw_addr) {
                Ok(a) => {
                    self.write_addr = a;
                    self.base_addr = a & !0xF;
                    a
                }
                Err(e) => {
                    self.backend.notify_error(e);
                    return;
                }
            }
        } else {
            self.write_addr
        };
        if addr % 4 != 0 {
            self.backend.notify_error(format!(
                "32-bit 写入要求 4 字节对齐（当前 0x{:08X} 未对齐）",
                addr
            ));
            return;
        }
        let backend = self.backend.clone();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        let probe_id = self.backend.workspace.selected_probe_id();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    backend.debug_probe.write_memory_u32_for_probe(
                        addr,
                        val,
                        swd_khz,
                        probe_id.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(used) => {
                        view.backend.notify_success(format!(
                            "写入成功: [0x{:08X}] = 0x{:08X} ({})",
                            addr, val, used
                        ));
                        view.trigger_single_read(cx);
                    }
                    Err(e) => {
                        view.backend.notify_error(format!("写入失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_stream(&mut self, cx: &mut Context<Self>) {
        self.is_streaming = !self.is_streaming;
        self.stream_gen = self.stream_gen.wrapping_add(1);
        self.stream_paused_notice = None;
        let my_gen = self.stream_gen;
        if !self.is_streaming {
            if !self.backend.live_watch.is_streaming() {
                self.backend.debug_probe.release_native_probe();
            }
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let (active, addr, read_len, interval_ms, swd_khz, probe_id, backend) =
                    match this.update(cx, |v, _| {
                        if v.stream_gen != my_gen {
                            return (false, v.base_addr, 192, 100, 4000, None, v.backend.clone());
                        }
                        (
                            v.is_streaming,
                            v.base_addr,
                            v.current_read_len(),
                            STREAM_INTERVALS_MS[v.interval_idx % STREAM_INTERVALS_MS.len()],
                            v.backend.workspace.swd_clock_khz(),
                            v.backend.workspace.selected_probe_id(),
                            v.backend.clone(),
                        )
                    }) {
                        Ok(tuple) => tuple,
                        Err(_) => break,
                    };
                if !active {
                    break;
                }
                // Politely suspend polling while an exclusive SWD operation is active — NEVER self-terminate!
                if backend.debug_probe.is_live_watch_paused() {
                    let _ = this.update(cx, |v, cx| {
                        let note = Some("独占操作挂起中…".to_string());
                        if v.stream_paused_notice != note {
                            v.stream_paused_notice = note;
                            cx.notify();
                        }
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                    continue;
                }
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        backend.debug_probe.read_memory_for_probe(
                            addr,
                            read_len,
                            swd_khz,
                            probe_id.as_deref(),
                        )
                    })
                    .await;
                let keep = this
                    .update(cx, |view, cx| {
                        if !view.is_streaming || view.stream_gen != my_gen {
                            return false;
                        }
                        match res {
                            Ok(r) => {
                                view.stream_paused_notice = None;
                                view.recompute_diff(&r.bytes);
                                view.sample_bytes = r.bytes;
                                view.last_elapsed_ms = Some(r.elapsed_ms);
                                view.last_backend = r.backend_used;
                            }
                            Err(e) if is_swd_paused_error(&e) => {
                                // Exclusive SWD lease in progress: keep `is_streaming = true` and resume automatically!
                                view.stream_paused_notice = Some("独占操作挂起中…".into());
                            }
                            Err(e) => {
                                view.is_streaming = false;
                                view.stream_paused_notice = None;
                                view.backend.notify_warn(format!("连续监控已暂停: {}", e));
                            }
                        }
                        cx.notify();
                        view.is_streaming
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_exercise_snapshot_search_diff_and_live_watch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (usize, usize) {
        self.navigate_to_address(0x2000_0104, window, cx);
        assert_eq!(self.base_addr, 0x2000_0100);
        let baseline: Vec<u8> = (0u8..64).collect();
        self.snapshot_a = Some(MemorySnapshot {
            base_addr: self.base_addr,
            bytes: baseline.clone(),
            captured_ms: 1_700_000_000_000,
        });
        let mut updated = baseline;
        updated[8] = 0xAA;
        updated[9] = 0x55;
        updated[10] = 0xDE;
        updated[11] = 0xAD;
        self.recompute_diff(&updated);
        self.sample_bytes = updated;
        let diff_count = self.changed_mask.iter().filter(|&&c| c).count();

        self.mem_search_hex = true;
        self.mem_search_input
            .update(cx, |inp, cx| inp.set_value("AA 55 DE AD", window, cx));
        self.run_memory_search(cx);
        let hits = self.search_hits.len();
        self.show_live_watch = true;
        cx.notify();
        (diff_count, hits)
    }
}

impl Render for MemoryInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let emerald: Hsla = sem.success;
        let cyan: Hsla = sem.info;
        let amber: Hsla = sem.warning;
        let mono = theme.mono_font_family.clone();
        let mono_px = mono_font_size(cx);
        let addr_col_w = px(f32::from(mono_px) * 8.8);
        let ascii_col_w = px(f32::from(mono_px) * 11.4);

        let mode_badge = self.backend.debug_probe.mode().short_badge();
        let diff_count = self.changed_mask.iter().filter(|&&c| c).count();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_2p5()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(section_header(
                        IconName::BookOpen,
                        emerald,
                        "内存实时检视 · 写回 · Snapshot Diff",
                        "PyOCD 常驻 Session 与 probe-rs 双后端 · 独占操作无感挂起与自动恢复",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(workspace_context_tags(&self.backend))
                            .child(Tag::info().xsmall().child(mode_badge))
                            .when_some(self.stream_paused_notice.clone(), |this, note| {
                                this.child(Tag::warning().xsmall().child(note))
                            })
                            .when_some(self.last_elapsed_ms, |this, ms| {
                                this.child(
                                    Tag::success()
                                        .xsmall()
                                        .child(format!("{:.1} ms ({})", ms, self.last_backend)),
                                )
                            })
                            .child(
                                div()
                                    .w(rem_px(82.))
                                    .child(Select::new(&self.read_size_select).xsmall()),
                            )
                            .child(
                                Button::new("mem-read-once")
                                    .xsmall()
                                    .label("单次读取")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.trigger_single_read(cx)
                                    })),
                            )
                            .child({
                                let b = Button::new("mem-stream")
                                    .xsmall()
                                    .label(if self.is_streaming {
                                        "停止连续监控"
                                    } else {
                                        "连续监控"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_stream(cx)));
                                if self.is_streaming {
                                    b.danger()
                                } else {
                                    b.primary()
                                }
                            })
                            .child(
                                div()
                                    .w(rem_px(114.))
                                    .child(Select::new(&self.interval_select).xsmall()),
                            ),
                    ),
            )
            // Address navigation + Write 32-bit + Snapshot A/B + Search + Live Watch toggle
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .w(rem_px(140.))
                            .child(Input::new(&self.addr_input).xsmall()),
                    )
                    .child(
                        Button::new("mem-jump")
                            .xsmall()
                            .primary()
                            .label("跳转")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let raw = this.addr_input.read(cx).value().to_string();
                                match parse_hex_u32_strict(&raw) {
                                    Ok(addr) => {
                                        this.navigate_to_address(addr, window, cx);
                                        this.backend.notify_info(format!(
                                            "已切换至 0x{:08X}（精确写址 0x{:08X}），请点击「单次读取」刷新",
                                            this.base_addr, this.write_addr
                                        ));
                                    }
                                    Err(e) => this.backend.notify_error(e),
                                }
                            })),
                    )
                    .child(
                        Button::new("mem-sram")
                            .xsmall()
                            .label("SRAM")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.navigate_to_address(0x2000_0000, window, cx);
                            })),
                    )
                    .child(
                        Button::new("mem-flash")
                            .xsmall()
                            .label("Flash")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let flash_base = this.backend.workspace.default_flash_base();
                                this.navigate_to_address(flash_base, window, cx);
                            })),
                    )
                    .child(
                        Button::new("mem-prev")
                            .xsmall()
                            .label("-128B")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = this.base_addr.saturating_sub(128);
                                this.navigate_to_address(next, window, cx);
                            })),
                    )
                    .child(
                        Button::new("mem-next")
                            .xsmall()
                            .label("+128B")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = this.base_addr.saturating_add(128);
                                this.navigate_to_address(next, window, cx);
                            })),
                    )
                    .child(div().w(px(1.)).h(rem_px(16.)).bg(theme.border))
                    .child(
                        div()
                            .w(rem_px(135.))
                            .child(Input::new(&self.write_val_input).xsmall()),
                    )
                    .child(
                        Button::new("mem-write32")
                            .xsmall()
                            .danger()
                            .label("写入 32-bit")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trigger_write_u32(cx);
                            })),
                    )
                    .child(div().w(px(1.)).h(rem_px(16.)).bg(theme.border))
                    .child({
                        let has_snap = self.snapshot_a.is_some();
                        let snap_matches_addr = self
                            .snapshot_a
                            .as_ref()
                            .map(|s| s.base_addr == self.base_addr)
                            .unwrap_or(false);
                        let b = Button::new("mem-snap-a")
                            .xsmall()
                            .disabled(!has_snap && self.sample_bytes.is_empty())
                            .label(if has_snap {
                                if snap_matches_addr {
                                    format!("快照A (Diff:{})", diff_count)
                                } else {
                                    format!(
                                        "快照A @0x{:08X} (地址不同)",
                                        self.snapshot_a.as_ref().unwrap().base_addr
                                    )
                                }
                            } else {
                                "锁定快照 A".into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.snapshot_a.is_some() {
                                    this.snapshot_a = None;
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_info("已清除快照 A");
                                } else {
                                    this.snapshot_a = Some(MemorySnapshot {
                                        base_addr: this.base_addr,
                                        bytes: this.sample_bytes.clone(),
                                        captured_ms: now_ms_u64(),
                                    });
                                    this.changed_mask = vec![false; this.sample_bytes.len()];
                                    this.backend.notify_success(format!(
                                        "已锁定 0x{:08X} 内存为快照 A（仅同地址读取时触发 Diff）",
                                        this.base_addr
                                    ));
                                }
                                cx.notify();
                            }));
                        if has_snap {
                            b.primary()
                        } else {
                            b
                        }
                    })
                    .child(
                        Button::new("mem-copy-hex")
                            .xsmall()
                            .ghost()
                            .disabled(self.sample_bytes.is_empty())
                            .icon(IconName::Copy)
                            .label("复制 Hex")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sample_bytes.is_empty() {
                                    return;
                                }
                                let mut out = String::new();
                                for (row, chunk) in this.sample_bytes.chunks(16).enumerate() {
                                    let addr = this.base_addr.wrapping_add((row * 16) as u32);
                                    let hex: String = chunk
                                        .iter()
                                        .map(|b| format!("{:02X}", b))
                                        .collect::<Vec<_>>()
                                        .join(" ");
                                    let asc = format_ascii_row(chunk);
                                    out.push_str(&format!(
                                        "0x{:08X}: {:<47} |{}|\n",
                                        addr, hex, asc
                                    ));
                                }
                                cx.write_to_clipboard(ClipboardItem::new_string(out));
                                this.backend
                                    .notify_success("已复制 16 字节对齐 Hex/ASCII 内存视图");
                            })),
                    )
                    .child(
                        Button::new("mem-export-bin")
                            .xsmall()
                            .ghost()
                            .disabled(self.sample_bytes.is_empty())
                            .label("导出 .bin")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sample_bytes.is_empty() {
                                    return;
                                }
                                let data = this.sample_bytes.clone();
                                let fname = format!("mem_0x{:08X}.bin", this.base_addr);
                                let backend = this.backend.clone();
                                cx.spawn(async move |_view, cx| {
                                    let saved = crate::file_dialog::run_sta_file_dialog(
                                        cx,
                                        move || {
                                            let p = rfd::FileDialog::new()
                                                .add_filter("Binary Dump", &["bin"])
                                                .set_file_name(&fname)
                                                .save_file()?;
                                            Some((p.clone(), std::fs::write(&p, &data)))
                                        },
                                    )
                                    .await;
                                    if let Some((p, res)) = saved {
                                        match res {
                                            Ok(()) => backend.notify_success(format!(
                                                "内存已导出至 {}",
                                                p.display()
                                            )),
                                            Err(e) => backend
                                                .notify_error(format!("导出失败: {}", e)),
                                        }
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(div().w(px(1.)).h(rem_px(16.)).bg(theme.border))
                    .child(
                        div()
                            .w(rem_px(165.))
                            .child(Input::new(&self.mem_search_input).xsmall()),
                    )
                    .child({
                        let b = Button::new("mem-search-mode")
                            .xsmall()
                            .label(if self.mem_search_hex {
                                "HEX搜"
                            } else {
                                "ASCII搜"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mem_search_hex = !this.mem_search_hex;
                                this.run_memory_search(cx);
                            }));
                        if !self.search_hits.is_empty() {
                            b.primary()
                        } else {
                            b.ghost()
                        }
                    })
                    .when(!self.search_hits.is_empty(), |this| {
                        this.child(
                            Tag::info()
                                .xsmall()
                                .child(format!("命中 {} 处", self.search_hits.len())),
                        )
                    })
                    .child({
                        let b = Button::new("mem-live-watch-tog")
                            .xsmall()
                            .label(if self.show_live_watch {
                                "收起 Live Watch"
                            } else {
                                "ELF Live Watch → 波形"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = !this.show_live_watch;
                                this.show_live_watch = next;
                                this.backend
                                    .config
                                    .update(move |cfg| cfg.memory_show_live_watch = next);
                                cx.notify();
                            }));
                        if self.show_live_watch {
                            b.primary()
                        } else {
                            b
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_3()
                            .gap_1()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .font_family(mono.clone())
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .pb_1()
                                    .mb_1()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .text_size(mono_px)
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .child(div().w(addr_col_w).child("Address"))
                                    .child(
                                        div()
                                            .flex_1()
                                            .child("00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F"),
                                    )
                                    .child(div().w(ascii_col_w).child("ASCII")),
                            )
                            .child(
                                div()
                                    .id("mem-hex-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_0p5()
                                            .when(self.sample_bytes.is_empty(), |box_el| {
                                                box_el.child(
                                                    div()
                                                        .p_6()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(format!(
                                                            "尚未读取目标内存（当前目标地址 0x{:08X}）。请连接 SWD 探针并点击右上角「单次读取」或「连续监控」。",
                                                            self.base_addr
                                                        )),
                                                )
                                            })
                                            .children(self.sample_bytes.chunks(16).enumerate().map(
                                                |(i, chunk)| {
                                                    let addr = self
                                                        .base_addr
                                                        .wrapping_add((i as u32) * 16);
                                                    let row_start = i * 16;
                                                    let row_end = row_start + chunk.len();
                                                    let row_changed = (0..chunk.len()).any(|j| {
                                                        self.changed_mask
                                                            .get(row_start + j)
                                                            .copied()
                                                            .unwrap_or(false)
                                                    });
                                                    let row_hit = self.search_hits.iter().any(
                                                        |&off| off >= row_start && off < row_end,
                                                    );
                                                    let hex: String = chunk
                                                        .iter()
                                                        .enumerate()
                                                        .map(|(j, b)| {
                                                            if j == 7 {
                                                                format!("{:02X}  ", b)
                                                            } else {
                                                                format!("{:02X} ", b)
                                                            }
                                                        })
                                                        .collect();
                                                    let ascii = format_ascii_row(chunk);
                                                    let first_u32 = if chunk.len() >= 4 {
                                                        Some(u32::from_le_bytes([
                                                            chunk[0], chunk[1], chunk[2], chunk[3],
                                                        ]))
                                                    } else {
                                                        None
                                                    };
                                                    h_flex()
                                                        .id(("mem-hex-row", i))
                                                        .px_1()
                                                        .py_0p5()
                                                        .rounded_sm()
                                                        .cursor_pointer()
                                                        .bg(if row_hit {
                                                            cyan.opacity(0.18)
                                                        } else if row_changed {
                                                            amber.opacity(0.12)
                                                        } else {
                                                            theme.transparent
                                                        })
                                                        .hover(|s| s.bg(theme.background))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.write_addr = addr;
                                                                this.addr_input.update(
                                                                    cx,
                                                                    |st, cx| {
                                                                        st.set_value(
                                                                            format!(
                                                                                "0x{:08X}",
                                                                                addr
                                                                            ),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                                if let Some(w) = first_u32 {
                                                                    this.write_val_input.update(
                                                                        cx,
                                                                        |st, cx| {
                                                                            st.set_value(
                                                                                format!(
                                                                                    "0x{:08X}",
                                                                                    w
                                                                                ),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .text_size(mono_px)
                                                        .child(
                                                            div()
                                                                .w(addr_col_w)
                                                                .font_semibold()
                                                                .text_color(emerald)
                                                                .child(format!("0x{:08X}", addr)),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .text_color(if row_hit {
                                                                    cyan
                                                                } else if row_changed {
                                                                    amber
                                                                } else {
                                                                    theme.foreground
                                                                })
                                                                .child(hex),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(ascii_col_w)
                                                                .text_color(cyan)
                                                                .child(ascii),
                                                        )
                                                },
                                            )),
                                    ),
                            ),
                    )
                    .when(self.show_live_watch, |this| {
                        this.child(self.render_live_watch_panel(cx))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_row_preserves_0x20_space_character() {
        let row = b"AT OK\x00\x7F!";
        assert_eq!(format_ascii_row(row), "AT OK..!");
    }
}
