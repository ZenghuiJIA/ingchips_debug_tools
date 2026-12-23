use super::common::{section_header, workspace_context_tags};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, px, Context, Hsla, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{DesktopBackend, ParsedElfArtifact};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtosKind {
    FreeRtos,
    RtThread,
    Zephyr,
    ThreadX,
    Unknown,
}

impl RtosKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::FreeRtos => "FreeRTOS",
            Self::RtThread => "RT-Thread",
            Self::Zephyr => "Zephyr RTOS",
            Self::ThreadX => "Azure ThreadX",
            Self::Unknown => "Bare-metal / 未识别",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RtosTaskSnapshot {
    pub name: String,
    pub tcb_addr: u32,
    pub priority: u32,
    pub state: String,
    pub sp_addr: u32,
    pub stack_base: Option<u32>,
    pub stack_size: Option<u32>,
    pub min_free_bytes: Option<u32>,
}

fn is_valid_sram_ptr(addr: u32) -> bool {
    (0x1000_0000..0x4000_0000).contains(&addr) && (addr & 3) == 0
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn extract_ascii_name(buf: &[u8]) -> Option<String> {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len()).min(24);
    if end == 0 {
        return None;
    }
    let slice = &buf[..end];
    if slice.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        Some(String::from_utf8_lossy(slice).trim().to_string()).filter(|s| !s.is_empty())
    } else {
        None
    }
}

/// Count contiguous RTOS fill bytes (`0xA5` for FreeRTOS, `0x23` `'#'` for RT-Thread) from `pxStack` upward.
pub fn count_stack_watermark_bytes(stack_from_bottom: &[u8], fill_byte: u8) -> u32 {
    // Skip up to 8 alignment guard bytes at bottom if compiler/port placed a canary word
    let leading_skip = if stack_from_bottom.first().copied() != Some(fill_byte)
        && stack_from_bottom.get(4..12).map_or(false, |s| s.iter().all(|&b| b == fill_byte))
    {
        4
    } else {
        0
    };
    stack_from_bottom[leading_skip..]
        .iter()
        .take_while(|&&b| b == fill_byte)
        .count() as u32
}

/// Decode standard ARM Cortex-M FreeRTOS `TCB_t` (`pxTopOfStack` at +0, followed by `xStateListItem` + `xEventListItem`,
/// then `uxPriority`, `pxStack`, and `pcTaskName[]`).
pub fn decode_freertos_tcb(tcb_addr: u32, raw: &[u8], state: &str) -> Option<RtosTaskSnapshot> {
    if raw.len() < 68 {
        return None;
    }
    let top_of_stack = read_u32_le(raw, 0)?;
    if !is_valid_sram_ptr(top_of_stack) {
        return None;
    }

    // Probe candidate offsets for `(uxPriority, pxStack, pcTaskName)` across FreeRTOS v9/v10/v11 configs
    for prio_off in (40..=84).step_by(4) {
        let Some(prio) = read_u32_le(raw, prio_off) else {
            continue;
        };
        if prio > 64 {
            continue;
        }
        let Some(px_stack) = read_u32_le(raw, prio_off + 4) else {
            continue;
        };
        if !is_valid_sram_ptr(px_stack) || px_stack > top_of_stack {
            continue;
        }
        if top_of_stack.saturating_sub(px_stack) > 256 * 1024 {
            continue;
        }
        // `pcTaskName` is either immediately at `prio_off + 8` or after optional `pxEndOfStack` / `uxCriticalNesting`
        for name_delta in [8usize, 12, 16] {
            let name_off = prio_off + name_delta;
            if name_off + 4 > raw.len() {
                continue;
            }
            if let Some(name) = extract_ascii_name(&raw[name_off..(name_off + 20).min(raw.len())]) {
                let stack_size_opt = if name_delta == 12 {
                    read_u32_le(raw, prio_off + 8)
                        .filter(|&end| end > top_of_stack && end.saturating_sub(px_stack) <= 256 * 1024)
                        .map(|end| end - px_stack)
                } else {
                    None
                };
                return Some(RtosTaskSnapshot {
                    name,
                    tcb_addr,
                    priority: prio,
                    state: state.to_string(),
                    sp_addr: top_of_stack,
                    stack_base: Some(px_stack),
                    stack_size: stack_size_opt,
                    min_free_bytes: None,
                });
            }
        }
    }

    Some(RtosTaskSnapshot {
        name: format!("Task_0x{:08X}", tcb_addr),
        tcb_addr,
        priority: 0,
        state: state.to_string(),
        sp_addr: top_of_stack,
        stack_base: None,
        stack_size: None,
        min_free_bytes: None,
    })
}

pub struct RTOSTracerView {
    backend: DesktopBackend,
    elf_file: Option<String>,
    kind: RtosKind,
    symbol_addrs: HashMap<String, (u32, u32)>,
    detected_symbols: Vec<(String, String)>,
    tasks: Vec<RtosTaskSnapshot>,
    tick_count: Option<u32>,
    is_demo_data: bool,
    busy: bool,
    status_note: String,
}

impl RTOSTracerView {
    pub fn new(backend: DesktopBackend) -> Self {
        let mut this = Self {
            backend,
            elf_file: None,
            kind: RtosKind::Unknown,
            symbol_addrs: HashMap::new(),
            detected_symbols: Vec::new(),
            tasks: Vec::new(),
            tick_count: None,
            is_demo_data: false,
            busy: false,
            status_note: "加载固件 .elf/.axf 检测 RTOS 内核符号后，点击「SWD 在线读取任务 & 栈水位」即可通过探针遍历真实 FreeRTOS / RT-Thread 任务链表与 0xA5 / '#' 栈高水位。".into(),
        };
        if let Some(art) = this.backend.workspace.current_elf() {
            this.ingest_elf_artifact(&art, None);
        }
        this
    }

    fn ingest_elf_artifact(&mut self, art: &ParsedElfArtifact, runtime_hint: Option<&str>) {
        let fname = art
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("firmware.elf")
            .to_string();
        let wanted = [
            "pxCurrentTCB",
            "uxCurrentNumberOfTasks",
            "pxReadyTasksLists",
            "xDelayedTaskList1",
            "xDelayedTaskList2",
            "xSuspendedTaskList",
            "xPendingReadyList",
            "xTickCount",
            "uxTopReadyPriority",
            "rt_current_thread",
            "rt_object_container",
            "rt_tick",
            "_kernel",
            "_tx_thread_current_ptr",
        ];
        let mut addrs = HashMap::new();
        let mut list = Vec::new();
        for sym in &art.watch_summary.symbols {
            if sym.name.contains('.') {
                continue;
            }
            if wanted.iter().any(|&w| w == sym.name) {
                addrs.insert(sym.name.clone(), (sym.address as u32, sym.size as u32));
                list.push((
                    sym.name.clone(),
                    format!("0x{:08X} ({} B)", sym.address, sym.size),
                ));
            }
        }
        for fn_sym in &art.functions {
            if matches!(
                fn_sym.name.as_str(),
                "vTaskSwitchContext" | "xTaskIncrementTick" | "rt_schedule" | "rt_thread_idle_entry" | "z_swap"
            ) {
                list.push((fn_sym.name.clone(), format!("fn @ 0x{:08X}", fn_sym.start)));
            }
        }

        let kind = if addrs.contains_key("pxCurrentTCB")
            || addrs.contains_key("pxReadyTasksLists")
            || runtime_hint.map_or(false, |h| h.to_ascii_lowercase().contains("freertos"))
        {
            RtosKind::FreeRtos
        } else if addrs.contains_key("rt_current_thread")
            || addrs.contains_key("rt_object_container")
            || runtime_hint.map_or(false, |h| h.to_ascii_lowercase().contains("rt-thread"))
        {
            RtosKind::RtThread
        } else if addrs.contains_key("_kernel")
            || runtime_hint.map_or(false, |h| h.to_ascii_lowercase().contains("zephyr"))
        {
            RtosKind::Zephyr
        } else if addrs.contains_key("_tx_thread_current_ptr")
            || runtime_hint.map_or(false, |h| h.to_ascii_lowercase().contains("threadx"))
        {
            RtosKind::ThreadX
        } else {
            RtosKind::Unknown
        };

        list.sort_by(|a, b| a.0.cmp(&b.0));
        self.elf_file = Some(fname.clone());
        self.kind = kind;
        self.symbol_addrs = addrs;
        self.detected_symbols = list;
        self.status_note = format!(
            "已从 `{}` 识别内核: {}（定位 {} 个核心控制符号）。连接 SWD 探针后可一键读取在线 TCB 与栈水位。",
            fname,
            kind.label(),
            self.detected_symbols.len()
        );
    }

    fn pick_and_detect_elf(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let picked = crate::file_dialog::run_sta_file_dialog(cx, move || {
                rfd::FileDialog::new()
                    .add_filter("ELF / AXF", &["elf", "axf"])
                    .pick_file()
            })
            .await;
            let Some(p) = picked else {
                let _ = view.update(cx, |v, cx| {
                    v.busy = false;
                    cx.notify();
                });
                return;
            };
            let ws = Arc::clone(&backend.workspace);
            let res = cx
                .background_executor()
                .spawn(async move {
                    let p_str = p.display().to_string();
                    let art = ws.load_or_get_elf(&p)?;
                    let hint = hil_runtime::symbols::dispatch(
                        "detect_rtos_kernel",
                        &json!({ "elf_path": p_str }),
                    )
                    .ok()
                    .and_then(|v| {
                        v.get("rtos_type")
                            .or_else(|| v.get("rtos"))
                            .or_else(|| v.get("kernel"))
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                    });
                    Ok::<(Arc<ParsedElfArtifact>, Option<String>), String>((art, hint))
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok((art, hint)) => {
                        v.ingest_elf_artifact(&art, hint.as_deref());
                        v.tasks.clear();
                        v.is_demo_data = false;
                        v.backend
                            .notify_success(format!("RTOS 内核符号定位完成: {}", v.kind.label()));
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("解析 ELF 失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn capture_online_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.elf_file.is_none() {
            if let Some(art) = self.backend.workspace.current_elf() {
                self.ingest_elf_artifact(&art, None);
            }
        }
        if self.symbol_addrs.is_empty() {
            self.backend
                .notify_warn("请先选择包含 FreeRTOS 或 RT-Thread 调试符号的 ELF/AXF 文件");
            return;
        }
        let kind = self.kind;
        if !matches!(kind, RtosKind::FreeRtos | RtosKind::RtThread) {
            self.backend.notify_warn(format!(
                "当前内核 {} 仅支持离线符号识别；在线 TCB 栈水位快照支持 FreeRTOS 与 RT-Thread",
                kind.label()
            ));
            return;
        }

        let syms = self.symbol_addrs.clone();
        let backend = self.backend.clone();
        let probe_id = self.backend.workspace.selected_probe_id();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        self.busy = true;
        cx.notify();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match kind {
                        RtosKind::FreeRtos => {
                            Self::read_freertos_via_swd(&backend, &syms, swd_khz, probe_id.as_deref())
                        }
                        RtosKind::RtThread => {
                            Self::read_rtthread_via_swd(&backend, &syms, swd_khz, probe_id.as_deref())
                        }
                        _ => Err("不支持的在线 RTOS 类型".into()),
                    }
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok((tasks, tick)) => {
                        let cnt = tasks.len();
                        v.tasks = tasks;
                        v.tick_count = tick;
                        v.is_demo_data = false;
                        v.status_note = format!(
                            "SWD 在线快照成功：读取到 {} 个真实 {} 任务控制块与栈高水位{}。",
                            cnt,
                            v.kind.label(),
                            tick.map(|t| format!("（SysTick = {}）", t)).unwrap_or_default()
                        );
                        v.backend.notify_success(format!(
                            "已读取 {} 个 {} 在线任务及栈水位",
                            cnt,
                            v.kind.label()
                        ));
                    }
                    Err(e) => {
                        v.backend.notify_warn(format!("SWD 读取 RTOS 快照失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn read_freertos_via_swd(
        backend: &DesktopBackend,
        syms: &HashMap<String, (u32, u32)>,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<(Vec<RtosTaskSnapshot>, Option<u32>), String> {
        let read_u32_swd = |addr: u32| -> Result<u32, String> {
            let r = backend
                .debug_probe
                .read_memory_for_probe(addr, 4, swd_khz, probe_id)?;
            read_u32_le(&r.bytes, 0).ok_or_else(|| "读取 4 字节不足".into())
        };

        let &(cur_tcb_sym, _) = syms
            .get("pxCurrentTCB")
            .ok_or_else(|| "ELF 缺少 `pxCurrentTCB` 符号".to_string())?;
        let current_tcb = read_u32_swd(cur_tcb_sym)?;
        let tick = syms
            .get("xTickCount")
            .and_then(|&(a, _)| read_u32_swd(a).ok());

        let mut discovered: Vec<(u32, &'static str)> = Vec::new();
        let mut seen_tcbs: HashSet<u32> = HashSet::new();
        if is_valid_sram_ptr(current_tcb) {
            seen_tcbs.insert(current_tcb);
            discovered.push((current_tcb, "Running"));
        }

        // Helper to walk one FreeRTOS `List_t` (20B normal or 28B integrity-checked)
        let mut walk_list = |list_addr: u32, state_label: &'static str| {
            let Ok(hdr) = backend
                .debug_probe
                .read_memory_for_probe(list_addr, 28, swd_khz, probe_id)
            else {
                return;
            };
            // Standard List_t: xListEnd.xItemValue (0xFFFFFFFF) at +8, pxNext at +12, uxNumberOfItems at +0
            // Integrity List_t: uxNumberOfItems at +4, xListEnd.xItemValue at +12, pxNext at +16
            let (n_items, list_end_addr, mut item_ptr, item_next_off, item_owner_off) =
                if read_u32_le(&hdr.bytes, 8) == Some(0xFFFF_FFFF) {
                    (
                        read_u32_le(&hdr.bytes, 0).unwrap_or(0),
                        list_addr.wrapping_add(8),
                        read_u32_le(&hdr.bytes, 12).unwrap_or(0),
                        4usize,
                        12usize,
                    )
                } else if read_u32_le(&hdr.bytes, 12) == Some(0xFFFF_FFFF) {
                    (
                        read_u32_le(&hdr.bytes, 4).unwrap_or(0),
                        list_addr.wrapping_add(12),
                        read_u32_le(&hdr.bytes, 16).unwrap_or(0),
                        8usize,
                        16usize,
                    )
                } else {
                    return;
                };

            let mut visited_nodes = HashSet::new();
            for _ in 0..n_items.min(32) {
                if item_ptr == 0
                    || item_ptr == list_end_addr
                    || !is_valid_sram_ptr(item_ptr)
                    || !visited_nodes.insert(item_ptr)
                {
                    break;
                }
                let Ok(node) = backend
                    .debug_probe
                    .read_memory_for_probe(item_ptr, 24, swd_khz, probe_id)
                else {
                    break;
                };
                if let Some(owner) = read_u32_le(&node.bytes, item_owner_off) {
                    if is_valid_sram_ptr(owner) && seen_tcbs.insert(owner) {
                        discovered.push((owner, state_label));
                    }
                }
                item_ptr = read_u32_le(&node.bytes, item_next_off).unwrap_or(0);
            }
        };

        if let Some(&(ready_base, ready_total_sz)) = syms.get("pxReadyTasksLists") {
            let stride = if ready_total_sz > 0 && ready_total_sz % 28 == 0 && ready_total_sz % 20 != 0 {
                28u32
            } else {
                20u32
            };
            let count = (ready_total_sz / stride).clamp(1, 32);
            for i in 0..count {
                walk_list(ready_base.wrapping_add(i * stride), "Ready");
            }
        }
        for (sym_name, st) in [
            ("xDelayedTaskList1", "Blocked"),
            ("xDelayedTaskList2", "Blocked"),
            ("xPendingReadyList", "Ready"),
            ("xSuspendedTaskList", "Suspended"),
        ] {
            if let Some(&(addr, _)) = syms.get(sym_name) {
                walk_list(addr, st);
            }
        }

        let mut snapshots = Vec::new();
        for (tcb_addr, st) in discovered.into_iter().take(32) {
            let Ok(tcb_mem) = backend
                .debug_probe
                .read_memory_for_probe(tcb_addr, 112, swd_khz, probe_id)
            else {
                continue;
            };
            if let Some(mut snap) = decode_freertos_tcb(tcb_addr, &tcb_mem.bytes, st) {
                if let Some(stack_base) = snap.stack_base {
                    let max_scan = snap
                        .sp_addr
                        .saturating_sub(stack_base)
                        .clamp(64, 4096) as usize;
                    if let Ok(stk) = backend.debug_probe.read_memory_for_probe(
                        stack_base,
                        max_scan,
                        swd_khz,
                        probe_id,
                    ) {
                        snap.min_free_bytes = Some(count_stack_watermark_bytes(&stk.bytes, 0xA5));
                    }
                }
                snapshots.push(snap);
            }
        }

        if snapshots.is_empty() {
            return Err("未在目标 SRAM 中读取到有效 FreeRTOS TCB（调度器可能尚未启动）".into());
        }
        snapshots.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.name.cmp(&b.name)));
        Ok((snapshots, tick))
    }

    fn read_rtthread_via_swd(
        backend: &DesktopBackend,
        syms: &HashMap<String, (u32, u32)>,
        swd_khz: u32,
        probe_id: Option<&str>,
    ) -> Result<(Vec<RtosTaskSnapshot>, Option<u32>), String> {
        let read_u32_swd = |addr: u32| -> Result<u32, String> {
            let r = backend
                .debug_probe
                .read_memory_for_probe(addr, 4, swd_khz, probe_id)?;
            read_u32_le(&r.bytes, 0).ok_or_else(|| "读取 4 字节不足".into())
        };

        let cur_thr = syms
            .get("rt_current_thread")
            .and_then(|&(a, _)| read_u32_swd(a).ok())
            .unwrap_or(0);
        let tick = syms
            .get("rt_tick")
            .and_then(|&(a, _)| read_u32_swd(a).ok());

        let mut thread_addrs: Vec<u32> = Vec::new();
        let mut seen = HashSet::new();
        if is_valid_sram_ptr(cur_thr) && seen.insert(cur_thr) {
            thread_addrs.push(cur_thr);
        }

        // `rt_object_container[0]` (Thread class): `type` (+0), `object_list.next` (+4), `object_list.prev` (+8)
        if let Some(&(cont_addr, _)) = syms.get("rt_object_container") {
            let list_head = cont_addr.wrapping_add(4);
            if let Ok(mut node_ptr) = read_u32_swd(list_head) {
                let mut visited = HashSet::new();
                for _ in 0..32 {
                    if node_ptr == 0
                        || node_ptr == list_head
                        || !is_valid_sram_ptr(node_ptr)
                        || !visited.insert(node_ptr)
                    {
                        break;
                    }
                    // `rt_object.list` is at offset +12 when `RT_NAME_MAX == 8` (default)
                    let thr_base = node_ptr.wrapping_sub(12);
                    if is_valid_sram_ptr(thr_base) && seen.insert(thr_base) {
                        thread_addrs.push(thr_base);
                    }
                    let Ok(next_ptr) = read_u32_swd(node_ptr) else {
                        break;
                    };
                    node_ptr = next_ptr;
                }
            }
        }

        let mut out = Vec::new();
        for thr in thread_addrs.into_iter().take(32) {
            let Ok(raw) = backend
                .debug_probe
                .read_memory_for_probe(thr, 96, swd_khz, probe_id)
            else {
                continue;
            };
            let name = extract_ascii_name(&raw.bytes[0..16])
                .unwrap_or_else(|| format!("rt_thr_0x{:08X}", thr));
            // Locate `(sp, entry, parameter, stack_addr, stack_size)` tuple inside `struct rt_thread`
            let mut found = None;
            for sp_off in (20..=48).step_by(4) {
                let Some(sp) = read_u32_le(&raw.bytes, sp_off) else {
                    continue;
                };
                let Some(stack_addr) = read_u32_le(&raw.bytes, sp_off + 12) else {
                    continue;
                };
                let Some(stack_size) = read_u32_le(&raw.bytes, sp_off + 16) else {
                    continue;
                };
                if is_valid_sram_ptr(sp)
                    && is_valid_sram_ptr(stack_addr)
                    && (128..=262_144).contains(&stack_size)
                    && sp >= stack_addr
                    && sp <= stack_addr.saturating_add(stack_size)
                {
                    let stat = raw.bytes.get(sp_off + 21).copied().unwrap_or(0) & 0x07;
                    let prio = raw.bytes.get(sp_off + 22).copied().unwrap_or(0) as u32;
                    found = Some((sp, stack_addr, stack_size, stat, prio));
                    break;
                }
            }
            if let Some((sp, stack_addr, stack_size, stat, prio)) = found {
                let state = if thr == cur_thr {
                    "Running"
                } else {
                    match stat {
                        0x01 => "Ready",
                        0x02 => "Suspended",
                        0x03 => "Running",
                        0x04 => "Closed",
                        _ => "Init",
                    }
                };
                let scan_len = (stack_size as usize).min(4096);
                let min_free = backend
                    .debug_probe
                    .read_memory_for_probe(stack_addr, scan_len, swd_khz, probe_id)
                    .ok()
                    .map(|r| count_stack_watermark_bytes(&r.bytes, b'#'));
                out.push(RtosTaskSnapshot {
                    name,
                    tcb_addr: thr,
                    priority: prio,
                    state: state.into(),
                    sp_addr: sp,
                    stack_base: Some(stack_addr),
                    stack_size: Some(stack_size),
                    min_free_bytes: min_free,
                });
            }
        }
        if out.is_empty() {
            return Err("未在目标 SRAM 中读取到有效 RT-Thread 线程控制块".into());
        }
        Ok((out, tick))
    }

    fn load_demo_snapshot(&mut self, cx: &mut Context<Self>) {
        self.is_demo_data = true;
        if self.kind == RtosKind::Unknown {
            self.kind = RtosKind::FreeRtos;
        }
        self.tick_count = Some(148_250);
        self.tasks = vec![
            RtosTaskSnapshot {
                name: "ble_ll_host".into(),
                tcb_addr: 0x2000_2140,
                priority: 5,
                state: "Running".into(),
                sp_addr: 0x2000_28C0,
                stack_base: Some(0x2000_2200),
                stack_size: Some(2048),
                min_free_bytes: Some(612),
            },
            RtosTaskSnapshot {
                name: "sensor_Fusion".into(),
                tcb_addr: 0x2000_3100,
                priority: 4,
                state: "Ready".into(),
                sp_addr: 0x2000_3520,
                stack_base: Some(0x2000_3180),
                stack_size: Some(1024),
                min_free_bytes: Some(148),
            },
            RtosTaskSnapshot {
                name: "Tmr Svc".into(),
                tcb_addr: 0x2000_1980,
                priority: 3,
                state: "Blocked".into(),
                sp_addr: 0x2000_1D10,
                stack_base: Some(0x2000_1A00),
                stack_size: Some(1024),
                min_free_bytes: Some(744),
            },
            RtosTaskSnapshot {
                name: "IDLE".into(),
                tcb_addr: 0x2000_1400,
                priority: 0,
                state: "Ready".into(),
                sp_addr: 0x2000_1610,
                stack_base: Some(0x2000_1480),
                stack_size: Some(512),
                min_free_bytes: Some(396),
            },
        ];
        self.status_note =
            "[SIM 离线演示数据] 下表仅用于无硬件时预览栈高水位告警样式，绝不混充真实 SWD 采样。".into();
        cx.notify();
    }

    #[cfg(test)]
    pub fn test_decode_tcb_and_populate(&mut self, cx: &mut Context<Self>) -> (usize, u32) {
        // Build a synthetic Cortex-M FreeRTOS TCB buffer and run real `decode_freertos_tcb` + watermark counter
        let mut raw = vec![0u8; 96];
        raw[0..4].copy_from_slice(&0x2000_2180u32.to_le_bytes()); // pxTopOfStack
        raw[44..48].copy_from_slice(&3u32.to_le_bytes()); // uxPriority = 3
        raw[48..52].copy_from_slice(&0x2000_2000u32.to_le_bytes()); // pxStack
        raw[52..56].copy_from_slice(&0x2000_2400u32.to_le_bytes()); // pxEndOfStack (1024B)
        raw[56..64].copy_from_slice(b"BleTask\0");
        let mut task = decode_freertos_tcb(0x2000_1800, &raw, "Running").expect("decode TCB");
        let mut stack_buf = vec![0xA5u8; 256];
        stack_buf.extend_from_slice(&[0x12; 128]);
        let wm = count_stack_watermark_bytes(&stack_buf, 0xA5);
        task.min_free_bytes = Some(wm);
        self.kind = RtosKind::FreeRtos;
        self.is_demo_data = false;
        self.tick_count = Some(12345);
        self.tasks = vec![task];
        self.status_note = "Decoded FreeRTOS TCB snapshot".into();
        cx.notify();
        (self.tasks.len(), wm)
    }
}

impl Render for RTOSTracerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let purple: Hsla = sem.purple;

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(section_header(
                        IconName::Inspector,
                        purple,
                        "RTOS 任务与栈水位追踪器",
                        "ELF 内核符号定位 + FreeRTOS / RT-Thread 在线 SWD 任务链表与栈高水位快照",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(workspace_context_tags(&self.backend)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .when_some(self.elf_file.clone(), |this, f| {
                        this.child(Tag::success().xsmall().child(f))
                    })
                    .child(Tag::info().xsmall().child(self.kind.label()))
                    .when(self.is_demo_data, |this| {
                        this.child(Tag::warning().xsmall().child("SIM 离线演示快照"))
                    })
                    .when_some(self.tick_count, |this, t| {
                        this.child(Tag::secondary().xsmall().child(format!("Tick: {}", t)))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("rtos-elf")
                            .xsmall()
                            .label("选择 ELF/AXF")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.pick_and_detect_elf(cx))),
                    )
                    .child(
                        Button::new("rtos-sim")
                            .xsmall()
                            .ghost()
                            .label("离线演示 [SIM]")
                            .on_click(cx.listener(|this, _, _, cx| this.load_demo_snapshot(cx))),
                    )
                    .child(
                        Button::new("rtos-swd-snap")
                            .small()
                            .primary()
                            .disabled(self.busy)
                            .label(if self.busy {
                                "读取中..."
                            } else {
                                "SWD 在线读取任务 & 栈水位"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.capture_online_snapshot(cx)
                            })),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(self.status_note.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Task & Stack Watermark table
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .text_size(rem_px(11.))
                                    .font_bold()
                                    .text_color(theme.muted_foreground)
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(div().w(rem_px(140.)).child("任务名称"))
                                    .child(div().w(rem_px(60.)).child("优先级"))
                                    .child(div().w(rem_px(86.)).child("状态"))
                                    .child(div().w(rem_px(190.)).child("TCB / 当前 SP"))
                                    .child(div().flex_1().child("栈底高水位 (0xA5 / '#' 剩余空间)")),
                            )
                            .child(
                                div()
                                    .id("rtos-task-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(if self.tasks.is_empty() {
                                        div()
                                            .p_6()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("尚未读取在线任务。请加载含符号的 ELF 并点击右上角「SWD 在线读取任务 & 栈水位」（或点击「离线演示 [SIM]」预览视图）。")
                                            .into_any_element()
                                    } else {
                                        v_flex()
                                            .gap_1p5()
                                            .children(self.tasks.iter().map(|t| {
                                                let st_color = match t.state.as_str() {
                                                    "Running" => sem.success,
                                                    "Ready" => sem.info,
                                                    "Blocked" => sem.warning,
                                                    _ => theme.muted_foreground,
                                                };
                                                let low_stack =
                                                    t.min_free_bytes.map_or(false, |b| b < 192);
                                                let wm_color = if low_stack {
                                                    sem.danger
                                                } else {
                                                    sem.success
                                                };
                                                let wm_text = match (t.min_free_bytes, t.stack_size)
                                                {
                                                    (Some(free), Some(sz)) if sz > 0 => {
                                                        let used_pct = ((sz.saturating_sub(free)
                                                            as f32
                                                            / sz as f32)
                                                            * 100.0)
                                                            .clamp(0.0, 100.0);
                                                        format!(
                                                            "最小剩余 {} B / {} B (峰值占用 {:.0}%)",
                                                            free, sz, used_pct
                                                        )
                                                    }
                                                    (Some(free), _) => {
                                                        format!("最小剩余 {} B (0xA5 连续未触达)", free)
                                                    }
                                                    _ => "未开启栈填充或栈底未知".into(),
                                                };
                                                let used_ratio =
                                                    match (t.min_free_bytes, t.stack_size) {
                                                        (Some(free), Some(sz)) if sz > 0 => {
                                                            (sz.saturating_sub(free) as f32
                                                                / sz as f32)
                                                                .clamp(0.04, 1.0)
                                                        }
                                                        (Some(free), _) => {
                                                            (1.0 - (free as f32 / 2048.0))
                                                                .clamp(0.08, 0.95)
                                                        }
                                                        _ => 0.0,
                                                    };

                                                h_flex()
                                                    .px_2p5()
                                                    .py_2()
                                                    .items_center()
                                                    .rounded_lg()
                                                    .bg(theme.background)
                                                    .border_1()
                                                    .border_color(if low_stack {
                                                        sem.danger.opacity(0.55)
                                                    } else {
                                                        theme.border
                                                    })
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .w(rem_px(140.))
                                                            .truncate()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .font_bold()
                                                            .child(t.name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(rem_px(60.))
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .child(format!("P{}", t.priority)),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(rem_px(86.))
                                                            .font_semibold()
                                                            .text_color(st_color)
                                                            .child(t.state.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(rem_px(190.))
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_size(rem_px(11.))
                                                            .text_color(theme.muted_foreground)
                                                            .child(format!(
                                                                "0x{:08X} / 0x{:08X}",
                                                                t.tcb_addr, t.sp_addr
                                                            )),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_size(rem_px(11.))
                                                                    .font_semibold()
                                                                    .text_color(wm_color)
                                                                    .child(wm_text),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(px(5.))
                                                                    .rounded_full()
                                                                    .bg(theme.border)
                                                                    .overflow_hidden()
                                                                    .child(
                                                                        div()
                                                                            .h_full()
                                                                            .w(gpui::relative(
                                                                                used_ratio,
                                                                            ))
                                                                            .bg(wm_color),
                                                                    ),
                                                            ),
                                                    )
                                            }))
                                            .into_any_element()
                                    }),
                            ),
                    )
                    // Right: Kernel symbol anchor panel
                    .child(
                        v_flex()
                            .w(rem_px(250.))
                            .h_full()
                            .flex_shrink_0()
                            .p_3()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(purple)
                                    .child("ELF 内核符号锚点"),
                            )
                            .child(
                                div()
                                    .id("rtos-sym-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex().gap_1p5().children(
                                            self.detected_symbols.iter().map(|(sym, info)| {
                                                v_flex()
                                                    .px_2()
                                                    .py_1p5()
                                                    .rounded_md()
                                                    .bg(theme.background)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .child(
                                                        div()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_size(rem_px(11.))
                                                            .font_semibold()
                                                            .child(sym.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_size(rem_px(10.5))
                                                            .text_color(purple)
                                                            .child(info.clone()),
                                                    )
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_freertos_tcb_and_stack_watermark_bytes() {
        let mut raw = vec![0u8; 96];
        // +0: pxTopOfStack = 0x2000_2600
        raw[0..4].copy_from_slice(&0x2000_2600u32.to_le_bytes());
        // +44: uxPriority = 4, +48: pxStack = 0x2000_2200, +52: pcTaskName = "ble_host\0"
        raw[44..48].copy_from_slice(&4u32.to_le_bytes());
        raw[48..52].copy_from_slice(&0x2000_2200u32.to_le_bytes());
        raw[52..61].copy_from_slice(b"ble_host\0");

        let decoded = decode_freertos_tcb(0x2000_2100, &raw, "Running").expect("valid TCB");
        assert_eq!(decoded.name, "ble_host");
        assert_eq!(decoded.priority, 4);
        assert_eq!(decoded.stack_base, Some(0x2000_2200));

        let mut stack = vec![0xA5u8; 128];
        stack.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(count_stack_watermark_bytes(&stack, 0xA5), 128);
    }
}
