use super::common::{parse_hex_u32_strict, section_header, workspace_context_tags};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, Context, Entity, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::DesktopBackend;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SvdField {
    pub name: String,
    pub bit_offset: u8,
    pub bit_width: u8,
    pub access: String,
    pub modified_write: Option<String>,
    pub desc: String,
}

#[derive(Clone, Debug)]
pub struct SvdReg {
    pub name: String,
    pub offset: u32,
    pub value: Option<u32>,
    pub access: String,
    pub read_action: Option<String>,
    pub desc: String,
    pub fields: Vec<SvdField>,
}

#[derive(Clone, Debug)]
pub struct SvdPeripheral {
    pub name: String,
    pub base_addr: u32,
    pub regs: Vec<SvdReg>,
}

// ============================================================================
// Single-Pass O(|XML|) Lightweight CMSIS-SVD DOM & Peripheral/Register Parser
// ============================================================================
struct XmlElem {
    tag: String,
    derived_from: Option<String>,
    text: String,
    children: Vec<usize>,
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.trim().to_string();
    }
    s.trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_xml_arena(xml: &str) -> Result<(Vec<XmlElem>, usize), String> {
    let bytes = xml.as_bytes();
    let len = bytes.len();
    let mut arena: Vec<XmlElem> = Vec::with_capacity(1024);
    arena.push(XmlElem {
        tag: "__root__".into(),
        derived_from: None,
        text: String::new(),
        children: Vec::new(),
    });
    let mut stack: Vec<usize> = vec![0];
    let mut i = 0usize;

    while i < len {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            if let Some(&top) = stack.last() {
                if top != 0 {
                    let t = &xml[i..];
                    if !t.trim().is_empty() {
                        arena[top].text.push_str(&unescape_xml(t));
                    }
                }
            }
            break;
        };
        if rel_lt > 0 {
            if let Some(&top) = stack.last() {
                if top != 0 && arena[top].children.is_empty() {
                    let t = &xml[i..i + rel_lt];
                    if !t.trim().is_empty() {
                        arena[top].text.push_str(&unescape_xml(t));
                    }
                }
            }
        }
        let lt = i + rel_lt;
        if lt + 4 <= len && &bytes[lt..lt + 4] == b"<!--" {
            let end = xml[lt + 4..]
                .find("-->")
                .map(|p| lt + 4 + p + 3)
                .unwrap_or(len);
            i = end;
            continue;
        }
        if lt + 9 <= len && &bytes[lt..lt + 9] == b"<![CDATA[" {
            let end_pos = xml[lt + 9..].find("]]>").unwrap_or(len - (lt + 9));
            if let Some(&top) = stack.last() {
                arena[top].text.push_str(xml[lt + 9..lt + 9 + end_pos].trim());
            }
            i = (lt + 9 + end_pos + 3).min(len);
            continue;
        }
        if lt + 2 <= len && (bytes[lt + 1] == b'?' || bytes[lt + 1] == b'!') {
            let end = bytes[lt + 2..]
                .iter()
                .position(|&b| b == b'>')
                .map(|p| lt + 2 + p + 1)
                .unwrap_or(len);
            i = end;
            continue;
        }
        let Some(rel_gt) = bytes[lt + 1..].iter().position(|&b| b == b'>') else {
            break;
        };
        let gt = lt + 1 + rel_gt;
        let inner = xml[lt + 1..gt].trim();
        i = gt + 1;
        if inner.is_empty() {
            continue;
        }
        if let Some(close_name) = inner.strip_prefix('/') {
            let cname = close_name.trim();
            if stack.len() > 1 && arena[*stack.last().unwrap()].tag == cname {
                stack.pop();
            }
            continue;
        }
        let self_closing = inner.ends_with('/');
        let clean = if self_closing {
            inner[..inner.len() - 1].trim()
        } else {
            inner
        };
        let mut parts = clean.splitn(2, char::is_whitespace);
        let tag_name = parts.next().unwrap_or("").trim();
        if tag_name.is_empty() {
            continue;
        }
        let attr_str = parts.next().unwrap_or("").trim();
        let derived_from = extract_derived_from_attr(attr_str);
        let idx = arena.len();
        arena.push(XmlElem {
            tag: tag_name.to_string(),
            derived_from,
            text: String::new(),
            children: Vec::new(),
        });
        if let Some(&parent) = stack.last() {
            arena[parent].children.push(idx);
        }
        if !self_closing {
            stack.push(idx);
        }
    }
    let dev_idx = arena[0]
        .children
        .iter()
        .copied()
        .find(|&c| arena[c].tag == "device")
        .ok_or_else(|| "SVD XML 缺少 <device> 根节点".to_string())?;
    Ok((arena, dev_idx))
}

fn extract_derived_from_attr(attr_str: &str) -> Option<String> {
    let pos = attr_str.find("derivedFrom")?;
    let rest = attr_str[pos + "derivedFrom".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after_q = &rest[quote.len_utf8()..];
    let end = after_q.find(quote)?;
    let val = after_q[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn parse_svd_num(s: &str) -> Option<u64> {
    let t = s.trim();
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else if let Some(b) = t.strip_prefix('#') {
        u64::from_str_radix(b, 2).ok()
    } else {
        t.parse::<u64>().ok()
    }
}

fn child_elem(arena: &[XmlElem], node: usize, tag: &str) -> Option<usize> {
    arena[node]
        .children
        .iter()
        .copied()
        .find(|&c| arena[c].tag == tag)
}

fn child_text<'a>(arena: &'a [XmlElem], node: usize, tag: &str) -> Option<&'a str> {
    child_elem(arena, node, tag)
        .map(|c| arena[c].text.as_str())
        .filter(|s| !s.is_empty())
}

/// Parse an entire `.svd` XML document in ONE single linear pass (fixing the O(N * |XML|) freeze).
pub fn parse_svd_xml_single_pass(xml: &str) -> Result<Vec<SvdPeripheral>, String> {
    if xml.len() > 32 * 1024 * 1024 {
        return Err("SVD 文件超过 32 MiB 限制".into());
    }
    let (arena, dev_idx) = parse_xml_arena(xml)?;
    let dev_access = child_text(&arena, dev_idx, "access").unwrap_or("read-write");
    let periphs_node = child_elem(&arena, dev_idx, "peripherals")
        .ok_or_else(|| "SVD 中未找到 <peripherals> 节点".to_string())?;

    let periph_nodes: Vec<usize> = arena[periphs_node]
        .children
        .iter()
        .copied()
        .filter(|&c| arena[c].tag == "peripheral")
        .collect();

    let mut periph_by_name: HashMap<String, usize> = HashMap::with_capacity(periph_nodes.len());
    for &pn in &periph_nodes {
        if let Some(nm) = child_text(&arena, pn, "name") {
            periph_by_name.insert(nm.to_string(), pn);
        }
    }

    let mut out = Vec::with_capacity(periph_nodes.len());
    for &pn in &periph_nodes {
        let Some(pname) = child_text(&arena, pn, "name") else {
            continue;
        };
        let base_addr = resolve_periph_tag(&arena, pn, &periph_by_name, "baseAddress", 0)
            .and_then(parse_svd_num)
            .unwrap_or(0) as u32;
        let p_access = resolve_periph_tag(&arena, pn, &periph_by_name, "access", 0)
            .unwrap_or(dev_access);
        let Some(regs_container) = resolve_periph_regs_node(&arena, pn, &periph_by_name, 0) else {
            continue;
        };

        let mut regs = Vec::new();
        walk_svd_registers(
            &arena,
            regs_container,
            base_addr,
            base_addr,
            "",
            p_access,
            &mut regs,
            0,
        );
        if !regs.is_empty() {
            regs.sort_by_key(|r| r.offset);
            out.push(SvdPeripheral {
                name: pname.to_string(),
                base_addr,
                regs,
            });
        }
    }

    if out.is_empty() {
        Err("未从 SVD 解析出有效外设寄存器定义".into())
    } else {
        Ok(out)
    }
}

fn resolve_periph_tag<'a>(
    arena: &'a [XmlElem],
    p_node: usize,
    by_name: &HashMap<String, usize>,
    tag: &str,
    depth: usize,
) -> Option<&'a str> {
    if depth > 8 {
        return None;
    }
    if let Some(v) = child_text(arena, p_node, tag) {
        return Some(v);
    }
    let base_name = arena[p_node].derived_from.as_deref()?;
    let &base_node = by_name.get(base_name)?;
    resolve_periph_tag(arena, base_node, by_name, tag, depth + 1)
}

fn resolve_periph_regs_node(
    arena: &[XmlElem],
    p_node: usize,
    by_name: &HashMap<String, usize>,
    depth: usize,
) -> Option<usize> {
    if depth > 8 {
        return None;
    }
    if let Some(rn) = child_elem(arena, p_node, "registers") {
        return Some(rn);
    }
    let base_name = arena[p_node].derived_from.as_deref()?;
    let &base_node = by_name.get(base_name)?;
    resolve_periph_regs_node(arena, base_node, by_name, depth + 1)
}

#[allow(clippy::too_many_arguments)]
fn walk_svd_registers(
    arena: &[XmlElem],
    container: usize,
    periph_base: u32,
    cluster_base: u32,
    prefix: &str,
    inherited_access: &str,
    out: &mut Vec<SvdReg>,
    depth: usize,
) {
    if depth > 12 || out.len() >= 10_000 {
        return;
    }
    // Index sibling registers for register-level `derivedFrom`
    let mut sibling_by_name: HashMap<&str, usize> = HashMap::new();
    for &c in &arena[container].children {
        if arena[c].tag == "register" {
            if let Some(nm) = child_text(arena, c, "name") {
                sibling_by_name.insert(nm, c);
            }
        }
    }

    for &node in &arena[container].children {
        let is_reg = arena[node].tag == "register";
        let is_cluster = arena[node].tag == "cluster";
        if !is_reg && !is_cluster {
            continue;
        }
        let Some(raw_name) = child_text(arena, node, "name") else {
            continue;
        };
        let base_reg = arena[node]
            .derived_from
            .as_deref()
            .and_then(|d| sibling_by_name.get(d.rsplit('.').next().unwrap_or(d)).copied());
        let reg_text = |tag: &str| -> Option<&str> {
            child_text(arena, node, tag).or_else(|| base_reg.and_then(|b| child_text(arena, b, tag)))
        };

        let Some(off_u64) = reg_text("addressOffset").and_then(parse_svd_num) else {
            continue;
        };
        let dim = reg_text("dim").and_then(parse_svd_num).unwrap_or(1).clamp(1, 512);
        let dim_inc = reg_text("dimIncrement").and_then(parse_svd_num).unwrap_or(4);
        let dim_indices = reg_text("dimIndex").map(expand_dim_indices);
        let access = reg_text("access").unwrap_or(inherited_access);

        for idx in 0..dim {
            let label = dim_indices
                .as_ref()
                .and_then(|v| v.get(idx as usize).cloned())
                .unwrap_or_else(|| idx.to_string());
            let inst_name = if dim > 1 {
                raw_name.replace("%s", &label)
            } else {
                raw_name.to_string()
            };
            let full_name = format!("{}{}", prefix, inst_name);
            let abs_addr = cluster_base
                .wrapping_add(off_u64 as u32)
                .wrapping_add((idx.saturating_mul(dim_inc)) as u32);

            if is_cluster {
                walk_svd_registers(
                    arena,
                    node,
                    periph_base,
                    abs_addr,
                    &format!("{}.", full_name),
                    access,
                    out,
                    depth + 1,
                );
                continue;
            }

            let read_action = reg_text("readAction").map(str::to_string);
            let reg_mw = reg_text("modifiedWriteValues").map(str::to_string);
            let mut desc = reg_text("description").unwrap_or("").to_string();
            let fields_node = child_elem(arena, node, "fields")
                .or_else(|| base_reg.and_then(|b| child_elem(arena, b, "fields")));
            let mut parsed_fields = Vec::new();
            if let Some(fn_container) = fields_node {
                let mut summary = Vec::new();
                for &fnode in &arena[fn_container].children {
                    if arena[fnode].tag != "field" {
                        continue;
                    }
                    let Some(fname) = child_text(arena, fnode, "name") else {
                        continue;
                    };
                    let Some((bo, bw)) = parse_field_bit_range(arena, fnode) else {
                        continue;
                    };
                    let faccess = child_text(arena, fnode, "access")
                        .unwrap_or(access)
                        .to_string();
                    let fmw = child_text(arena, fnode, "modifiedWriteValues")
                        .map(str::to_string)
                        .or_else(|| reg_mw.clone());
                    let fdesc = child_text(arena, fnode, "description")
                        .unwrap_or("")
                        .to_string();
                    if summary.len() < 6 {
                        summary.push(if bw == 1 {
                            format!("{}[{}]", fname, bo)
                        } else {
                            format!("{}[{}:{}]", fname, bo + bw - 1, bo)
                        });
                    }
                    parsed_fields.push(SvdField {
                        name: fname.to_string(),
                        bit_offset: bo,
                        bit_width: bw,
                        access: faccess,
                        modified_write: fmw,
                        desc: fdesc,
                    });
                }
                if !summary.is_empty() {
                    if !desc.is_empty() {
                        desc.push_str(" | ");
                    }
                    desc.push_str(&summary.join(", "));
                }
            }
            parsed_fields.sort_by_key(|f| f.bit_offset);
            out.push(SvdReg {
                name: full_name,
                offset: abs_addr.wrapping_sub(periph_base),
                value: None,
                access: access.to_string(),
                read_action,
                desc,
                fields: parsed_fields,
            });
        }
    }
}

fn expand_dim_indices(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let tok = part.trim();
        if let Some((a, b)) = tok.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                if lo <= hi && hi - lo < 512 {
                    for v in lo..=hi {
                        out.push(v.to_string());
                    }
                    continue;
                }
            } else if a.trim().len() == 1 && b.trim().len() == 1 {
                let ca = a.trim().as_bytes()[0];
                let cb = b.trim().as_bytes()[0];
                if ca <= cb && cb - ca < 64 {
                    for c in ca..=cb {
                        out.push((c as char).to_string());
                    }
                    continue;
                }
            }
        }
        out.push(tok.to_string());
    }
    out
}

fn parse_field_bit_range(arena: &[XmlElem], fnode: usize) -> Option<(u8, u8)> {
    if let Some(br) = child_text(arena, fnode, "bitRange") {
        let clean = br.trim().trim_matches(['[', ']']);
        let (msb_s, lsb_s) = clean.split_once(':')?;
        let msb = parse_svd_num(msb_s)? as u8;
        let lsb = parse_svd_num(lsb_s)? as u8;
        if msb >= lsb && msb < 32 {
            return Some((lsb, msb - lsb + 1));
        }
    }
    if let (Some(lsb_s), Some(msb_s)) = (
        child_text(arena, fnode, "lsb"),
        child_text(arena, fnode, "msb"),
    ) {
        let lsb = parse_svd_num(lsb_s)? as u8;
        let msb = parse_svd_num(msb_s)? as u8;
        if msb >= lsb && msb < 32 {
            return Some((lsb, msb - lsb + 1));
        }
    }
    let bo = parse_svd_num(child_text(arena, fnode, "bitOffset")?)? as u8;
    let bw = parse_svd_num(child_text(arena, fnode, "bitWidth")?)? as u8;
    if bw > 0 && bo.saturating_add(bw) <= 32 {
        Some((bo, bw))
    } else {
        None
    }
}

// ============================================================================
// SVD Register Inspector View
// ============================================================================
pub struct SvdRegisterInspectorView {
    backend: DesktopBackend,
    peripherals: Vec<SvdPeripheral>,
    selected_idx: usize,
    selected_reg_idx: usize,
    selected_field_idx: Option<usize>,
    staged_write_val: Option<u32>,
    pack_path: Option<PathBuf>,
    pack_devices: Vec<String>,
    pack_device_idx: usize,
    svd_gen: u64,
    is_busy: bool,
    search_input: Entity<InputState>,
    write_reg_input: Entity<InputState>,
    field_val_input: Entity<InputState>,
    loaded_svd_file: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl SvdRegisterInspectorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索外设、寄存器或位域名称..."));
        let write_reg_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("待写 32-bit 值如 0x00000301"));
        let field_val_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("多位位域值 (如 0x3 或 5)"));

        let s_sub = cx.subscribe_in(&search_input, window, |_this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change | InputEvent::PressEnter { .. }) {
                cx.notify();
            }
        });
        let w_sub = cx.subscribe_in(&write_reg_input, window, |this, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let raw = inp.read(cx).value().to_string();
                if let Ok(v) = parse_hex_u32_strict(&raw) {
                    this.staged_write_val = Some(v);
                    cx.notify();
                }
            }
        });
        let f_sub = cx.subscribe_in(&field_val_input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.apply_multibit_field_edit(window, cx);
            }
        });

        Self {
            backend,
            peripherals: vec![
                SvdPeripheral {
                    name: "UART0".into(),
                    base_addr: 0x4000_1000,
                    regs: vec![
                        SvdReg {
                            name: "DATA".into(),
                            offset: 0x00,
                            value: None,
                            access: "read-write".into(),
                            read_action: Some("clear".into()),
                            desc: "RW (readAction=clear) · TX/RX FIFO — 批量读取自动跳过防弹出".into(),
                            fields: Vec::new(),
                        },
                        SvdReg {
                            name: "FR".into(),
                            offset: 0x18,
                            value: None,
                            access: "read-only".into(),
                            read_action: None,
                            desc: "RO · TXFE / RXFE / BUSY Flag Register".into(),
                            fields: vec![
                                SvdField { name: "BUSY".into(), bit_offset: 3, bit_width: 1, access: "read-only".into(), modified_write: None, desc: "UART Busy".into() },
                                SvdField { name: "RXFE".into(), bit_offset: 4, bit_width: 1, access: "read-only".into(), modified_write: None, desc: "RX FIFO Empty".into() },
                                SvdField { name: "TXFF".into(), bit_offset: 5, bit_width: 1, access: "read-only".into(), modified_write: None, desc: "TX FIFO Full".into() },
                            ],
                        },
                        SvdReg {
                            name: "LCR_H".into(),
                            offset: 0x2C,
                            value: None,
                            access: "read-write".into(),
                            read_action: None,
                            desc: "RW · Line Control Register".into(),
                            fields: vec![
                                SvdField { name: "PEN".into(), bit_offset: 1, bit_width: 1, access: "read-write".into(), modified_write: None, desc: "Parity Enable".into() },
                                SvdField { name: "FEN".into(), bit_offset: 4, bit_width: 1, access: "read-write".into(), modified_write: None, desc: "Enable FIFOs".into() },
                                SvdField { name: "WLEN".into(), bit_offset: 5, bit_width: 2, access: "read-write".into(), modified_write: None, desc: "Word Length (0..3)".into() },
                            ],
                        },
                        SvdReg {
                            name: "CR".into(),
                            offset: 0x30,
                            value: None,
                            access: "read-write".into(),
                            read_action: None,
                            desc: "RW · UART Control Register".into(),
                            fields: vec![
                                SvdField { name: "UARTEN".into(), bit_offset: 0, bit_width: 1, access: "read-write".into(), modified_write: None, desc: "UART Enable".into() },
                                SvdField { name: "TXE".into(), bit_offset: 8, bit_width: 1, access: "read-write".into(), modified_write: None, desc: "Transmit Enable".into() },
                                SvdField { name: "RXE".into(), bit_offset: 9, bit_width: 1, access: "read-write".into(), modified_write: None, desc: "Receive Enable".into() },
                            ],
                        },
                    ],
                },
                SvdPeripheral {
                    name: "GPIO0".into(),
                    base_addr: 0x4001_5000,
                    regs: vec![
                        SvdReg { name: "DATA_IN".into(), offset: 0x00, value: None, access: "read-only".into(), read_action: None, desc: "RO · Pin Input Level".into(), fields: Vec::new() },
                        SvdReg { name: "DATA_OUT".into(), offset: 0x04, value: None, access: "read-write".into(), read_action: None, desc: "RW · Pin Output Latch".into(), fields: Vec::new() },
                        SvdReg { name: "OUT_EN".into(), offset: 0x08, value: None, access: "read-write".into(), read_action: None, desc: "RW · Output Direction Mask".into(), fields: Vec::new() },
                    ],
                },
            ],
            selected_idx: 0,
            selected_reg_idx: 0,
            selected_field_idx: None,
            staged_write_val: None,
            pack_path: None,
            pack_devices: Vec::new(),
            pack_device_idx: 0,
            svd_gen: 1,
            is_busy: false,
            search_input,
            write_reg_input,
            field_val_input,
            loaded_svd_file: None,
            _subscriptions: vec![s_sub, w_sub, f_sub],
        }
    }

    fn parse_svd_file(path: &Path) -> Result<Vec<SvdPeripheral>, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > 32 * 1024 * 1024 {
            return Err("SVD 文件超过 32 MiB 限制".into());
        }
        let xml = std::fs::read_to_string(path).map_err(|e| format!("读取 SVD 失败: {}", e))?;
        parse_svd_xml_single_pass(&xml)
    }

    fn load_pack_device_peripherals(
        backend: &DesktopBackend,
        chosen_dev: &str,
    ) -> Result<Vec<SvdPeripheral>, String> {
        // Fast pure-Rust path: single-pass XML parse from cached CMSIS-Pack (0 Python, <5ms)
        if let Ok((_dev, xml)) = hil_runtime::native_svd::load_device_svd_xml(chosen_dev) {
            if let Ok(periphs) = parse_svd_xml_single_pass(&xml) {
                if !periphs.is_empty() {
                    return Ok(periphs);
                }
            }
        }
        let periphs_val = backend
            .daemon
            .call_tool("svd_get_peripherals", json!({ "device_name": chosen_dev }))?;
        let p_arr = periphs_val
            .as_array()
            .or_else(|| periphs_val.get("peripherals").and_then(|v| v.as_array()))
            .ok_or_else(|| format!("设备 {} 未返回外设列表", chosen_dev))?;
        let mut out = Vec::with_capacity(p_arr.len());
        let mut last_err: Option<String> = None;
        for p in p_arr {
            let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("PERIPH").to_string();
            let base = p.get("raw_address").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let regs_val = match backend.daemon.call_tool(
                "svd_get_registers",
                json!({ "device_name": chosen_dev, "peripheral_name": pname }),
            ) {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let mut regs = Vec::new();
            if let Some(r_arr) = regs_val
                .as_array()
                .or_else(|| regs_val.get("registers").and_then(|v| v.as_array()))
            {
                for r in r_arr {
                    let rname = r.get("name").and_then(|v| v.as_str()).unwrap_or("REG").to_string();
                    let raw_addr = r.get("raw_address").and_then(|v| v.as_u64()).unwrap_or(base as u64) as u32;
                    let off = raw_addr.wrapping_sub(base);
                    let access = r.get("access").and_then(|v| v.as_str()).unwrap_or("read-write").to_string();
                    let read_action = r
                        .get("read_action")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let mut parsed_fields = Vec::new();
                    if let Some(fields) = r.get("fields").and_then(|v| v.as_array()) {
                        for f in fields {
                            if let Some(fnm) = f.get("name").and_then(|v| v.as_str()) {
                                parsed_fields.push(SvdField {
                                    name: fnm.to_string(),
                                    bit_offset: f.get("bit_offset").and_then(|v| v.as_u64()).unwrap_or(0) as u8,
                                    bit_width: f.get("bit_width").and_then(|v| v.as_u64()).unwrap_or(1) as u8,
                                    access: f.get("access").and_then(|v| v.as_str()).unwrap_or(&access).to_string(),
                                    modified_write: f
                                        .get("modified_write")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string),
                                    desc: f.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                });
                            }
                        }
                    }
                    regs.push(SvdReg {
                        name: rname,
                        offset: off,
                        value: None,
                        access,
                        read_action,
                        desc,
                        fields: parsed_fields,
                    });
                }
            }
            if !regs.is_empty() {
                out.push(SvdPeripheral {
                    name: pname,
                    base_addr: base,
                    regs,
                });
            }
        }
        if out.is_empty() {
            return Err(format!(
                "Pack 设备 {} 未包含可解析的外设寄存器{}",
                chosen_dev,
                last_err.map(|e| format!(" ({})", e)).unwrap_or_default()
            ));
        }
        Ok(out)
    }

    fn parse_pack_via_daemon(
        backend: &DesktopBackend,
        path: &Path,
    ) -> Result<(Vec<String>, String, Vec<SvdPeripheral>), String> {
        let import_args = json!({ "pack_path": path.display().to_string() });
        let (import_res, devices_res) =
            match hil_runtime::native_svd::dispatch_legacy_svd("svd_import_pack", &import_args) {
                Ok(imp) => {
                    let devs = hil_runtime::native_svd::dispatch_legacy_svd(
                        "svd_get_devices",
                        &json!({}),
                    )
                    .unwrap_or(Value::Null);
                    (imp, devs)
                }
                Err(_) => {
                    let imp = backend.daemon.call_tool("svd_import_pack", import_args)?;
                    let devs = backend
                        .daemon
                        .call_tool("svd_get_devices", json!({}))
                        .unwrap_or(Value::Null);
                    (imp, devs)
                }
            };
        let extract_names = |v: &Value| -> Vec<String> {
            v.as_array()
                .or_else(|| v.get("devices").and_then(|d| d.as_array()))
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            item.as_str()
                                .or_else(|| item.get("name").and_then(|n| n.as_str()))
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut dev_list = import_res
            .get("devices")
            .map(extract_names)
            .unwrap_or_default();
        if dev_list.is_empty() {
            dev_list = extract_names(&devices_res);
        }
        let chosen_dev = dev_list
            .first()
            .cloned()
            .ok_or_else(|| "CMSIS-Pack 导入成功，但包内未发现可用 SVD 设备定义".to_string())?;
        let periphs = Self::load_pack_device_peripherals(backend, &chosen_dev)?;
        Ok((dev_list, chosen_dev, periphs))
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |inp, cx| inp.focus(window, cx));
    }

    fn find_bundled_pack_file() -> Option<PathBuf> {
        let mut dirs = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(p) = exe.parent() {
                dirs.push(p.join("packs"));
                if let Some(gp) = p.parent() {
                    dirs.push(gp.join("packs"));
                }
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd.join("packs"));
            if let Some(p) = cwd.parent() {
                dirs.push(p.join("packs"));
            }
        }
        dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs"));
        for d in dirs {
            if let Ok(rd) = std::fs::read_dir(&d) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("pack"))
                            .unwrap_or(false)
                    {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    pub fn load_svd_path(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        let fname = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("device.svd")
            .to_string();
        let is_pack = p
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| e.eq_ignore_ascii_case("pack"))
            .unwrap_or(false);
        let backend = self.backend.clone();
        if is_pack {
            self.backend.workspace.set_pack_path(Some(p.clone()));
        }
        let p_clone = p.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let parsed_res = cx
                .background_executor()
                .spawn(async move {
                    if is_pack {
                        SvdRegisterInspectorView::parse_pack_via_daemon(&backend, &p_clone).map(
                            |(devs, chosen, periphs)| {
                                (Some(p_clone), devs, format!("{} [{}]", fname, chosen), periphs)
                            },
                        )
                    } else {
                        SvdRegisterInspectorView::parse_svd_file(&p_clone)
                            .map(|periphs| (None, Vec::new(), fname, periphs))
                    }
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                match parsed_res {
                    Ok((pack_opt, devs, label, periphs)) => {
                        let p_cnt = periphs.len();
                        v.svd_gen = v.svd_gen.wrapping_add(1);
                        v.pack_path = pack_opt;
                        v.pack_devices = devs;
                        v.pack_device_idx = 0;
                        v.peripherals = periphs;
                        v.selected_idx = 0;
                        v.selected_reg_idx = 0;
                        v.selected_field_idx = None;
                        v.staged_write_val = None;
                        v.loaded_svd_file = Some(label.clone());
                        v.backend
                            .notify_success(format!("已单遍解析加载 {}: {} 个外设", label, p_cnt));
                    }
                    Err(e) => {
                        v.backend.notify_error(format!("加载 SVD/Pack 失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cycle_pack_device(&mut self, cx: &mut Context<Self>) {
        if self.is_busy || self.pack_devices.len() <= 1 {
            return;
        }
        let next_idx = (self.pack_device_idx + 1) % self.pack_devices.len();
        let chosen = self.pack_devices[next_idx].clone();
        let fname = self
            .pack_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("pack")
            .to_string();
        let backend = self.backend.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let chosen_c = chosen.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    SvdRegisterInspectorView::load_pack_device_peripherals(&backend, &chosen_c)
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                match res {
                    Ok(periphs) => {
                        v.pack_device_idx = next_idx;
                        v.svd_gen = v.svd_gen.wrapping_add(1);
                        v.peripherals = periphs;
                        v.selected_idx = 0;
                        v.selected_reg_idx = 0;
                        v.selected_field_idx = None;
                        v.staged_write_val = None;
                        v.loaded_svd_file = Some(format!("{} [{}]", fname, chosen));
                        v.backend.notify_success(format!("已切换至 Pack 芯片 {}", chosen));
                    }
                    Err(e) => v.backend.notify_error(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_load_pack_sync_and_cycle(
        &mut self,
        pack_path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(usize, usize, String), String> {
        let (devs, chosen, periphs) = Self::parse_pack_via_daemon(&self.backend, pack_path)?;
        self.pack_path = Some(pack_path.to_path_buf());
        self.pack_devices = devs.clone();
        self.pack_device_idx = 0;
        self.peripherals = periphs;
        self.selected_idx = 0;
        self.selected_reg_idx = 0;
        self.loaded_svd_file = Some(format!(
            "{} [{}]",
            pack_path.file_name().and_then(|s| s.to_str()).unwrap_or("pack"),
            chosen
        ));
        // Also verify switching to the 2nd device in the pack via pure-Rust single-pass loader!
        if devs.len() > 1 {
            let dev2 = &devs[1];
            let periphs2 = Self::load_pack_device_peripherals(&self.backend, dev2)?;
            assert!(!periphs2.is_empty());
            self.pack_device_idx = 1;
            self.peripherals = periphs2;
            self.loaded_svd_file = Some(format!(
                "{} [{}]",
                pack_path.file_name().and_then(|s| s.to_str()).unwrap_or("pack"),
                dev2
            ));
        }
        // Stage a bitfield write preview value without touching hardware
        self.staged_write_val = Some(0x0000_0301);
        cx.notify();
        Ok((
            self.pack_devices.len(),
            self.peripherals.len(),
            self.loaded_svd_file.clone().unwrap_or_default(),
        ))
    }

    fn apply_multibit_field_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fi) = self.selected_field_idx else {
            return;
        };
        let Some(reg) = self
            .peripherals
            .get(self.selected_idx)
            .and_then(|p| p.regs.get(self.selected_reg_idx))
        else {
            return;
        };
        let Some(field) = reg.fields.get(fi).cloned() else {
            return;
        };
        let Some(base) = self.staged_write_val.or(reg.value) else {
            self.backend.notify_warn("请先从硬件读取当前寄存器值后再修改位域");
            return;
        };
        let raw = self.field_val_input.read(cx).value().trim().to_string();
        let fval = if let Some(h) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            u32::from_str_radix(h, 16)
        } else {
            raw.parse::<u32>()
        };
        let Ok(fv) = fval else {
            self.backend.notify_error(format!("非法位域数值: {}", raw));
            return;
        };
        let mask: u32 = if field.bit_width >= 32 {
            u32::MAX
        } else {
            (1u32 << field.bit_width) - 1
        };
        if fv > mask {
            self.backend.notify_error(format!(
                "位域 {} 宽度 {} bit，最大值 0x{:X}（输入 0x{:X} 超限）",
                field.name, field.bit_width, mask, fv
            ));
            return;
        }
        let next_word = (base & !(mask << field.bit_offset)) | ((fv & mask) << field.bit_offset);
        self.staged_write_val = Some(next_word);
        self.write_reg_input.update(cx, |st, cx| {
            st.set_value(format!("0x{:08X}", next_word), window, cx);
        });
        cx.notify();
    }

    fn read_selected_register(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let p_idx = self.selected_idx;
        let r_idx = self.selected_reg_idx;
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(p_idx) else {
            return;
        };
        let Some(reg) = periph.regs.get(r_idx) else {
            return;
        };
        if reg.access == "write-only" {
            self.backend
                .notify_error(format!("{}.{} 为只写寄存器 (WO)，禁止读取", periph.name, reg.name));
            return;
        }
        let addr = periph.base_addr.wrapping_add(reg.offset);
        let label = format!("{}.{}", periph.name, reg.name);
        let backend = self.backend.clone();
        let probe_id = self.backend.workspace.selected_probe_id();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = backend
                        .debug_probe
                        .read_memory_for_probe(addr, 4, swd_khz, probe_id.as_deref())?;
                    if r.bytes.len() < 4 {
                        return Err("读取寄存器返回字节数不足".into());
                    }
                    Ok::<u32, String>(u32::from_le_bytes([
                        r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3],
                    ]))
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(val) => {
                        if let Some(reg) = v
                            .peripherals
                            .get_mut(p_idx)
                            .and_then(|p| p.regs.get_mut(r_idx))
                        {
                            reg.value = Some(val);
                        }
                        if v.selected_idx == p_idx && v.selected_reg_idx == r_idx {
                            v.staged_write_val = Some(val);
                        }
                        v.backend
                            .notify_success(format!("读取 {} [0x{:08X}] = 0x{:08X}", label, addr, val));
                    }
                    Err(e) => v.backend.notify_warn(format!("读取 {} 失败: {}", label, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn read_active_peripheral(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let p_idx = self.selected_idx;
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(p_idx) else {
            return;
        };
        let base = periph.base_addr;
        let targets: Vec<(usize, u32)> = periph
            .regs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.access != "write-only" && r.read_action.is_none())
            .map(|(i, r)| (i, r.offset))
            .collect();
        let skipped = periph.regs.len().saturating_sub(targets.len());
        let periph_name = periph.name.clone();
        let backend = self.backend.clone();
        let probe_id = self.backend.workspace.selected_probe_id();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut values = Vec::with_capacity(targets.len());
                    for (idx, off) in targets {
                        let r = backend.debug_probe.read_memory_for_probe(
                            base.wrapping_add(off),
                            4,
                            swd_khz,
                            probe_id.as_deref(),
                        )?;
                        let v = if r.bytes.len() >= 4 {
                            u32::from_le_bytes([r.bytes[0], r.bytes[1], r.bytes[2], r.bytes[3]])
                        } else {
                            0
                        };
                        values.push((idx, v));
                    }
                    Ok::<Vec<(usize, u32)>, String>(values)
                })
                .await;
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(vals) => {
                        let count = vals.len();
                        if let Some(p) = v.peripherals.get_mut(p_idx) {
                            for (idx, val) in vals {
                                if let Some(reg) = p.regs.get_mut(idx) {
                                    reg.value = Some(val);
                                }
                                if v.selected_idx == p_idx && v.selected_reg_idx == idx {
                                    v.staged_write_val = Some(val);
                                }
                            }
                        }
                        v.backend.notify_success(format!(
                            "已读取 {} 共 {} 个安全寄存器（跳过 {} 个 WO/读副作用寄存器）",
                            periph_name, count, skipped
                        ));
                    }
                    Err(e) => v.backend.notify_warn(format!("读取 {} 失败: {}", periph_name, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn write_selected_register(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let gen = self.svd_gen;
        let Some(periph) = self.peripherals.get(self.selected_idx) else {
            return;
        };
        let Some(reg) = periph.regs.get(self.selected_reg_idx) else {
            return;
        };
        if reg.access == "read-only" {
            self.backend
                .notify_error(format!("寄存器 {}.{} 为只读 (RO)，拒绝写入", periph.name, reg.name));
            return;
        }
        let raw = self.write_reg_input.read(cx).value().trim().to_string();
        let Ok(val) = parse_hex_u32_strict(&raw) else {
            self.backend
                .notify_warn("请输入合法的 32 位十六进制值 (如 0x00000301)");
            return;
        };
        let addr = periph.base_addr.wrapping_add(reg.offset);
        let reg_label = format!("{}.{}", periph.name, reg.name);
        let p_idx = self.selected_idx;
        let r_idx = self.selected_reg_idx;
        let backend = self.backend.clone();
        let probe_id = self.backend.workspace.selected_probe_id();
        let swd_khz = self.backend.workspace.swd_clock_khz();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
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
            let _ = view.update(cx, |v, cx| {
                v.is_busy = false;
                if v.svd_gen != gen {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(used) => {
                        if let Some(reg) = v
                            .peripherals
                            .get_mut(p_idx)
                            .and_then(|p| p.regs.get_mut(r_idx))
                        {
                            reg.value = Some(val);
                        }
                        v.staged_write_val = Some(val);
                        v.backend.notify_success(format!(
                            "写入 {} [0x{:08X}] = 0x{:08X} ({})",
                            reg_label, addr, val, used
                        ));
                    }
                    Err(e) => v.backend.notify_error(format!("写入 {} 失败: {}", reg_label, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SvdRegisterInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let indigo = sem.purple;
        let query = self.search_input.read(cx).value().trim().to_lowercase();

        let reg_matches = |r: &SvdReg, q: &str| -> bool {
            r.name.to_lowercase().contains(q)
                || r.fields.iter().any(|f| f.name.to_lowercase().contains(q))
        };
        let matching_periphs: Vec<usize> = self
            .peripherals
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                query.is_empty()
                    || p.name.to_lowercase().contains(&query)
                    || p.regs.iter().any(|r| reg_matches(r, &query))
            })
            .map(|(i, _)| i)
            .collect();

        if !matching_periphs.is_empty() && !matching_periphs.contains(&self.selected_idx) {
            self.selected_idx = matching_periphs[0];
            self.selected_reg_idx = 0;
            self.selected_field_idx = None;
            self.staged_write_val = self
                .peripherals
                .get(self.selected_idx)
                .and_then(|p| p.regs.first())
                .and_then(|r| r.value);
        }

        let cur_opt = self.peripherals.get(self.selected_idx);
        let cur_header_tag = cur_opt
            .map(|p| format!("{} @ 0x{:08X}", p.name, p.base_addr))
            .unwrap_or_else(|| "无匹配外设".into());
        let periph_name_matched = cur_opt
            .map(|p| query.is_empty() || p.name.to_lowercase().contains(&query))
            .unwrap_or(true);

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
                    .child(section_header(
                        IconName::Settings2,
                        indigo,
                        "SVD 外设寄存器检视器",
                        "单遍极速 SVD 解析 · Pack 多芯片选择 · 累积位域编辑与 SWD 实时读写",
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
                            .when(self.loaded_svd_file.is_none(), |el| {
                                el.child(Tag::warning().xsmall().child("内置演示模板"))
                            })
                            .when_some(self.loaded_svd_file.clone(), |this, f| {
                                this.child(Tag::success().xsmall().child(f))
                            })
                            .when(self.pack_devices.len() > 1, |el| {
                                let dev_lbl = format!(
                                    "芯片({}/{}): {}",
                                    self.pack_device_idx + 1,
                                    self.pack_devices.len(),
                                    self.pack_devices
                                        .get(self.pack_device_idx)
                                        .map(String::as_str)
                                        .unwrap_or("?")
                                );
                                el.child(
                                    Button::new("svd-pack-dev-cycle")
                                        .xsmall()
                                        .label(dev_lbl)
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, _, cx| this.cycle_pack_device(cx))),
                                )
                            })
                            .child(Tag::info().small().child(cur_header_tag))
                            .when(self.loaded_svd_file.is_none(), |row| {
                                row.child(
                                    Button::new("svd-load-bundled-pack")
                                        .small()
                                        .ghost()
                                        .label("一键加载内置 Pack")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(p) = Self::find_bundled_pack_file() {
                                                this.load_svd_path(p, cx);
                                            } else {
                                                this.backend.notify_warn(
                                                    "未在 packs/ 目录找到内置 .pack 文件，请手动导入",
                                                );
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("svd-import")
                                    .small()
                                    .label("导入 .svd/.pack")
                                    .disabled(self.is_busy)
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        cx.spawn(async move |view, cx| {
                                            let picked = crate::file_dialog::run_sta_file_dialog(
                                                cx,
                                                move || {
                                                    rfd::FileDialog::new()
                                                        .add_filter("SVD / CMSIS-Pack", &["svd", "pack", "xml"])
                                                        .pick_file()
                                                },
                                            )
                                            .await;
                                            if let Some(p) = picked {
                                                let _ = view.update(cx, |v, cx| v.load_svd_path(p, cx));
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                Button::new("svd-read-all")
                                    .small()
                                    .primary()
                                    .disabled(self.is_busy || cur_opt.is_none())
                                    .label(if self.is_busy { "读取中..." } else { "SWD 读取全部" })
                                    .on_click(cx.listener(|this, _, _, cx| this.read_active_peripheral(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .gap_3()
                    .overflow_hidden()
                    // Left: Searchable Peripheral list
                    .child(
                        v_flex()
                            .w(rem_px(240.))
                            .h_full()
                            .flex_shrink_0()
                            .p_2p5()
                            .gap_2()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .overflow_hidden()
                            .child(Input::new(&self.search_input).xsmall())
                            .child(
                                div()
                                    .id("svd-periph-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .children(matching_periphs.iter().copied().map(|i| {
                                                let p = &self.peripherals[i];
                                                let active = i == self.selected_idx;
                                                h_flex()
                                                    .id(("svd-p", i))
                                                    .px_2p5()
                                                    .py_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .rounded_lg()
                                                    .cursor_pointer()
                                                    .border_1()
                                                    .border_color(if active { indigo } else { theme.transparent })
                                                    .bg(if active { indigo.opacity(0.14) } else { theme.background })
                                                    .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selected_idx = i;
                                                        this.selected_reg_idx = 0;
                                                        this.selected_field_idx = None;
                                                        this.staged_write_val = this
                                                            .peripherals
                                                            .get(i)
                                                            .and_then(|p| p.regs.first())
                                                            .and_then(|r| r.value);
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_semibold()
                                                            .text_color(if active { indigo } else { theme.foreground })
                                                            .child(p.name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .font_family(theme.mono_font_family.clone())
                                                            .text_size(rem_px(10.5))
                                                            .text_color(theme.muted_foreground)
                                                            .child(format!("0x{:08X}", p.base_addr)),
                                                    )
                                            })),
                                    ),
                            ),
                    )
                    // Right: Synchronized Register table + Cumulative Bitfield Editor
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
                                    .child(div().w(rem_px(115.)).child("寄存器"))
                                    .child(div().w(rem_px(72.)).child("偏移"))
                                    .child(div().w(rem_px(124.)).child("硬件值 (Hex)"))
                                    .child(div().flex_1().child("位域与说明")),
                            )
                            .when_some(cur_opt.cloned(), |right, cur| {
                                let visible_regs: Vec<(usize, &SvdReg)> = cur
                                    .regs
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, r)| periph_name_matched || reg_matches(r, &query))
                                    .collect();
                                let sel_reg_idx = if visible_regs.iter().any(|(ri, _)| *ri == self.selected_reg_idx) {
                                    self.selected_reg_idx
                                } else {
                                    visible_regs.first().map(|(ri, _)| *ri).unwrap_or(0)
                                };

                                right
                                    .child(
                                        div()
                                            .id("svd-reg-scroll")
                                            .flex_1()
                                            .overflow_y_scroll()
                                            .child(
                                                v_flex().gap_1p5().children(visible_regs.iter().map(|&(ri, reg)| {
                                                    let r_active = ri == sel_reg_idx;
                                                    h_flex()
                                                        .id(("svd-reg-row", ri))
                                                        .px_2()
                                                        .py_2()
                                                        .items_center()
                                                        .rounded_md()
                                                        .cursor_pointer()
                                                        .bg(if r_active { indigo.opacity(0.12) } else { theme.background })
                                                        .border_1()
                                                        .border_color(if r_active { indigo } else { theme.border })
                                                        .hover(|s| s.border_color(indigo.opacity(0.6)))
                                                        .text_xs()
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.selected_reg_idx = ri;
                                                            this.selected_field_idx = None;
                                                            let cur_v = this
                                                                .peripherals
                                                                .get(this.selected_idx)
                                                                .and_then(|p| p.regs.get(ri))
                                                                .and_then(|r| r.value);
                                                            this.staged_write_val = cur_v;
                                                            if let Some(v) = cur_v {
                                                                this.write_reg_input.update(cx, |st, cx| {
                                                                    st.set_value(format!("0x{:08X}", v), window, cx);
                                                                });
                                                            }
                                                            cx.notify();
                                                        }))
                                                        .child(
                                                            div()
                                                                .w(rem_px(115.))
                                                                .font_family(theme.mono_font_family.clone())
                                                                .font_semibold()
                                                                .child(reg.name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(rem_px(72.))
                                                                .font_family(theme.mono_font_family.clone())
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!("0x{:02X}", reg.offset)),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(rem_px(124.))
                                                                .font_family(theme.mono_font_family.clone())
                                                                .font_semibold()
                                                                .text_color(indigo)
                                                                .child(
                                                                    reg.value
                                                                        .map(|v| format!("0x{:08X}", v))
                                                                        .unwrap_or_else(|| "-- (未读取)".into()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .truncate()
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!("[{}] {}", reg.access, reg.desc)),
                                                        )
                                                })),
                                            ),
                                    )
                                    .when_some(cur.regs.get(sel_reg_idx), |this, reg| {
                                        let effective_val = self.staged_write_val.or(reg.value);
                                        let is_dirty = match (self.staged_write_val, reg.value) {
                                            (Some(s), Some(hw)) => s != hw,
                                            _ => false,
                                        };
                                        let bin_grouped = match effective_val {
                                            Some(raw_u32) => format!(
                                                "{:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}  {:04b} {:04b}",
                                                (raw_u32 >> 28) & 0xF,
                                                (raw_u32 >> 24) & 0xF,
                                                (raw_u32 >> 20) & 0xF,
                                                (raw_u32 >> 16) & 0xF,
                                                (raw_u32 >> 12) & 0xF,
                                                (raw_u32 >> 8) & 0xF,
                                                (raw_u32 >> 4) & 0xF,
                                                raw_u32 & 0xF
                                            ),
                                            None => "未读取 (点击「单读」或「SWD 读取全部」获取真实硬件值)".into(),
                                        };
                                        let is_ro = reg.access == "read-only";
                                        let is_wo = reg.access == "write-only";
                                        let reg_fields = reg.fields.clone();
                                        let active_multibit = self
                                            .selected_field_idx
                                            .and_then(|fi| reg_fields.get(fi).cloned());

                                        this.child(
                                            v_flex()
                                                .px_3()
                                                .py_2()
                                                .gap_1p5()
                                                .rounded_lg()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(if is_dirty { sem.warning } else { indigo.opacity(0.35) })
                                                .child(
                                                    h_flex()
                                                        .justify_between()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_semibold()
                                                                        .text_color(indigo)
                                                                        .child(format!("{} (32-bit BIN)", reg.name)),
                                                                )
                                                                .when(is_dirty, |el| {
                                                                    el.child(Tag::warning().xsmall().child("待写入暂存值"))
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .font_family(theme.mono_font_family.clone())
                                                                .text_xs()
                                                                .truncate()
                                                                .child(bin_grouped),
                                                        )
                                                        .child(
                                                            Button::new("svd-read-one")
                                                                .xsmall()
                                                                .disabled(self.is_busy || is_wo)
                                                                .label(if reg.read_action.is_some() {
                                                                    "单读(含副作用)"
                                                                } else {
                                                                    "单读"
                                                                })
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.read_selected_register(cx)
                                                                })),
                                                        ),
                                                )
                                                .when(!reg_fields.is_empty(), |box_el| {
                                                    box_el.child(
                                                        h_flex().gap_1().flex_wrap().children(
                                                            reg_fields.iter().enumerate().map(|(fi, f)| {
                                                                let mask: u32 = if f.bit_width >= 32 {
                                                                    u32::MAX
                                                                } else {
                                                                    (1u32 << f.bit_width) - 1
                                                                };
                                                                let fval = effective_val.map(|v| (v >> f.bit_offset) & mask);
                                                                let range_lbl = if f.bit_width == 1 {
                                                                    format!("[{}]", f.bit_offset)
                                                                } else {
                                                                    format!("[{}:{}]", f.bit_offset + f.bit_width - 1, f.bit_offset)
                                                                };
                                                                let lbl = match fval {
                                                                    Some(fv) => format!("{}{}={:#X}", f.name, range_lbl, fv),
                                                                    None => format!("{}{}=--", f.name, range_lbl),
                                                                };
                                                                let can_edit = f.access != "read-only"
                                                                    && !is_ro
                                                                    && f.modified_write.is_none()
                                                                    && effective_val.is_some();
                                                                let bo = f.bit_offset;
                                                                let bw = f.bit_width;
                                                                let is_sel_f = self.selected_field_idx == Some(fi);
                                                                let btn = Button::new(("svd-bf", fi))
                                                                    .xsmall()
                                                                    .disabled(!can_edit)
                                                                    .label(lbl)
                                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                                        let cur_word = this.staged_write_val.or_else(|| {
                                                                            this.peripherals
                                                                                .get(this.selected_idx)
                                                                                .and_then(|p| p.regs.get(this.selected_reg_idx))
                                                                                .and_then(|r| r.value)
                                                                        });
                                                                        let Some(base) = cur_word else {
                                                                            return;
                                                                        };
                                                                        if bw == 1 {
                                                                            // Cumulative toggle against `staged_write_val`!
                                                                            let toggled = base ^ (1u32 << bo);
                                                                            this.staged_write_val = Some(toggled);
                                                                            this.write_reg_input.update(cx, |st, cx| {
                                                                                st.set_value(format!("0x{:08X}", toggled), window, cx);
                                                                            });
                                                                        } else {
                                                                            this.selected_field_idx = Some(fi);
                                                                            let cur_fv = (base >> bo) & mask;
                                                                            this.field_val_input.update(cx, |st, cx| {
                                                                                st.set_value(format!("0x{:X}", cur_fv), window, cx);
                                                                            });
                                                                        }
                                                                        cx.notify();
                                                                    }));
                                                                if is_sel_f { btn.primary() } else { btn.ghost() }
                                                            }),
                                                        ),
                                                    )
                                                })
                                                .when_some(active_multibit, |el, f| {
                                                    let max_v: u32 = if f.bit_width >= 32 {
                                                        u32::MAX
                                                    } else {
                                                        (1u32 << f.bit_width) - 1
                                                    };
                                                    el.child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(sem.info)
                                                                    .child(format!(
                                                                        "编辑位域 {}[{}:{}] (0..0x{:X}):",
                                                                        f.name,
                                                                        f.bit_offset + f.bit_width - 1,
                                                                        f.bit_offset,
                                                                        max_v
                                                                    )),
                                                            )
                                                            .child(div().w(rem_px(130.)).child(Input::new(&self.field_val_input).xsmall()))
                                                            .child(
                                                                Button::new("svd-apply-bf")
                                                                    .xsmall()
                                                                    .primary()
                                                                    .label("填入位域")
                                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                                        this.apply_multibit_field_edit(window, cx);
                                                                    })),
                                                            ),
                                                    )
                                                })
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .child(div().flex_1().child(Input::new(&self.write_reg_input).xsmall()))
                                                        .when(is_dirty, |el| {
                                                            el.child(
                                                                Button::new("svd-reset-staged")
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .label("还原")
                                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                                        let hw = this
                                                                            .peripherals
                                                                            .get(this.selected_idx)
                                                                            .and_then(|p| p.regs.get(this.selected_reg_idx))
                                                                            .and_then(|r| r.value);
                                                                        this.staged_write_val = hw;
                                                                        if let Some(v) = hw {
                                                                            this.write_reg_input.update(cx, |st, cx| {
                                                                                st.set_value(format!("0x{:08X}", v), window, cx);
                                                                            });
                                                                        }
                                                                        cx.notify();
                                                                    })),
                                                            )
                                                        })
                                                        .child(
                                                            Button::new("svd-write-reg")
                                                                .xsmall()
                                                                .danger()
                                                                .disabled(is_ro || self.is_busy)
                                                                .label(if is_ro { "只读不可写" } else { "写入寄存器" })
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.write_selected_register(cx)
                                                                })),
                                                        ),
                                                ),
                                        )
                                    })
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pass_svd_parser_resolves_derived_peripherals_dim_and_bitfields() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <device>
          <peripherals>
            <peripheral>
              <name>TIM0</name>
              <baseAddress>0x40002000</baseAddress>
              <registers>
                <register>
                  <name>CR</name>
                  <addressOffset>0x00</addressOffset>
                  <fields>
                    <field><name>EN</name><bitOffset>0</bitOffset><bitWidth>1</bitWidth></field>
                    <field><name>MODE</name><bitRange>[3:1]</bitRange></field>
                  </fields>
                </register>
                <register>
                  <name>CH%s</name>
                  <dim>2</dim>
                  <dimIncrement>4</dimIncrement>
                  <addressOffset>0x10</addressOffset>
                </register>
              </registers>
            </peripheral>
            <peripheral derivedFrom="TIM0">
              <name>TIM1</name>
              <baseAddress>0x40003000</baseAddress>
            </peripheral>
          </peripherals>
        </device>"#;
        let periphs = parse_svd_xml_single_pass(xml).unwrap();
        assert_eq!(periphs.len(), 2);
        assert_eq!(periphs[1].name, "TIM1");
        assert_eq!(periphs[1].base_addr, 0x4000_3000);
        assert_eq!(periphs[1].regs.len(), 3);
        assert_eq!(periphs[1].regs[0].fields[1].bit_width, 3);
        assert_eq!(periphs[1].regs[2].name, "CH1");
        assert_eq!(periphs[1].regs[2].offset, 0x14);
    }
}
