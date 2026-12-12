use object::{Object, ObjectSection, ObjectSymbol, SymbolKind};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElfSymbolInfo {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub section: String,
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
            _ => Self::U32Le,
        }
    }

    pub fn from_size_hint(size: u64) -> Self {
        match size {
            1 => Self::U8,
            2 => Self::U16Le,
            _ => Self::U32Le,
        }
    }

    pub fn byte_len(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16Le | Self::I16Le => 2,
            Self::U32Le | Self::I32Le | Self::F32Le => 4,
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
        }
    }
}

/// Parse global data/object symbols from an ELF/AXF binary for SWD Live Watch.
pub fn parse_elf_global_symbols(path: &Path) -> Result<Vec<ElfSymbolInfo>, String> {
    let raw = fs::read(path).map_err(|e| format!("读取 ELF 文件失败: {}", e))?;
    parse_elf_global_symbols_from_bytes(&raw)
}

pub fn parse_elf_global_symbols_from_bytes(raw: &[u8]) -> Result<Vec<ElfSymbolInfo>, String> {
    let file = object::File::parse(raw).map_err(|e| format!("ELF 解析失败: {}", e))?;
    let mut symbols = Vec::new();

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
        if addr == 0 || size == 0 || size > 256 {
            continue;
        }
        let Ok(name) = sym.name() else {
            continue;
        };
        if name.is_empty() || name.starts_with('$') || name.starts_with('.') {
            continue;
        }
        let section = sym
            .section_index()
            .and_then(|idx| file.section_by_index(idx).ok())
            .and_then(|sec| sec.name().ok().map(|s| s.to_string()))
            .unwrap_or_else(|| "RAM".into());

        // Prefer writable RAM sections (.data, .bss, .ram, .sram) or Cortex-M SRAM range 0x2000_0000..0x3FFF_FFFF
        let is_ram_section = section.contains("bss")
            || section.contains("data")
            || section.contains("ram")
            || (0x2000_0000..0x4000_0000).contains(&addr);
        if !is_ram_section {
            continue;
        }

        symbols.push(ElfSymbolInfo {
            name: name.to_string(),
            address: addr,
            size,
            section,
        });
    }

    symbols.sort_by(|a, b| a.name.cmp(&b.name));
    symbols.dedup_by(|a, b| a.name == b.name && a.address == b.address);
    Ok(symbols)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_var_decodes_all_scalar_types() {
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
    }

    #[test]
    fn memory_search_and_snapshot_diff_are_exact() {
        let mem = [0xAA, 0x55, 0x01, 0x02, 0xAA, 0x55, 0xFF];
        assert_eq!(search_bytes_in_memory(&mem, &[0xAA, 0x55]), vec![0, 4]);
        assert!(search_bytes_in_memory(&mem, &[]).is_empty());

        let modified = [0xAA, 0x55, 0x99, 0x02, 0xAA, 0x55, 0x00, 0x11];
        assert_eq!(diff_memory_snapshots(&mem, &modified), vec![2, 6, 7]);
    }
}
