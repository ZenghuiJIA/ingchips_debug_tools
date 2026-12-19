use gimli::{AttributeValue, DebuggingInformationEntry, EndianSlice, RunTimeEndian, Unit};
use object::{Object, ObjectSection, ObjectSymbol, SectionKind, SymbolKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const MAX_ELF_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfSymbolInfo {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub section: String,
    #[serde(default)]
    pub type_hint: Option<String>,
    #[serde(default)]
    pub suggested_var_type: Option<WatchVarType>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfLoadSummary {
    pub symbols: Vec<ElfSymbolInfo>,
    pub has_dwarf: bool,
    pub expanded_members: usize,
    pub total_ram_symbols: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfAddressLocation {
    pub address: u64,
    pub function: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CortexMExceptionFrame {
    pub exc_return: u32,
    pub used_psp: bool,
    pub has_fpu_frame: bool,
    pub frame_sp: u32,
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r12: u32,
    pub stacked_lr: u32,
    pub stacked_pc: u32,
    pub xpsr: u32,
    pub pc_location: Option<ElfAddressLocation>,
    pub lr_location: Option<ElfAddressLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum WatchValue {
    Unsigned(u64),
    Signed(i64),
    Float(f64),
}

impl WatchValue {
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Unsigned(u) => u as f64,
            Self::Signed(i) => i as f64,
            Self::Float(f) => f,
        }
    }

    /// Format integer values losslessly (decimal or hex) and floats adaptively (never truncating `0.0005` to `0.00`).
    pub fn format_adaptive(self, prefer_hex: bool) -> String {
        match self {
            Self::Unsigned(u) => {
                if prefer_hex {
                    format!("0x{:X}", u)
                } else {
                    format!("{}", u)
                }
            }
            Self::Signed(i) => {
                if prefer_hex {
                    format!("0x{:X}", i as u64)
                } else {
                    format!("{}", i)
                }
            }
            Self::Float(f) => {
                if !f.is_finite() {
                    return "--".into();
                }
                let abs = f.abs();
                if abs == 0.0 {
                    "0.0".into()
                } else if !(1e-3..1e7).contains(&abs) {
                    format!("{:.4e}", f)
                } else {
                    let s = format!("{:.4}", f);
                    let trimmed = s.trim_end_matches('0');
                    if trimmed.ends_with('.') {
                        format!("{}0", trimmed)
                    } else {
                        trimmed.to_string()
                    }
                }
            }
        }
    }

    /// Losslessly parse user input (0x hex, 0b binary, signed/unsigned 64-bit integer, or float) for `var_type`.
    pub fn parse_text(raw: &str, var_type: WatchVarType) -> Result<Self, String> {
        let s = raw.trim().replace('_', "");
        if s.is_empty() {
            return Err("写入值不能为空".into());
        }
        match var_type {
            WatchVarType::F32Le | WatchVarType::F64Le => {
                if let Some(hex_s) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    let bits = u64::from_str_radix(hex_s, 16)
                        .map_err(|_| format!("非法十六进制浮点值: {}", raw))?;
                    Ok(Self::Float(bits as f64))
                } else {
                    let f = s
                        .parse::<f64>()
                        .map_err(|_| format!("非法浮点数: {}", raw))?;
                    if !f.is_finite() {
                        return Err("浮点写入值必须为有限实数".into());
                    }
                    Ok(Self::Float(f))
                }
            }
            WatchVarType::U8 | WatchVarType::U16Le | WatchVarType::U32Le | WatchVarType::U64Le => {
                let u = if let Some(hex_s) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    u64::from_str_radix(hex_s, 16)
                        .map_err(|_| format!("非法十六进制无符号整数: {}", raw))?
                } else if let Some(bin_s) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
                    u64::from_str_radix(bin_s, 2)
                        .map_err(|_| format!("非法二进制无符号整数: {}", raw))?
                } else {
                    s.parse::<u64>()
                        .map_err(|_| format!("非法无符号整数: {}", raw))?
                };
                Ok(Self::Unsigned(u))
            }
            WatchVarType::I8 | WatchVarType::I16Le | WatchVarType::I32Le | WatchVarType::I64Le => {
                let i = if let Some(neg_hex) = s.strip_prefix("-0x").or_else(|| s.strip_prefix("-0X")) {
                    let mag = u64::from_str_radix(neg_hex, 16)
                        .map_err(|_| format!("非法负十六进制整数: {}", raw))?;
                    if mag == (i64::MAX as u64) + 1 {
                        i64::MIN
                    } else if mag <= i64::MAX as u64 {
                        -(mag as i64)
                    } else {
                        return Err(format!("写入值 {} 超出 i64 范围", raw));
                    }
                } else if let Some(hex_s) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    let u = u64::from_str_radix(hex_s, 16)
                        .map_err(|_| format!("非法十六进制整数: {}", raw))?;
                    i64::try_from(u).map_err(|_| format!("写入值 {} 超出有符号整数正数上限", raw))?
                } else {
                    s.parse::<i64>()
                        .map_err(|_| format!("非法有符号整数: {}", raw))?
                };
                Ok(Self::Signed(i))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum WatchVarType {
    U8,
    I8,
    U16Le,
    I16Le,
    U32Le,
    I32Le,
    F32Le,
    U64Le,
    I64Le,
    F64Le,
}

impl WatchVarType {
    pub const ALL: &'static [WatchVarType] = &[
        Self::U8,
        Self::I8,
        Self::U16Le,
        Self::I16Le,
        Self::U32Le,
        Self::I32Le,
        Self::F32Le,
        Self::U64Le,
        Self::I64Le,
        Self::F64Le,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::I8 => "i8",
            Self::U16Le => "u16",
            Self::I16Le => "i16",
            Self::U32Le => "u32",
            Self::I32Le => "i32",
            Self::F32Le => "f32",
            Self::U64Le => "u64",
            Self::I64Le => "i64",
            Self::F64Le => "f64",
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            Self::U8 => "U8",
            Self::I8 => "I8",
            Self::U16Le => "U16Le",
            Self::I16Le => "I16Le",
            Self::U32Le => "U32Le",
            Self::I32Le => "I32Le",
            Self::F32Le => "F32Le",
            Self::U64Le => "U64Le",
            Self::I64Le => "I64Le",
            Self::F64Le => "F64Le",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim() {
            "U8" | "u8" => Self::U8,
            "I8" | "i8" => Self::I8,
            "U16Le" | "u16" => Self::U16Le,
            "I16Le" | "i16" => Self::I16Le,
            "I32Le" | "i32" => Self::I32Le,
            "F32Le" | "f32" => Self::F32Le,
            "U64Le" | "u64" => Self::U64Le,
            "I64Le" | "i64" => Self::I64Le,
            "F64Le" | "f64" => Self::F64Le,
            _ => Self::U32Le,
        }
    }

    pub fn from_size_hint(size: u64) -> Self {
        match size {
            1 => Self::U8,
            2 => Self::U16Le,
            8 => Self::U64Le,
            _ => Self::U32Le,
        }
    }

    pub fn byte_len(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16Le | Self::I16Le => 2,
            Self::U32Le | Self::I32Le | Self::F32Le => 4,
            Self::U64Le | Self::I64Le | Self::F64Le => 8,
        }
    }

    pub fn decode(self, bytes: &[u8]) -> Option<f64> {
        if bytes.len() < self.byte_len() {
            return None;
        }
        match self {
            Self::U8 => Some(bytes[0] as f64),
            Self::I8 => Some(bytes[0] as i8 as f64),
            Self::U16Le => Some(u16::from_le_bytes([bytes[0], bytes[1]]) as f64),
            Self::I16Le => Some(i16::from_le_bytes([bytes[0], bytes[1]]) as f64),
            Self::U32Le => Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
            Self::I32Le => Some(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
            Self::F32Le => {
                let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64;
                if v.is_finite() { Some(v) } else { None }
            }
            Self::U64Le => Some(u64::from_le_bytes(bytes[0..8].try_into().ok()?) as f64),
            Self::I64Le => Some(i64::from_le_bytes(bytes[0..8].try_into().ok()?) as f64),
            Self::F64Le => {
                let v = f64::from_le_bytes(bytes[0..8].try_into().ok()?);
                if v.is_finite() { Some(v) } else { None }
            }
        }
    }

    pub fn encode(self, val: f64) -> Result<Vec<u8>, String> {
        if !val.is_finite() {
            return Err("写入值必须为有限实数".into());
        }
        let check_int_range = |min: f64, max: f64, label: &str| -> Result<f64, String> {
            let r = val.round();
            if r < min || r > max {
                return Err(format!("写入值 {} 超出 {} 合法范围 [{}..={}]（禁止静默截断）", val, label, min as i128, max as i128));
            }
            Ok(r)
        };
        match self {
            Self::U8 => Ok(vec![check_int_range(0.0, u8::MAX as f64, "u8")? as u8]),
            Self::I8 => Ok(vec![check_int_range(i8::MIN as f64, i8::MAX as f64, "i8")? as i8 as u8]),
            Self::U16Le => Ok((check_int_range(0.0, u16::MAX as f64, "u16")? as u16).to_le_bytes().to_vec()),
            Self::I16Le => Ok((check_int_range(i16::MIN as f64, i16::MAX as f64, "i16")? as i16).to_le_bytes().to_vec()),
            Self::U32Le => Ok((check_int_range(0.0, u32::MAX as f64, "u32")? as u32).to_le_bytes().to_vec()),
            Self::I32Le => Ok((check_int_range(i32::MIN as f64, i32::MAX as f64, "i32")? as i32).to_le_bytes().to_vec()),
            Self::F32Le => {
                let f = val as f32;
                if !f.is_finite() {
                    return Err(format!("写入值 {} 超出 f32 范围", val));
                }
                Ok(f.to_le_bytes().to_vec())
            }
            Self::U64Le => {
                // Note: `u64::MAX as f64` rounds UP to 2^64 (18446744073709551616.0); use strict `< 18446744073709551616.0`.
                if val < 0.0 || val >= 18_446_744_073_709_551_616.0 {
                    return Err(format!("写入值 {} 超出 u64 范围", val));
                }
                Ok((val.round() as u64).to_le_bytes().to_vec())
            }
            Self::I64Le => {
                // Note: `i64::MAX as f64` rounds UP to 2^63 (9223372036854775808.0); use strict `< 9223372036854775808.0`.
                if val < (i64::MIN as f64) || val >= 9_223_372_036_854_775_808.0 {
                    return Err(format!("写入值 {} 超出 i64 范围", val));
                }
                Ok((val.round() as i64).to_le_bytes().to_vec())
            }
            Self::F64Le => Ok(val.to_le_bytes().to_vec()),
        }
    }

    /// Lossless typed decoding preserving exact 64-bit integer bits.
    pub fn decode_typed(self, bytes: &[u8]) -> Option<WatchValue> {
        if bytes.len() < self.byte_len() {
            return None;
        }
        match self {
            Self::U8 => Some(WatchValue::Unsigned(bytes[0] as u64)),
            Self::I8 => Some(WatchValue::Signed(bytes[0] as i8 as i64)),
            Self::U16Le => Some(WatchValue::Unsigned(u16::from_le_bytes([bytes[0], bytes[1]]) as u64)),
            Self::I16Le => Some(WatchValue::Signed(i16::from_le_bytes([bytes[0], bytes[1]]) as i64)),
            Self::U32Le => Some(WatchValue::Unsigned(
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64,
            )),
            Self::I32Le => Some(WatchValue::Signed(
                i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64,
            )),
            Self::F32Le => {
                let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64;
                if v.is_finite() {
                    Some(WatchValue::Float(v))
                } else {
                    None
                }
            }
            Self::U64Le => Some(WatchValue::Unsigned(u64::from_le_bytes(
                bytes[0..8].try_into().ok()?,
            ))),
            Self::I64Le => Some(WatchValue::Signed(i64::from_le_bytes(
                bytes[0..8].try_into().ok()?,
            ))),
            Self::F64Le => {
                let v = f64::from_le_bytes(bytes[0..8].try_into().ok()?);
                if v.is_finite() {
                    Some(WatchValue::Float(v))
                } else {
                    None
                }
            }
        }
    }

    /// Lossless typed encoding with strict integer/float range enforcement.
    pub fn encode_typed(self, val: WatchValue) -> Result<Vec<u8>, String> {
        match (self, val) {
            (Self::U8, WatchValue::Unsigned(u)) => {
                u8::try_from(u)
                    .map(|v| vec![v])
                    .map_err(|_| format!("写入值 {} 超出 u8 合法范围 [0..=255]", u))
            }
            (Self::U16Le, WatchValue::Unsigned(u)) => {
                u16::try_from(u)
                    .map(|v| v.to_le_bytes().to_vec())
                    .map_err(|_| format!("写入值 {} 超出 u16 合法范围 [0..=65535]", u))
            }
            (Self::U32Le, WatchValue::Unsigned(u)) => {
                u32::try_from(u)
                    .map(|v| v.to_le_bytes().to_vec())
                    .map_err(|_| format!("写入值 {} 超出 u32 合法范围 [0..=4294967295]", u))
            }
            (Self::U64Le, WatchValue::Unsigned(u)) => Ok(u.to_le_bytes().to_vec()),
            (Self::I8, WatchValue::Signed(i)) => {
                i8::try_from(i)
                    .map(|v| vec![v as u8])
                    .map_err(|_| format!("写入值 {} 超出 i8 合法范围 [-128..=127]", i))
            }
            (Self::I16Le, WatchValue::Signed(i)) => {
                i16::try_from(i)
                    .map(|v| v.to_le_bytes().to_vec())
                    .map_err(|_| format!("写入值 {} 超出 i16 合法范围 [-32768..=32767]", i))
            }
            (Self::I32Le, WatchValue::Signed(i)) => {
                i32::try_from(i)
                    .map(|v| v.to_le_bytes().to_vec())
                    .map_err(|_| format!("写入值 {} 超出 i32 合法范围", i))
            }
            (Self::I64Le, WatchValue::Signed(i)) => Ok(i.to_le_bytes().to_vec()),
            (Self::F32Le, WatchValue::Float(f)) => self.encode(f),
            (Self::F64Le, WatchValue::Float(f)) => self.encode(f),
            (_, other) => self.encode(other.as_f64()),
        }
    }
}

fn read_elf_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| format!("无法读取 ELF 元数据: {}", e))?;
    if meta.len() > MAX_ELF_BYTES {
        return Err(format!("ELF 文件过大 ({} MB > 128 MB 上限)", meta.len() / (1024 * 1024)));
    }
    fs::read(path).map_err(|e| format!("读取 ELF 文件失败: {}", e))
}

fn is_writable_ram_section(section: &str, addr: u64) -> bool {
    let low = section.to_ascii_lowercase();
    // Explicitly exclude read-only Flash/const data sections (.rodata, .text, .isr_vector)
    if low.contains("rodata") || low.starts_with(".ro") || low.contains("text") || low.contains("isr_vector") {
        return false;
    }
    if low.contains("bss")
        || low.contains("data")
        || low.contains("ram")
        || low.contains("noinit")
        || low.contains("ccm")
        || low.contains("dtcm")
        || low.starts_with("rw_")
        || low == "zi"
    {
        return true;
    }
    // Standard Cortex-M SRAM (0x2000_0000..0x3FFF_FFFF) & CCMRAM (0x1000_0000..0x1002_0000)
    (0x2000_0000..0x4000_0000).contains(&addr) || (0x1000_0000..0x1002_0000).contains(&addr)
}

/// Parse global data/object symbols + DWARF struct members from an ELF/AXF binary for SWD Live Watch.
pub fn parse_elf_global_symbols(path: &Path) -> Result<Vec<ElfSymbolInfo>, String> {
    let raw = read_elf_bounded(path)?;
    Ok(parse_elf_watch_variables_from_bytes(&raw)?.symbols)
}

pub fn parse_elf_watch_variables(path: &Path) -> Result<ElfLoadSummary, String> {
    let raw = read_elf_bounded(path)?;
    parse_elf_watch_variables_from_bytes(&raw)
}

pub fn parse_elf_global_symbols_from_bytes(raw: &[u8]) -> Result<Vec<ElfSymbolInfo>, String> {
    Ok(parse_elf_watch_variables_from_bytes(raw)?.symbols)
}

pub fn parse_elf_watch_variables_from_bytes(raw: &[u8]) -> Result<ElfLoadSummary, String> {
    let file = object::File::parse(raw).map_err(|e| format!("ELF 解析失败: {}", e))?;
    let mut symbols = Vec::new();
    let mut section_by_addr: HashMap<u64, String> = HashMap::new();

    for sym in file.symbols() {
        if !sym.is_definition() {
            continue;
        }
        let kind = sym.kind();
        if kind != SymbolKind::Data && kind != SymbolKind::Unknown {
            continue;
        }
        let addr = sym.address();
        let size = sym.size();
        if addr == 0 || size > 65536 {
            continue;
        }
        let Ok(name) = sym.name() else {
            continue;
        };
        if name.is_empty() || name.starts_with('$') || name.starts_with('.') || name.starts_with("__") {
            continue;
        }
        let sec_obj = sym
            .section_index()
            .and_then(|idx| file.section_by_index(idx).ok());
        let section = sec_obj
            .as_ref()
            .and_then(|sec| sec.name().ok().map(|s| s.to_string()))
            .unwrap_or_else(|| "RAM".into());
        let elf_writable = sec_obj.as_ref().and_then(|sec| match sec.flags() {
            object::SectionFlags::Elf { sh_flags } => Some((sh_flags & (object::elf::SHF_WRITE as u64)) != 0),
            _ => None,
        });
        if elf_writable == Some(false) {
            continue;
        }
        if elf_writable.is_none() && !is_writable_ram_section(&section, addr) {
            continue;
        }
        section_by_addr.insert(addr, section.clone());
        let effective_size = if size == 0 { 4 } else { size };
        let suggested = if effective_size <= 4 {
            Some(WatchVarType::from_size_hint(effective_size))
        } else {
            None
        };
        symbols.push(ElfSymbolInfo {
            name: name.to_string(),
            address: addr,
            size: effective_size,
            section,
            type_hint: None,
            suggested_var_type: suggested,
        });
    }

    // DWARF `.debug_info` type & struct member tree expansion (Ozone / STM32CubeMonitor style)
    let (has_dwarf, dwarf_vars) = extract_dwarf_variables(&file, &section_by_addr);
    let expanded_members = dwarf_vars
        .iter()
        .filter(|v| v.name.contains('.') || v.name.contains('['))
        .count();

    if !dwarf_vars.is_empty() {
        // Merge DWARF typed entries: replace matching untyped .symtab entries and add struct fields
        let mut by_key: HashMap<(String, u64), ElfSymbolInfo> = HashMap::new();
        for s in symbols {
            by_key.insert((s.name.clone(), s.address), s);
        }
        for dv in dwarf_vars {
            by_key.insert((dv.name.clone(), dv.address), dv);
        }
        symbols = by_key.into_values().collect();
    }

    symbols.sort_by(|a, b| a.name.cmp(&b.name));
    symbols.dedup_by(|a, b| a.name == b.name && a.address == b.address);
    let total_ram_symbols = symbols.len();
    Ok(ElfLoadSummary {
        symbols,
        has_dwarf,
        expanded_members,
        total_ram_symbols,
    })
}

fn dwarf_attr_string<'a>(
    dwarf: &gimli::Dwarf<EndianSlice<'a, RunTimeEndian>>,
    unit: &Unit<EndianSlice<'a, RunTimeEndian>>,
    entry: &DebuggingInformationEntry<'_, '_, EndianSlice<'a, RunTimeEndian>>,
    attr: gimli::DwAt,
) -> Option<String> {
    let val = entry.attr_value(attr).ok()??;
    dwarf
        .attr_string(unit, val)
        .ok()
        .and_then(|s| s.to_string().ok().map(|v| v.to_string()))
}

fn dwarf_eval_static_addr<'a>(
    unit: &Unit<EndianSlice<'a, RunTimeEndian>>,
    entry: &DebuggingInformationEntry<'_, '_, EndianSlice<'a, RunTimeEndian>>,
) -> Option<u64> {
    let attr = entry.attr_value(gimli::DW_AT_location).ok()??;
    let expr = match attr {
        AttributeValue::Exprloc(e) => e,
        // DWARF v2/v3 (Keil MDK / ARMCC / older GCC) encodes location expressions in Block1/2/4
        AttributeValue::Block(b) => gimli::Expression(b),
        _ => return None,
    };
    let mut ops = expr.operations(unit.encoding());
    if let Ok(Some(gimli::Operation::Address { address })) = ops.next() {
        return Some(address);
    }
    None
}

impl DwarfResolvedType {
    fn byte_size(&self) -> u64 {
        match self {
            Self::Scalar { size, .. } | Self::Opaque { size, .. } => *size,
            Self::Struct { total_size, .. } => *total_size,
            Self::Array { elem_size, count, .. } => elem_size.saturating_mul(*count as u64),
        }
    }
}

#[derive(Debug, Clone)]
enum DwarfResolvedType {
    Scalar {
        label: String,
        var_type: WatchVarType,
        size: u64,
    },
    Struct {
        #[allow(dead_code)]
        label: String,
        total_size: u64,
        members: Vec<(String, u64, DwarfResolvedType)>,
    },
    Array {
        elem: Box<DwarfResolvedType>,
        elem_size: u64,
        count: usize,
    },
    Opaque {
        label: String,
        size: u64,
    },
}

fn resolve_dwarf_type<'a>(
    dwarf: &gimli::Dwarf<EndianSlice<'a, RunTimeEndian>>,
    unit: &Unit<EndianSlice<'a, RunTimeEndian>>,
    type_offset: gimli::UnitOffset<usize>,
    depth: usize,
) -> Option<DwarfResolvedType> {
    if depth > 5 {
        return None;
    }
    let mut entries = unit.entries_at_offset(type_offset).ok()?;
    let (_, entry) = entries.next_dfs().ok()??;
    match entry.tag() {
        gimli::DW_TAG_typedef
        | gimli::DW_TAG_const_type
        | gimli::DW_TAG_volatile_type
        | gimli::DW_TAG_restrict_type => {
            if let Ok(Some(AttributeValue::UnitRef(inner))) = entry.attr_value(gimli::DW_AT_type) {
                return resolve_dwarf_type(dwarf, unit, inner, depth + 1);
            }
            None
        }
        gimli::DW_TAG_pointer_type => Some(DwarfResolvedType::Scalar {
            label: "ptr32".into(),
            var_type: WatchVarType::U32Le,
            size: 4,
        }),
        gimli::DW_TAG_enumeration_type => {
            let size = entry.attr_value(gimli::DW_AT_byte_size).ok().flatten().and_then(|v| v.udata_value()).unwrap_or(4);
            let name = dwarf_attr_string(dwarf, unit, entry, gimli::DW_AT_name).unwrap_or_else(|| "enum".into());
            let vt = WatchVarType::from_size_hint(size);
            Some(DwarfResolvedType::Scalar {
                label: format!("enum {}", name),
                var_type: vt,
                size: size.min(8).max(1),
            })
        }
        gimli::DW_TAG_base_type => {
            let size = entry.attr_value(gimli::DW_AT_byte_size).ok().flatten().and_then(|v| v.udata_value()).unwrap_or(4);
            let enc = entry.attr_value(gimli::DW_AT_encoding).ok().flatten();
            let name = dwarf_attr_string(dwarf, unit, entry, gimli::DW_AT_name).unwrap_or_default();
            let vt = match (enc, size) {
                (Some(AttributeValue::Encoding(gimli::DW_ATE_float)), 4) => WatchVarType::F32Le,
                (Some(AttributeValue::Encoding(gimli::DW_ATE_float)), 8) => WatchVarType::F64Le,
                (Some(AttributeValue::Encoding(gimli::DW_ATE_signed | gimli::DW_ATE_signed_char)), 1) => WatchVarType::I8,
                (Some(AttributeValue::Encoding(gimli::DW_ATE_signed)), 2) => WatchVarType::I16Le,
                (Some(AttributeValue::Encoding(gimli::DW_ATE_signed)), 4) => WatchVarType::I32Le,
                (Some(AttributeValue::Encoding(gimli::DW_ATE_signed)), 8) => WatchVarType::I64Le,
                (_, 1) => WatchVarType::U8,
                (_, 2) => WatchVarType::U16Le,
                (_, 8) => WatchVarType::U64Le,
                _ => WatchVarType::U32Le,
            };
            Some(DwarfResolvedType::Scalar {
                label: if name.is_empty() { vt.label().to_string() } else { name },
                var_type: vt,
                size: size.min(8).max(1),
            })
        }
        gimli::DW_TAG_structure_type | gimli::DW_TAG_union_type => {
            let is_union = entry.tag() == gimli::DW_TAG_union_type;
            let sname = dwarf_attr_string(dwarf, unit, entry, gimli::DW_AT_name)
                .unwrap_or_else(|| if is_union { "union".into() } else { "struct".into() });
            let total_size = entry
                .attr_value(gimli::DW_AT_byte_size)
                .ok()
                .flatten()
                .and_then(|v| v.udata_value())
                .unwrap_or(0);
            let mut members = Vec::new();
            let mut tree = unit.entries_tree(Some(type_offset)).ok()?;
            let root = tree.root().ok()?;
            let mut children = root.children();
            while let Ok(Some(child)) = children.next() {
                let c_entry = child.entry();
                if c_entry.tag() != gimli::DW_TAG_member {
                    continue;
                }
                // Skip bitfields so write-back never corrupts sibling bits in the storage unit
                if c_entry.attr_value(gimli::DW_AT_bit_size).ok().flatten().is_some()
                    || c_entry.attr_value(gimli::DW_AT_data_bit_offset).ok().flatten().is_some()
                {
                    continue;
                }
                let m_name = dwarf_attr_string(dwarf, unit, c_entry, gimli::DW_AT_name).unwrap_or_default();
                let offset = if is_union {
                    0
                } else {
                    // Skip C++ static data members / declarations that have no struct field offset
                    if c_entry.attr_value(gimli::DW_AT_external).ok().flatten().is_some()
                        || c_entry.attr_value(gimli::DW_AT_declaration).ok().flatten().is_some()
                    {
                        continue;
                    }
                    match c_entry.attr_value(gimli::DW_AT_data_member_location).ok().flatten() {
                        None => continue,
                        Some(v) if v.udata_value().is_some() => v.udata_value().unwrap_or(0),
                        Some(AttributeValue::Exprloc(expr)) => {
                            let mut ops = expr.operations(unit.encoding());
                            match ops.next() {
                                Ok(Some(gimli::Operation::PlusConstant { value })) => value,
                                Ok(Some(gimli::Operation::UnsignedConstant { value })) => value,
                                _ => continue,
                            }
                        }
                        Some(AttributeValue::Block(block)) => {
                            let mut ops = gimli::Expression(block).operations(unit.encoding());
                            match ops.next() {
                                Ok(Some(gimli::Operation::PlusConstant { value })) => value,
                                Ok(Some(gimli::Operation::UnsignedConstant { value })) => value,
                                _ => continue,
                            }
                        }
                        Some(_) => continue,
                    }
                };
                if let Ok(Some(AttributeValue::UnitRef(mt))) = c_entry.attr_value(gimli::DW_AT_type) {
                    if let Some(resolved) = resolve_dwarf_type(dwarf, unit, mt, depth + 1) {
                        // Allow anonymous inner struct/union flattening (common in CMSIS headers)
                        if m_name.is_empty() && !matches!(resolved, DwarfResolvedType::Struct { .. }) {
                            continue;
                        }
                        members.push((m_name, offset, resolved));
                    }
                }
                if members.len() >= 32 {
                    break;
                }
            }
            Some(DwarfResolvedType::Struct {
                label: sname,
                total_size,
                members,
            })
        }
        gimli::DW_TAG_array_type => {
            let inner_ref = match entry.attr_value(gimli::DW_AT_type).ok().flatten() {
                Some(AttributeValue::UnitRef(r)) => r,
                _ => return None,
            };
            let elem = resolve_dwarf_type(dwarf, unit, inner_ref, depth + 1)?;
            let base_elem_size = elem.byte_size();
            if base_elem_size == 0 {
                return None;
            }
            let mut dims: Vec<usize> = Vec::new();
            let mut tree = unit.entries_tree(Some(type_offset)).ok()?;
            if let Ok(root) = tree.root() {
                let mut children = root.children();
                while let Ok(Some(child)) = children.next() {
                    if child.entry().tag() == gimli::DW_TAG_subrange_type {
                        let c = child.entry();
                        let dim_cnt = if let Some(ub_attr) = c.attr_value(gimli::DW_AT_upper_bound).ok().flatten() {
                            ub_attr
                                .udata_value()
                                .map(|ub| (ub as usize).saturating_add(1))
                                .or_else(|| ub_attr.sdata_value().filter(|&v| v >= 0).map(|ub| (ub as usize).saturating_add(1)))
                        } else if let Some(cnt_attr) = c.attr_value(gimli::DW_AT_count).ok().flatten() {
                            cnt_attr
                                .udata_value()
                                .map(|cnt| cnt as usize)
                                .or_else(|| cnt_attr.sdata_value().filter(|&v| v >= 0).map(|cnt| cnt as usize))
                        } else {
                            None
                        };
                        if let Some(d) = dim_cnt.filter(|&d| d > 0) {
                            dims.push(d);
                        }
                    }
                }
            }
            if dims.is_empty() {
                return None;
            }
            // Build nested Array types from innermost dimension outward using TRUE dim stride
            // before capping rendered preview count at 8, so m[1][0] always computes exact RAM offset!
            let mut cur = elem;
            let mut cur_size = base_elem_size;
            for &true_dim in dims.iter().rev() {
                cur = DwarfResolvedType::Array {
                    elem: Box::new(cur),
                    elem_size: cur_size,
                    count: true_dim.min(8),
                };
                cur_size = cur_size.saturating_mul(true_dim as u64);
            }
            Some(cur)
        }
        _ => Some(DwarfResolvedType::Opaque {
            label: "data".into(),
            size: 4,
        }),
    }
}

fn flatten_dwarf_var(
    prefix: &str,
    base_addr: u64,
    section: &str,
    ty: &DwarfResolvedType,
    out: &mut Vec<ElfSymbolInfo>,
) {
    if out.len() >= 4000 {
        return;
    }
    match ty {
        DwarfResolvedType::Scalar { label, var_type, size } => {
            out.push(ElfSymbolInfo {
                name: prefix.to_string(),
                address: base_addr,
                size: *size,
                section: section.to_string(),
                type_hint: Some(label.clone()),
                suggested_var_type: Some(*var_type),
            });
        }
        DwarfResolvedType::Struct { members, .. } => {
            for (m_name, offset, m_ty) in members {
                let full_name = if m_name.is_empty() {
                    prefix.to_string()
                } else {
                    format!("{}.{}", prefix, m_name)
                };
                flatten_dwarf_var(&full_name, base_addr.saturating_add(*offset), section, m_ty, out);
            }
        }
        DwarfResolvedType::Array { elem, elem_size, count } => {
            for i in 0..(*count).min(8) {
                let full_name = format!("{}[{}]", prefix, i);
                flatten_dwarf_var(
                    &full_name,
                    base_addr.saturating_add(*elem_size * i as u64),
                    section,
                    elem,
                    out,
                );
            }
        }
        DwarfResolvedType::Opaque { label, size } => {
            out.push(ElfSymbolInfo {
                name: prefix.to_string(),
                address: base_addr,
                size: *size,
                section: section.to_string(),
                type_hint: Some(label.clone()),
                suggested_var_type: Some(WatchVarType::from_size_hint(*size)),
            });
        }
    }
}

fn extract_dwarf_variables(
    file: &object::File<'_>,
    section_by_addr: &HashMap<u64, String>,
) -> (bool, Vec<ElfSymbolInfo>) {
    if file.section_by_name(".debug_info").is_none() {
        return (false, Vec::new());
    }
    let endian = if file.is_little_endian() {
        RunTimeEndian::Little
    } else {
        RunTimeEndian::Big
    };
    let load_section = |id: gimli::SectionId| -> Result<EndianSlice<'_, RunTimeEndian>, ()> {
        let data = file
            .section_by_name(id.name())
            .and_then(|s| s.data().ok())
            .unwrap_or(&[]);
        Ok(EndianSlice::new(data, endian))
    };
    let Ok(dwarf) = gimli::Dwarf::load(load_section) else {
        return (false, Vec::new());
    };

    // Build ELF section address ranges so DWARF variables in Flash `.rodata` NEVER default to "RAM"
    let section_ranges: Vec<(u64, u64, String)> = file
        .sections()
        .filter_map(|s| {
            let sz = s.size();
            let addr = s.address();
            if sz == 0 || addr == 0 {
                return None;
            }
            let name = s.name().ok()?.to_string();
            Some((addr, addr.saturating_add(sz), name))
        })
        .collect();

    let mut out = Vec::new();
    let mut units = dwarf.units();
    while let Ok(Some(header)) = units.next() {
        let Ok(unit) = dwarf.unit(header) else {
            continue;
        };
        let mut entries = unit.entries();
        while let Ok(Some((_, entry))) = entries.next_dfs() {
            if entry.tag() != gimli::DW_TAG_variable {
                continue;
            }
            let Some(addr) = dwarf_eval_static_addr(&unit, entry) else {
                continue;
            };
            if addr == 0 {
                continue;
            }
            let section = section_by_addr
                .get(&addr)
                .cloned()
                .or_else(|| {
                    section_ranges
                        .iter()
                        .find(|(s, e, _)| addr >= *s && addr < *e)
                        .map(|(_, _, n)| n.clone())
                })
                .unwrap_or_default();
            if !is_writable_ram_section(&section, addr) {
                continue;
            }
            let Some(name) = dwarf_attr_string(&dwarf, &unit, entry, gimli::DW_AT_name) else {
                continue;
            };
            if name.is_empty() || name.starts_with("__") {
                continue;
            }
            if let Ok(Some(AttributeValue::UnitRef(type_off))) = entry.attr_value(gimli::DW_AT_type) {
                if let Some(resolved) = resolve_dwarf_type(&dwarf, &unit, type_off, 0) {
                    flatten_dwarf_var(&name, addr, &section, &resolved, &mut out);
                }
            }
            if out.len() >= 4000 {
                break;
            }
        }
    }
    (true, out)
}

/// Resolve a Flash/code address (PC or LR) to function name + source `file.c:line` using DWARF `addr2line`.
pub fn resolve_elf_address(elf_path: &Path, address: u64) -> Result<ElfAddressLocation, String> {
    let raw = read_elf_bounded(elf_path)?;
    resolve_elf_address_from_bytes(&raw, address)
}

pub fn resolve_elf_address_from_bytes(raw: &[u8], address: u64) -> Result<ElfAddressLocation, String> {
    let file = object::File::parse(raw).map_err(|e| format!("ELF 解析失败: {}", e))?;
    // Clear Thumb bit (bit 0) for Cortex-M instruction address lookup
    let lookup_addr = address & !1u64;
    let mut func_name: Option<String> = None;
    let mut src_file: Option<String> = None;
    let mut src_line: Option<u32> = None;

    let endian = if file.is_little_endian() {
        RunTimeEndian::Little
    } else {
        RunTimeEndian::Big
    };
    let load_section = |id: gimli::SectionId| -> Result<EndianSlice<'_, RunTimeEndian>, ()> {
        let data = file
            .section_by_name(id.name())
            .and_then(|s| s.data().ok())
            .unwrap_or(&[]);
        Ok(EndianSlice::new(data, endian))
    };
    if let Ok(dwarf) = gimli::Dwarf::load(load_section) {
        if let Ok(ctx) = addr2line::Context::from_dwarf(dwarf) {
            if let Ok(Some(loc)) = ctx.find_location(lookup_addr) {
                src_file = loc.file.map(str::to_string);
                src_line = loc.line;
            }
            if let Ok(mut frames) = ctx.find_frames(lookup_addr).skip_all_loads() {
                if let Ok(Some(frame)) = frames.next() {
                    if let Some(f) = frame.function {
                        func_name = f.demangle().ok().map(|cow| cow.into_owned());
                    }
                    if src_file.is_none() {
                        if let Some(loc) = frame.location {
                            src_file = loc.file.map(str::to_string);
                            src_line = loc.line;
                        }
                    }
                }
            }
        }
    }

    // Fallback to `.symtab` function symbol range lookup if no DWARF line info exists
    if func_name.is_none() {
        for sym in file.symbols() {
            let s_addr = sym.address() & !1u64;
            let s_size = sym.size();
            if s_addr > 0
                && s_size > 0
                && lookup_addr >= s_addr
                && s_addr.checked_add(s_size).map_or(false, |end| lookup_addr < end)
            {
                if let Ok(n) = sym.name() {
                    if !n.is_empty() && !n.starts_with('$') {
                        func_name = Some(format!("{}+0x{:X}", n, lookup_addr - s_addr));
                        break;
                    }
                }
            }
        }
    }

    Ok(ElfAddressLocation {
        address,
        function: func_name,
        file: src_file,
        line: src_line,
    })
}

/// Unwind an ARM Cortex-M exception stack frame from `EXC_RETURN` (LR), `MSP`/`PSP`, and 32 raw stack bytes.
pub fn decode_cortex_m_exception_frame(
    exc_return: u32,
    msp: u32,
    psp: u32,
    stacked_32bytes: &[u8],
    elf_bytes: Option<&[u8]>,
) -> Result<CortexMExceptionFrame, String> {
    if stacked_32bytes.len() < 32 {
        return Err("Cortex-M 异常栈帧至少需要 32 字节（R0..R3, R12, LR, PC, xPSR）".into());
    }
    if (exc_return & 0xF000_0000) != 0xF000_0000 {
        return Err(format!("LR 0x{:08X} 不是合法的 Cortex-M EXC_RETURN 异常返回魔数", exc_return));
    }
    let used_psp = (exc_return & 0x04) != 0;
    let has_fpu_frame = (exc_return & 0x10) == 0;
    let frame_sp = if used_psp { psp } else { msp };
    let w = |i: usize| -> u32 {
        let o = i * 4;
        u32::from_le_bytes([
            stacked_32bytes[o],
            stacked_32bytes[o + 1],
            stacked_32bytes[o + 2],
            stacked_32bytes[o + 3],
        ])
    };
    let stacked_lr = w(5);
    let stacked_pc = w(6);
    let pc_location = elf_bytes.and_then(|raw| resolve_elf_address_from_bytes(raw, stacked_pc as u64).ok());
    let lr_location = elf_bytes.and_then(|raw| resolve_elf_address_from_bytes(raw, stacked_lr as u64).ok());
    Ok(CortexMExceptionFrame {
        exc_return,
        used_psp,
        has_fpu_frame,
        frame_sp,
        r0: w(0),
        r1: w(1),
        r2: w(2),
        r3: w(3),
        r12: w(4),
        stacked_lr,
        stacked_pc,
        xpsr: w(7),
        pc_location,
        lr_location,
    })
}

/// Find all starting byte offsets where `pattern` occurs inside `data`.
pub fn search_bytes_in_memory(data: &[u8], pattern: &[u8]) -> Vec<usize> {
    if pattern.is_empty() || pattern.len() > data.len() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for i in 0..=(data.len() - pattern.len()) {
        if &data[i..i + pattern.len()] == pattern {
            matches.push(i);
        }
    }
    matches
}

/// Return byte offsets where `current` differs from `baseline`.
pub fn diff_memory_snapshots(baseline: &[u8], current: &[u8]) -> Vec<usize> {
    let min_len = baseline.len().min(current.len());
    let mut diffs = Vec::new();
    for i in 0..min_len {
        if baseline[i] != current[i] {
            diffs.push(i);
        }
    }
    for i in min_len..current.len() {
        diffs.push(i);
    }
    diffs
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfSectionSummary {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub is_alloc: bool,
    pub is_writable: bool,
    pub is_executable: bool,
    pub is_nobits: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfFunctionRange {
    pub name: String,
    pub start: u64,
    pub end: u64,
}

/// Cached singleton ELF analysis artifact shared across Flasher, Analyzer, HardFault,
/// RTOS Tracer, Live Watch, and MCU Profiler without repeated 128MB disk reads.
#[derive(Debug, Clone)]
pub struct ParsedElfArtifact {
    pub path: PathBuf,
    pub mtime: Option<SystemTime>,
    pub file_len: u64,
    pub watch_summary: ElfLoadSummary,
    pub sections: Vec<ElfSectionSummary>,
    pub flash_used_bytes: u64,
    pub ram_used_bytes: u64,
    pub top_symbols: Vec<(String, String, u64)>,
    pub functions: Vec<ElfFunctionRange>,
    pub raw_bytes: Arc<[u8]>,
}

impl ParsedElfArtifact {
    pub fn parse_from_path(path: &Path) -> Result<Self, String> {
        let meta = fs::metadata(path).map_err(|e| format!("无法读取 ELF 元数据: {}", e))?;
        let file_len = meta.len();
        if file_len > MAX_ELF_BYTES {
            return Err(format!(
                "ELF 文件过大 ({} MB > 128 MB 上限)",
                file_len / (1024 * 1024)
            ));
        }
        let mtime = meta.modified().ok();
        let raw = fs::read(path).map_err(|e| format!("读取 ELF 文件失败: {}", e))?;
        Self::parse_from_bytes(path.to_path_buf(), mtime, file_len, raw)
    }

    pub fn parse_from_bytes(
        path: PathBuf,
        mtime: Option<SystemTime>,
        file_len: u64,
        raw: Vec<u8>,
    ) -> Result<Self, String> {
        let watch_summary = parse_elf_watch_variables_from_bytes(&raw)?;
        let file = object::File::parse(raw.as_slice()).map_err(|e| format!("ELF 解析失败: {}", e))?;

        let mut sections = Vec::new();
        let mut flash_used_bytes = 0u64;
        let mut ram_used_bytes = 0u64;

        for sec in file.sections() {
            let sz = sec.size();
            if sz == 0 {
                continue;
            }
            let Ok(name_str) = sec.name() else {
                continue;
            };
            let low = name_str.to_ascii_lowercase();
            if low.starts_with(".debug")
                || low == ".symtab"
                || low == ".strtab"
                || low == ".shstrtab"
                || low == ".comment"
                || low.starts_with(".arm.attributes")
            {
                continue;
            }
            let addr = sec.address();
            let kind = sec.kind();
            let is_nobits = kind == SectionKind::UninitializedData || kind == SectionKind::UninitializedTls;
            let (is_alloc, is_writable, is_executable) = match sec.flags() {
                object::SectionFlags::Elf { sh_flags } => (
                    (sh_flags & (object::elf::SHF_ALLOC as u64)) != 0,
                    (sh_flags & (object::elf::SHF_WRITE as u64)) != 0,
                    (sh_flags & (object::elf::SHF_EXECINSTR as u64)) != 0,
                ),
                _ => (
                    kind != SectionKind::Metadata && kind != SectionKind::Other,
                    is_writable_ram_section(name_str, addr),
                    kind == SectionKind::Text,
                ),
            };
            if is_alloc {
                let is_init_data = is_writable && !is_nobits && (low == ".data" || low.starts_with(".data.") || low.starts_with("rw_"));
                if is_init_data {
                    flash_used_bytes = flash_used_bytes.saturating_add(sz);
                    ram_used_bytes = ram_used_bytes.saturating_add(sz);
                } else if is_writable || is_nobits || low.contains("stack") || low.contains("heap") {
                    ram_used_bytes = ram_used_bytes.saturating_add(sz);
                } else {
                    // Read-only allocated section (includes `.vectors` at 0x0000_0000, `.text`, `.rodata`)
                    flash_used_bytes = flash_used_bytes.saturating_add(sz);
                }
            }
            sections.push(ElfSectionSummary {
                name: name_str.to_string(),
                address: addr,
                size: sz,
                is_alloc,
                is_writable,
                is_executable,
                is_nobits,
            });
        }

        let mut top_symbols: Vec<(String, String, u64)> = Vec::new();
        let mut functions: Vec<ElfFunctionRange> = Vec::new();
        for sym in file.symbols() {
            if !sym.is_definition() {
                continue;
            }
            let sz = sym.size();
            if sz == 0 {
                continue;
            }
            let Ok(name) = sym.name() else {
                continue;
            };
            if name.is_empty() || name.starts_with('$') {
                continue;
            }
            let sec_name = sym
                .section_index()
                .and_then(|idx| file.section_by_index(idx).ok())
                .and_then(|s| s.name().ok().map(str::to_string))
                .unwrap_or_else(|| "SYM".into());
            top_symbols.push((name.to_string(), sec_name, sz));

            let clean_addr = sym.address() & !1u64;
            if sym.kind() == SymbolKind::Text || (clean_addr > 0 && sym.kind() == SymbolKind::Unknown) {
                functions.push(ElfFunctionRange {
                    name: name.to_string(),
                    start: clean_addr,
                    end: clean_addr.saturating_add(sz),
                });
            }
        }
        top_symbols.sort_by(|a, b| b.2.cmp(&a.2));
        top_symbols.truncate(200);
        functions.sort_by_key(|f| f.start);
        functions.dedup_by(|a, b| a.start == b.start && a.name == b.name);

        Ok(Self {
            path,
            mtime,
            file_len,
            watch_summary,
            sections,
            flash_used_bytes,
            ram_used_bytes,
            top_symbols,
            functions,
            raw_bytes: Arc::from(raw.into_boxed_slice()),
        })
    }

    /// O(log N) function symbol lookup for PC sampling profiler.
    pub fn lookup_function(&self, pc: u64) -> Option<&ElfFunctionRange> {
        let clean_pc = pc & !1u64;
        let idx = self.functions.partition_point(|f| f.start <= clean_pc);
        if idx == 0 {
            return None;
        }
        self.functions[..idx]
            .iter()
            .rev()
            .take(4)
            .find(|f| clean_pc >= f.start && clean_pc < f.end)
    }

    pub fn resolve_address(&self, address: u64) -> Result<ElfAddressLocation, String> {
        resolve_elf_address_from_bytes(&self.raw_bytes, address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_var_decodes_and_encodes_all_scalar_types() {
        assert_eq!(WatchVarType::U8.decode(&[0xFE]), Some(254.0));
        assert_eq!(WatchVarType::I8.decode(&[0xFE]), Some(-2.0));
        assert_eq!(WatchVarType::U16Le.decode(&[0x34, 0x12]), Some(0x1234 as f64));
        assert_eq!(WatchVarType::I16Le.decode(&(-1234i16).to_le_bytes()), Some(-1234.0));
        assert_eq!(WatchVarType::U32Le.decode(&0x12345678u32.to_le_bytes()), Some(0x12345678u32 as f64));
        assert_eq!(WatchVarType::I32Le.decode(&(-42i32).to_le_bytes()), Some(-42.0));
        let f = WatchVarType::F32Le.decode(&3.25f32.to_le_bytes()).unwrap();
        assert!((f - 3.25).abs() < 1e-6);
        assert_eq!(WatchVarType::F32Le.decode(&f32::NAN.to_le_bytes()), None);
        assert_eq!(WatchVarType::U32Le.decode(&[0x01, 0x02]), None);

        // Encode round-trip for online write-back
        let enc_f32 = WatchVarType::F32Le.encode(3.25).unwrap();
        assert!((WatchVarType::F32Le.decode(&enc_f32).unwrap() - 3.25).abs() < 1e-6);
        let enc_i16 = WatchVarType::I16Le.encode(-512.0).unwrap();
        assert_eq!(WatchVarType::I16Le.decode(&enc_i16), Some(-512.0));
        assert!(WatchVarType::F32Le.encode(f64::NAN).is_err());
    }

    #[test]
    fn ram_section_filter_excludes_rodata_and_accepts_keil_iram() {
        assert!(!is_writable_ram_section(".rodata", 0x0800_4000));
        assert!(!is_writable_ram_section(".rodata.str1.4", 0x0800_5000));
        assert!(is_writable_ram_section("RW_IRAM1", 0x1000_0100));
        assert!(is_writable_ram_section(".ccmram", 0x1000_0200));
        assert!(is_writable_ram_section(".bss", 0x2000_0000));
    }

    #[test]
    fn decodes_cortex_m_exception_stack_frame_msp_and_psp() {
        let mut stack = Vec::new();
        for w in [0x11u32, 0x22, 0x33, 0x44, 0x55, 0x0800_1235, 0x0800_4560, 0x6100_0000] {
            stack.extend_from_slice(&w.to_le_bytes());
        }
        // EXC_RETURN = 0xFFFFFFFD -> Thread mode, PSP, basic frame (bit 4 = 1)
        let f = decode_cortex_m_exception_frame(0xFFFF_FFFD, 0x2000_1000, 0x2000_4000, &stack, None).unwrap();
        assert!(f.used_psp);
        assert!(!f.has_fpu_frame);
        assert_eq!(f.frame_sp, 0x2000_4000);
        assert_eq!(f.stacked_pc, 0x0800_4560);
        assert_eq!(f.stacked_lr, 0x0800_1235);
    }

    #[test]
    fn memory_search_and_snapshot_diff_are_exact() {
        let mem = [0xAA, 0x55, 0x01, 0x02, 0xAA, 0x55, 0xFF];
        assert_eq!(search_bytes_in_memory(&mem, &[0xAA, 0x55]), vec![0, 4]);
        assert!(search_bytes_in_memory(&mem, &[]).is_empty());

        let modified = [0xAA, 0x55, 0x99, 0x02, 0xAA, 0x55, 0x00, 0x11];
        assert_eq!(diff_memory_snapshots(&mem, &modified), vec![2, 6, 7]);
    }

    #[test]
    fn rejects_non_exc_return_lr_in_exception_frame_decoder() {
        let stack = vec![0u8; 32];
        // Normal Thumb LR (0x08001235) is NOT a valid EXC_RETURN (0xFFFFFFxx)
        assert!(decode_cortex_m_exception_frame(0x0800_1235, 0x2000_1000, 0x2000_4000, &stack, None).is_err());
    }

    #[test]
    fn watch_var_encode_rejects_out_of_range_instead_of_clamping() {
        assert!(WatchVarType::U8.encode(256.0).is_err());
        assert!(WatchVarType::U8.encode(-1.0).is_err());
        assert!(WatchVarType::I8.encode(128.0).is_err());
        assert!(WatchVarType::I8.encode(-129.0).is_err());
        assert!(WatchVarType::U16Le.encode(70000.0).is_err());
        assert!(WatchVarType::I16Le.encode(-40000.0).is_err());
        assert!(WatchVarType::U32Le.encode(-5.0).is_err());
        assert!(WatchVarType::U8.encode(255.0).is_ok());
        assert!(WatchVarType::I8.encode(-128.0).is_ok());

        // Lossless 64-bit integer roundtrip via WatchValue (above f64 2^53 precision limit!)
        let exact_u64 = 0x1122_3344_5566_7789u64;
        let parsed = WatchValue::parse_text("0x1122334455667789", WatchVarType::U64Le).unwrap();
        assert_eq!(parsed, WatchValue::Unsigned(exact_u64));
        let encoded = WatchVarType::U64Le.encode_typed(parsed).unwrap();
        let decoded = WatchVarType::U64Le.decode_typed(&encoded).unwrap();
        assert_eq!(decoded, WatchValue::Unsigned(exact_u64));
        assert_eq!(decoded.format_adaptive(true), "0x1122334455667789");
        assert_eq!(WatchValue::Float(0.0005).format_adaptive(false), "5.0000e-4");
    }
}
