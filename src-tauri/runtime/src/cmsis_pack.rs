//! Pure-Rust CMSIS-Pack (`.pack`) Parser, `.FLM` Flash Algorithm Extractor & SVD Index.
//!
//! Converts any standard ARM Keil CMSIS-Pack (INGChips, STM32, GD32, Nordic, NXP, ...) into
//! native `probe-rs` `ChipFamily` / `RawFlashAlgorithm` definitions at runtime with ZERO Python!

use object::{Object, ObjectSection, ObjectSymbol};
use probe_rs_target::{
    ArmCoreAccessOptions, Chip, ChipFamily, Core, CoreAccessOptions, CoreType, FlashProperties,
    MemoryAccess, MemoryRegion, NvmRegion, RamRegion, RawFlashAlgorithm, SectorDescription,
    TargetDescriptionSource,
};
use roxmltree::Node;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
const DEFAULT_FLM_STACK_BYTES: u32 = 1024;

#[derive(Debug, Clone)]
pub struct PackMemorySpec {
    pub id: String,
    pub start: u64,
    pub size: u64,
    pub is_ram: bool,
    pub is_boot: bool,
}

#[derive(Debug, Clone)]
pub struct PackAlgorithmSpec {
    pub flm_member: String,
    pub start: Option<u64>,
    pub size: Option<u64>,
    pub ram_start: Option<u64>,
    pub ram_size: Option<u64>,
    pub default: bool,
}

#[derive(Debug, Clone)]
pub struct PackDeviceInfo {
    pub name: String,
    pub family: String,
    pub core_type: CoreType,
    pub clock_hz: Option<u64>,
    pub svd_member: Option<String>,
    pub memories: Vec<PackMemorySpec>,
    pub algorithms: Vec<PackAlgorithmSpec>,
}

#[derive(Debug, Clone)]
pub struct ParsedPack {
    pub vendor: String,
    pub name: String,
    pub version: String,
    pub source_path: Option<PathBuf>,
    pub devices: Vec<PackDeviceInfo>,
    pub chip_families: Vec<ChipFamily>,
}

#[derive(Default)]
struct PackRegistryState {
    loaded_paths: HashSet<PathBuf>,
    registered_families: HashSet<String>,
    /// device_name (lowercase) -> (pack_path, svd_member_path)
    device_svd_index: HashMap<String, (PathBuf, String)>,
    /// canonical chip names registered into probe-rs from packs
    registered_devices: HashMap<String, String>,
    scanned_defaults: bool,
}

static PACK_REG: OnceLock<Mutex<PackRegistryState>> = OnceLock::new();

fn registry() -> &'static Mutex<PackRegistryState> {
    PACK_REG.get_or_init(|| Mutex::new(PackRegistryState::default()))
}

fn parse_num(s: &str) -> Result<u64, String> {
    let t = s.trim();
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).map_err(|e| format!("Invalid hex '{t}': {e}"))
    } else {
        t.parse::<u64>()
            .map_err(|e| format!("Invalid integer '{t}': {e}"))
    }
}

fn map_dcore(dcore: &str) -> CoreType {
    match dcore.trim().to_ascii_lowercase().as_str() {
        "cortex-m0" | "cortex-m0+" | "cortex-m1" | "sc000" => CoreType::Armv6m,
        "cortex-m3" | "sc300" => CoreType::Armv7m,
        "cortex-m4" | "cortex-m7" => CoreType::Armv7em,
        "cortex-m23" | "cortex-m33" | "cortex-m35p" | "cortex-m55" | "cortex-m85"
        | "star-mc1" => CoreType::Armv8m,
        _ => CoreType::Armv7m,
    }
}

#[derive(Clone, Default)]
struct InheritedCtx {
    family_name: String,
    core_type: Option<CoreType>,
    clock_hz: Option<u64>,
    svd_member: Option<String>,
    memories: Vec<PackMemorySpec>,
    algorithms: Vec<PackAlgorithmSpec>,
}

fn apply_node_properties(node: Node<'_, '_>, ctx: &mut InheritedCtx) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "processor" => {
                if let Some(dc) = child.attribute("Dcore") {
                    ctx.core_type = Some(map_dcore(dc));
                }
                if let Some(clk) = child.attribute("Dclock").and_then(|s| parse_num(s).ok()) {
                    ctx.clock_hz = Some(clk);
                }
            }
            "debug" => {
                if let Some(svd) = child.attribute("svd").map(str::trim).filter(|s| !s.is_empty()) {
                    ctx.svd_member = Some(svd.replace('\\', "/"));
                }
            }
            "memory" => {
                let id = child
                    .attribute("id")
                    .or_else(|| child.attribute("name"))
                    .unwrap_or("MEM")
                    .to_string();
                let start = child.attribute("start").and_then(|s| parse_num(s).ok());
                let size = child.attribute("size").and_then(|s| parse_num(s).ok());
                if let (Some(start), Some(size)) = (start, size) {
                    if size == 0 {
                        continue;
                    }
                    let id_up = id.to_ascii_uppercase();
                    let access = child.attribute("access").unwrap_or("");
                    let is_ram = id_up.contains("RAM")
                        || access.contains('w')
                        || (start >= 0x2000_0000 && start < 0x4000_0000 && !id_up.contains("ROM"));
                    let is_boot = matches!(
                        child.attribute("startup"),
                        Some("1") | Some("true") | Some("TRUE")
                    );
                    // Override existing memory with same id if redefined in a deeper node
                    if let Some(existing) = ctx.memories.iter_mut().find(|m| m.id == id) {
                        existing.start = start;
                        existing.size = size;
                        existing.is_ram = is_ram;
                        existing.is_boot = is_boot;
                    } else {
                        ctx.memories.push(PackMemorySpec {
                            id,
                            start,
                            size,
                            is_ram,
                            is_boot,
                        });
                    }
                }
            }
            "algorithm" => {
                if let Some(name) = child.attribute("name").map(str::trim).filter(|s| !s.is_empty()) {
                    let spec = PackAlgorithmSpec {
                        flm_member: name.replace('\\', "/"),
                        start: child.attribute("start").and_then(|s| parse_num(s).ok()),
                        size: child.attribute("size").and_then(|s| parse_num(s).ok()),
                        ram_start: child.attribute("RAMstart").and_then(|s| parse_num(s).ok()),
                        ram_size: child.attribute("RAMsize").and_then(|s| parse_num(s).ok()),
                        default: matches!(
                            child.attribute("default"),
                            Some("1") | Some("true") | Some("TRUE")
                        ),
                    };
                    if let Some(existing) = ctx
                        .algorithms
                        .iter_mut()
                        .find(|a| a.flm_member.eq_ignore_ascii_case(&spec.flm_member))
                    {
                        *existing = spec;
                    } else {
                        ctx.algorithms.push(spec);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_devices_recursive(
    node: Node<'_, '_>,
    parent_ctx: &InheritedCtx,
    out: &mut Vec<PackDeviceInfo>,
) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "family" => {
                let mut ctx = parent_ctx.clone();
                if let Some(fam) = child.attribute("Dfamily") {
                    ctx.family_name = fam.trim().to_string();
                }
                apply_node_properties(child, &mut ctx);
                collect_devices_recursive(child, &ctx, out);
            }
            "subFamily" => {
                let mut ctx = parent_ctx.clone();
                if let Some(sf) = child.attribute("DsubFamily") {
                    if ctx.family_name.is_empty() {
                        ctx.family_name = sf.trim().to_string();
                    }
                }
                apply_node_properties(child, &mut ctx);
                collect_devices_recursive(child, &ctx, out);
            }
            "device" => {
                let mut ctx = parent_ctx.clone();
                apply_node_properties(child, &mut ctx);
                let dev_name = child
                    .attribute("Dname")
                    .unwrap_or("UnknownDevice")
                    .trim()
                    .to_string();
                let variants: Vec<Node<'_, '_>> = child
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "variant")
                    .collect();
                if variants.is_empty() {
                    out.push(PackDeviceInfo {
                        name: dev_name,
                        family: ctx.family_name.clone(),
                        core_type: ctx.core_type.unwrap_or(CoreType::Armv7m),
                        clock_hz: ctx.clock_hz,
                        svd_member: ctx.svd_member.clone(),
                        memories: ctx.memories.clone(),
                        algorithms: ctx.algorithms.clone(),
                    });
                } else {
                    for var in variants {
                        let mut vctx = ctx.clone();
                        apply_node_properties(var, &mut vctx);
                        let vname = var
                            .attribute("Dvariant")
                            .unwrap_or(&dev_name)
                            .trim()
                            .to_string();
                        out.push(PackDeviceInfo {
                            name: vname,
                            family: vctx.family_name.clone(),
                            core_type: vctx.core_type.unwrap_or(CoreType::Armv7m),
                            clock_hz: vctx.clock_hz,
                            svd_member: vctx.svd_member.clone(),
                            memories: vctx.memories.clone(),
                            algorithms: vctx.algorithms.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

/// Extract a standard ARM CMSIS-Pack `.FLM` ELF binary into a `probe-rs` `RawFlashAlgorithm`.
pub fn extract_flm_algorithm(
    flm_name: &str,
    flm_bytes: &[u8],
    pdsc_spec: Option<&PackAlgorithmSpec>,
) -> Result<RawFlashAlgorithm, String> {
    let elf = object::File::parse(flm_bytes)
        .map_err(|e| format!("Invalid FLM ELF '{flm_name}': {e}"))?;

    // 1. Collect symbol addresses (clearing ARM Thumb bit 0)
    let mut syms: HashMap<String, u64> = HashMap::new();
    for sym in elf.symbols() {
        if sym.is_undefined() {
            continue;
        }
        if let Ok(name) = sym.name() {
            if !name.is_empty() {
                syms.insert(name.to_string(), sym.address());
            }
        }
    }

    let fn_offset = |name: &str| -> Option<u64> { syms.get(name).map(|&a| a & !1) };
    let pc_program_page = fn_offset("ProgramPage")
        .ok_or_else(|| format!("FLM '{flm_name}' missing required symbol `ProgramPage`"))?;
    let pc_erase_sector = fn_offset("EraseSector")
        .ok_or_else(|| format!("FLM '{flm_name}' missing required symbol `EraseSector`"))?;
    let pc_init = fn_offset("Init");
    let pc_uninit = fn_offset("UnInit");
    let pc_erase_all = fn_offset("EraseChip");
    let pc_verify = fn_offset("Verify");

    // 2. Collect code + data sections (`PrgCode`, `PrgData`, or generic SHF_ALLOC non-DevDscr)
    let mut alloc_secs: Vec<(u64, Vec<u8>, u64, bool, String)> = Vec::new();
    let mut dev_dscr_bytes: Option<Vec<u8>> = None;

    for sec in elf.sections() {
        let sname = sec.name().unwrap_or("").to_string();
        let sz = sec.size();
        if sz == 0 {
            continue;
        }
        let is_dev_dscr = sname == "DevDscr" || sname == "FlashDevice";
        if is_dev_dscr {
            if let Ok(d) = sec.data() {
                dev_dscr_bytes = Some(d.to_vec());
            }
            continue;
        }
        let is_alloc = match sec.flags() {
            object::SectionFlags::Elf { sh_flags } => (sh_flags & (object::elf::SHF_ALLOC as u64)) != 0,
            _ => false,
        };
        if !is_alloc {
            continue;
        }
        let addr = sec.address();
        let data = sec.data().unwrap_or(&[]).to_vec();
        let is_data = sname == "PrgData"
            || sname.contains("data")
            || sname.contains("bss")
            || matches!(
                sec.kind(),
                object::SectionKind::Data | object::SectionKind::UninitializedData
            );
        alloc_secs.push((addr, data, sz, is_data, sname));
    }

    if alloc_secs.is_empty() {
        return Err(format!("FLM '{flm_name}' contains no loadable code/data sections"));
    }
    alloc_secs.sort_by_key(|(addr, _, _, _, _)| *addr);
    let base_addr = alloc_secs[0].0;
    let end_addr = alloc_secs
        .iter()
        .map(|(a, _, sz, _, _)| a.saturating_add(*sz))
        .max()
        .unwrap_or(base_addr);
    let total_len = ((end_addr - base_addr) as usize).next_multiple_of(4);
    if total_len == 0 || total_len > 256 * 1024 {
        return Err(format!("FLM '{flm_name}' abnormal code+data size: {total_len} B"));
    }
    let mut instructions = vec![0u8; total_len];
    let mut data_section_offset = total_len as u64;
    let mut found_data_sec = false;

    for (addr, data, _sz, is_data, _sname) in &alloc_secs {
        let rel = (*addr - base_addr) as usize;
        if *is_data && !found_data_sec {
            data_section_offset = rel as u64;
            found_data_sec = true;
        }
        let copy_len = data.len().min(instructions.len().saturating_sub(rel));
        if copy_len > 0 {
            instructions[rel..rel + copy_len].copy_from_slice(&data[..copy_len]);
        }
    }

    // 3. Parse ARM CMSIS `FlashDevice` struct (DevDscr or symbol lookup)
    let flash_dev_blob: Vec<u8> = if let Some(b) = dev_dscr_bytes {
        b
    } else if let Some(&fd_addr) = syms.get("FlashDevice") {
        let mut found = None;
        for sec in elf.sections() {
            let sa = sec.address();
            let ss = sec.size();
            if fd_addr >= sa && fd_addr < sa.saturating_add(ss) {
                if let Ok(d) = sec.data() {
                    let off = (fd_addr - sa) as usize;
                    if off < d.len() {
                        found = Some(d[off..].to_vec());
                        break;
                    }
                }
            }
        }
        found.ok_or_else(|| format!("FLM '{flm_name}' missing FlashDevice descriptor data"))?
    } else {
        return Err(format!("FLM '{flm_name}' missing `FlashDevice` symbol & `DevDscr` section"));
    };

    if flash_dev_blob.len() < 168 {
        return Err(format!(
            "FLM '{flm_name}' FlashDevice struct too short ({} B)",
            flash_dev_blob.len()
        ));
    }

    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes(flash_dev_blob[off..off + 4].try_into().unwrap())
    };
    let dev_name = flash_dev_blob[2..130]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| flm_name.to_string());

    let flm_start = read_u32(132) as u64;
    let flm_size = read_u32(136) as u64;
    let page_size = read_u32(140).max(16);
    let erased_byte_value = flash_dev_blob[148];
    let to_prog = read_u32(152).max(100);
    let to_erase = read_u32(156).max(500);

    let mut sectors = Vec::new();
    let mut soff = 160usize;
    while soff + 8 <= flash_dev_blob.len() {
        let ssz = read_u32(soff) as u64;
        let sadr = read_u32(soff + 4) as u64;
        if ssz == 0xFFFF_FFFF && sadr == 0xFFFF_FFFF {
            break;
        }
        if ssz > 0 {
            sectors.push(SectorDescription {
                size: ssz,
                address: sadr,
            });
        }
        soff += 8;
        if sectors.len() >= 512 {
            break;
        }
    }
    if sectors.is_empty() {
        sectors.push(SectorDescription {
            size: (page_size as u64).max(4096),
            address: 0,
        });
    }
    if sectors[0].address != 0 {
        sectors.insert(
            0,
            SectorDescription {
                size: sectors[0].size,
                address: 0,
            },
        );
    }

    // Arbitrate PDSC <algorithm start size> vs FlashDevice (follow probe-rs target-gen convention:
    // PDSC defines target-level flash mapping when present; fall back to FlashDevice otherwise)
    let addr_start = pdsc_spec.and_then(|p| p.start).unwrap_or(flm_start);
    let addr_size = pdsc_spec
        .and_then(|p| p.size)
        .filter(|&s| s > 0)
        .unwrap_or(flm_size)
        .max(sectors[0].size);

    let stem = Path::new(flm_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(flm_name)
        .to_ascii_lowercase();

    Ok(RawFlashAlgorithm {
        name: stem,
        description: dev_name,
        default: pdsc_spec.map(|p| p.default).unwrap_or(true),
        instructions,
        load_address: None, // Position-independent ARM Thumb blob; probe-rs places in RAM + prepends BKPT header
        data_load_address: None,
        pc_init: pc_init.map(|a| a.saturating_sub(base_addr)),
        pc_uninit: pc_uninit.map(|a| a.saturating_sub(base_addr)),
        pc_program_page: pc_program_page.saturating_sub(base_addr),
        pc_erase_sector: pc_erase_sector.saturating_sub(base_addr),
        pc_erase_all: pc_erase_all.map(|a| a.saturating_sub(base_addr)),
        pc_verify: pc_verify.map(|a| a.saturating_sub(base_addr)),
        pc_read: None,
        data_section_offset,
        rtt_location: None,
        flash_properties: FlashProperties {
            address_range: addr_start..(addr_start.saturating_add(addr_size)),
            page_size,
            erased_byte_value,
            program_page_timeout: to_prog,
            erase_sector_timeout: to_erase,
            sectors,
        },
        cores: vec!["main".to_string()],
        stack_size: Some(DEFAULT_FLM_STACK_BYTES),
        stack_overflow_check: Some(true),
        transfer_encoding: None,
    })
}

fn find_zip_member_case_insensitive<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    wanted: &str,
) -> Option<String> {
    let norm = wanted.replace('\\', "/");
    for i in 0..archive.len() {
        if let Ok(f) = archive.by_index(i) {
            let name = f.name().replace('\\', "/");
            if name.eq_ignore_ascii_case(&norm) {
                return Some(f.name().to_string());
            }
        }
    }
    None
}

/// Parse a CMSIS-Pack `.pack` ZIP from bytes into `ParsedPack` (devices + `ChipFamily` + `RawFlashAlgorithm` + SVD bindings).
pub fn parse_pack_bytes(
    pack_bytes: &[u8],
    source_path: Option<PathBuf>,
) -> Result<ParsedPack, String> {
    if pack_bytes.len() > MAX_PACK_BYTES {
        return Err("CMSIS-Pack exceeds 128 MiB limit".into());
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(pack_bytes))
        .map_err(|e| format!("Invalid CMSIS-Pack zip: {e}"))?;

    // Locate root *.pdsc file
    let mut pdsc_name = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name();
        if name.to_ascii_lowercase().ends_with(".pdsc") {
            pdsc_name = Some(name.to_string());
            break;
        }
    }
    let pdsc_name = pdsc_name.ok_or("CMSIS-Pack is missing a .pdsc descriptor")?;
    let mut pdsc_xml = String::new();
    archive
        .by_name(&pdsc_name)
        .map_err(|e| e.to_string())?
        .read_to_string(&mut pdsc_xml)
        .map_err(|e| e.to_string())?;

    let doc = roxmltree::Document::parse(&pdsc_xml)
        .map_err(|e| format!("Invalid PDSC XML '{pdsc_name}': {e}"))?;
    let root = doc.root_element();
    let child_text = |tag: &str| -> String {
        root.children()
            .find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let vendor = child_text("vendor");
    let name = child_text("name");
    let version = root
        .children()
        .find(|n| n.has_tag_name("releases"))
        .and_then(|r| r.children().find(|n| n.has_tag_name("release")))
        .and_then(|n| n.attribute("version"))
        .unwrap_or("1.0.0")
        .to_string();

    let devices_node = root
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or("PDSC missing <devices> element")?;

    let mut devices = Vec::new();
    collect_devices_recursive(devices_node, &InheritedCtx::default(), &mut devices);

    // Group devices by family and extract each referenced .FLM
    let mut by_family: HashMap<String, Vec<PackDeviceInfo>> = HashMap::new();
    for dev in &devices {
        let fam_key = if dev.family.is_empty() {
            dev.name.clone()
        } else {
            dev.family.clone()
        };
        by_family.entry(fam_key).or_default().push(dev.clone());
    }

    let mut family_names: Vec<String> = by_family.keys().cloned().collect();
    family_names.sort();

    let mut chip_families = Vec::with_capacity(family_names.len());
    for fam_name in family_names {
        let fam_devs = by_family.remove(&fam_name).unwrap_or_default();
        let mut raw_algos: Vec<RawFlashAlgorithm> = Vec::new();
        let mut variants: Vec<Chip> = Vec::new();

        for dev in &fam_devs {
            let mut chip_algo_names = Vec::new();
            let mut memory_map: Vec<MemoryRegion> = Vec::new();
            let mut has_ram = false;
            let mut has_nvm = false;

            for algo_spec in &dev.algorithms {
                let Some(actual_member) =
                    find_zip_member_case_insensitive(&mut archive, &algo_spec.flm_member)
                else {
                    continue;
                };
                let mut flm_buf = Vec::new();
                archive
                    .by_name(&actual_member)
                    .map_err(|e| e.to_string())?
                    .read_to_end(&mut flm_buf)
                    .map_err(|e| e.to_string())?;
                let mut raw = extract_flm_algorithm(&actual_member, &flm_buf, Some(algo_spec))?;
                // Ensure unique algo name within family if multiple ranges reuse one FLM
                if !raw_algos.iter().any(|a| a.name == raw.name) {
                    raw_algos.push(raw.clone());
                } else if raw_algos
                    .iter()
                    .find(|a| a.name == raw.name)
                    .map(|a| a.flash_properties.address_range != raw.flash_properties.address_range)
                    .unwrap_or(false)
                {
                    raw.name = format!("{}_{:x}", raw.name, raw.flash_properties.address_range.start);
                    raw_algos.push(raw.clone());
                }
                chip_algo_names.push(raw.name.clone());

                // Ensure RAM region declared in <algorithm RAMstart RAMsize> is present & large enough
                if let (Some(rs), Some(rz)) = (algo_spec.ram_start, algo_spec.ram_size) {
                    if rz > 0 {
                        let range = rs..rs.saturating_add(rz);
                        if !memory_map.iter().any(|m| matches!(m, MemoryRegion::Ram(r) if r.range == range)) {
                            memory_map.push(MemoryRegion::Ram(RamRegion {
                                name: Some("ALGO_RAM".into()),
                                range,
                                cores: vec!["main".into()],
                                access: None,
                            }));
                            has_ram = true;
                        }
                    }
                }
            }

            // Add device memories from PDSC
            for mem in &dev.memories {
                let range = mem.start..mem.start.saturating_add(mem.size);
                if mem.is_ram {
                    if !memory_map
                        .iter()
                        .any(|m| matches!(m, MemoryRegion::Ram(r) if r.range == range))
                    {
                        memory_map.push(MemoryRegion::Ram(RamRegion {
                            name: Some(mem.id.clone()),
                            range,
                            cores: vec!["main".into()],
                            access: None,
                        }));
                        has_ram = true;
                    }
                } else {
                    memory_map.push(MemoryRegion::Nvm(NvmRegion {
                        name: Some(mem.id.clone()),
                        range,
                        cores: vec!["main".into()],
                        is_alias: false,
                        access: Some(MemoryAccess {
                            read: true,
                            write: false,
                            execute: true,
                            boot: mem.is_boot,
                        }),
                    }));
                    has_nvm = true;
                }
            }

            // Ensure every flash algorithm's address_range is covered by an NvmRegion in memory_map
            for algo_name in &chip_algo_names {
                if let Some(a) = raw_algos.iter().find(|x| &x.name == algo_name) {
                    let ar = &a.flash_properties.address_range;
                    let covered = memory_map.iter().any(|m| {
                        matches!(m, MemoryRegion::Nvm(n) if n.range.start <= ar.start && n.range.end >= ar.end)
                    });
                    if !covered {
                        memory_map.push(MemoryRegion::Nvm(NvmRegion {
                            name: Some(format!("FLASH_{}", a.name.to_ascii_uppercase())),
                            range: ar.clone(),
                            cores: vec!["main".into()],
                            is_alias: false,
                            access: Some(MemoryAccess {
                                read: true,
                                write: false,
                                execute: true,
                                boot: !has_nvm,
                            }),
                        }));
                        has_nvm = true;
                    }
                }
            }

            if !has_ram {
                memory_map.push(MemoryRegion::Ram(RamRegion {
                    name: Some("SRAM".into()),
                    range: 0x2000_0000..0x2000_8000,
                    cores: vec!["main".into()],
                    access: None,
                }));
            }

            variants.push(Chip {
                name: dev.name.clone(),
                part: None,
                svd: None,
                documentation: HashMap::new(),
                package_variants: Vec::new(),
                cores: vec![Core {
                    name: "main".into(),
                    core_type: dev.core_type,
                    core_access_options: CoreAccessOptions::Arm(ArmCoreAccessOptions::default()),
                }],
                memory_map,
                flash_algorithms: chip_algo_names,
                rtt_scan_ranges: None,
                jtag: None,
                default_binary_format: None,
            });
        }

        chip_families.push(ChipFamily {
            name: fam_name,
            manufacturer: None,
            chip_detection: Vec::new(),
            generated_from_pack: true,
            pack_file_release: Some(version.clone()),
            variants,
            flash_algorithms: raw_algos,
            source: TargetDescriptionSource::External,
        });
    }

    Ok(ParsedPack {
        vendor,
        name,
        version,
        source_path,
        devices,
        chip_families,
    })
}

pub fn parse_pack_file(path: &Path) -> Result<ParsedPack, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read CMSIS-Pack {}: {e}", path.display()))?;
    parse_pack_bytes(&bytes, Some(path.to_path_buf()))
}

/// Register all chip families from a `.pack` file into `probe-rs`'s live target registry and SVD index.
pub fn register_pack_file(path: &Path) -> Result<Vec<String>, String> {
    let parsed = parse_pack_file(path)?;
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut registered_chips = Vec::new();

    for fam in &parsed.chip_families {
        if !reg.registered_families.contains(&fam.name) {
            let yaml_raw = serde_yaml::to_string(fam)
                .map_err(|e| format!("Serialize ChipFamily '{}' failed: {e}", fam.name))?;
            // `probe-rs-target` serializes hex integers via custom `hex_u_int`/`hex_range` as strings,
            // which `serde_yaml` quotes (`'0x...'`). Unquoting restores native YAML integer literals.
            let hex_unquote = regex::Regex::new(r"'0x([0-9a-fA-F]+)'").unwrap();
            let yaml = hex_unquote.replace_all(&yaml_raw, "0x$1");
            probe_rs::config::add_target_from_yaml(yaml.as_bytes()).map_err(|e| {
                format!("probe-rs add_target_from_yaml '{}' failed: {e:?}", fam.name)
            })?;
            reg.registered_families.insert(fam.name.clone());
        }
        for v in &fam.variants {
            reg.registered_devices
                .insert(v.name.to_ascii_lowercase(), v.name.clone());
            registered_chips.push(v.name.clone());
        }
    }

    for dev in &parsed.devices {
        if let Some(ref svd) = dev.svd_member {
            reg.device_svd_index
                .insert(dev.name.to_ascii_lowercase(), (path.to_path_buf(), svd.clone()));
        }
    }
    reg.loaded_paths.insert(path.to_path_buf());
    Ok(registered_chips)
}

fn default_pack_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("packs"));
            if let Some(grand) = parent.parent() {
                dirs.push(grand.join("packs"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("packs"));
        if let Some(p) = cwd.parent() {
            dirs.push(p.join("packs"));
        }
    }
    if let Some(mp) = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("packs"))
    {
        dirs.push(mp);
    }
    dirs
}

/// Auto-discover and register default `.pack` files from `packs/` once per process.
pub fn ensure_default_packs_registered() {
    let should_scan = {
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if reg.scanned_defaults {
            false
        } else {
            reg.scanned_defaults = true;
            true
        }
    };
    if !should_scan {
        return;
    }
    for dir in default_pack_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let p = item.path();
            if p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|e| e.eq_ignore_ascii_case("pack"))
                    .unwrap_or(false)
            {
                let _ = register_pack_file(&p);
            }
        }
    }
}

/// Resolve a fuzzy target name (e.g. `"ing918xx"`, `"ing918"`, `"ING91800"`) to a registered probe-rs target name.
pub fn resolve_target_name(raw: &str) -> String {
    ensure_default_packs_registered();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    // Direct hit in probe-rs registry
    if probe_rs::config::get_target_by_name(trimmed).is_ok() {
        return trimmed.to_string();
    }
    // Common INGChips aliases (e.g. ing918xx -> ING91800, ing916xx -> ING91600, ing200xx -> ING2000)
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(exact) = reg.registered_devices.get(&lower) {
        return exact.clone();
    }
    let stripped = lower.trim_end_matches('x');
    if !stripped.is_empty() {
        if let Some((_, canonical)) = reg
            .registered_devices
            .iter()
            .find(|(k, _)| k.starts_with(stripped) || stripped.starts_with(k.as_str()))
        {
            return canonical.clone();
        }
    }
    trimmed.to_string()
}

/// Look up exact `(pack_path, svd_member)` from PDSC `<debug svd=...>` bindings.
pub fn lookup_svd_binding(device_query: &str) -> Option<(PathBuf, String)> {
    ensure_default_packs_registered();
    let q = device_query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let stripped = q.trim_end_matches('x');
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.device_svd_index
        .get(&q)
        .cloned()
        .or_else(|| {
            reg.device_svd_index
                .iter()
                .find(|(k, _)| k.starts_with(stripped) || k.contains(stripped) || stripped.contains(k.as_str()))
                .map(|(_, v)| v.clone())
        })
}

/// List all registered CMSIS-Pack devices, their `.FLM` readiness, and PDSC SVD bindings.
pub fn list_registered_targets() -> serde_json::Value {
    ensure_default_packs_registered();
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut devices: Vec<serde_json::Value> = reg
        .registered_devices
        .iter()
        .map(|(k, name)| {
            let svd = reg.device_svd_index.get(k);
            let probe_rs_ready = probe_rs::config::get_target_by_name(name).is_ok();
            serde_json::json!({
                "name": name,
                "native_flash_supported": probe_rs_ready,
                "svd_member": svd.map(|(_, m)| m.as_str()),
                "pack_file": svd.and_then(|(p, _)| p.file_name().and_then(|s| s.to_str())),
            })
        })
        .collect();
    devices.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let packs: Vec<String> = reg
        .loaded_paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    serde_json::json!({
        "targets": devices,
        "count": devices.len(),
        "loaded_packs": packs,
        "backend": "rust-native"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_rs::flashing::FlashAlgorithm;

    #[test]
    fn parses_ingchips_pack_and_assembles_all_4_flm_algorithms_in_probe_rs() {
        let pack_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("packs")
            .join("INGChips.INGCHIPS_DeviceFamilyPack.1.0.1.pack");
        assert!(pack_path.is_file(), "Missing built-in pack: {}", pack_path.display());

        let parsed = parse_pack_file(&pack_path).expect("parse INGChips pack");
        assert_eq!(parsed.vendor, "INGChips");
        assert_eq!(
            parsed.devices.len(),
            4,
            "Expected 4 INGChips devices, got {:?}",
            parsed.devices.iter().map(|d| &d.name).collect::<Vec<_>>()
        );

        // Verify all 4 devices have exact PDSC SVD bindings
        for dev in &parsed.devices {
            assert!(
                dev.svd_member
                    .as_deref()
                    .map(|s| s.to_ascii_lowercase().ends_with(".svd"))
                    .unwrap_or(false),
                "Device {} missing SVD binding",
                dev.name
            );
        }

        // Register into probe-rs registry and validate EVERY SINGLE ONE of the 4 chips + 4 FLMs
        // through `probe_rs::flashing::FlashAlgorithm::assemble_from_raw`!
        let chips = register_pack_file(&pack_path).expect("register INGChips pack into probe-rs");
        assert_eq!(chips.len(), 4);

        let mut assembled_count = 0usize;
        for chip_name in &chips {
            let target = probe_rs::config::get_target_by_name(chip_name)
                .unwrap_or_else(|e| panic!("Target '{chip_name}' not found in probe-rs registry: {e}"));
            assert!(
                !target.flash_algorithms.is_empty(),
                "Target '{chip_name}' has no flash algorithms"
            );
            let ram = target
                .memory_map
                .iter()
                .filter_map(MemoryRegion::as_ram_region)
                .max_by_key(|r| r.range.end.saturating_sub(r.range.start))
                .expect("Target must have a RAM region");

            for raw_algo in &target.flash_algorithms {
                let assembled = FlashAlgorithm::assemble_from_raw(raw_algo, ram, &target)
                    .unwrap_or_else(|e| {
                        panic!(
                            "FlashAlgorithm::assemble_from_raw failed for chip '{}' algo '{}': {e}",
                            chip_name, raw_algo.name
                        )
                    });
                assert!(
                    assembled.iter_sectors().next().is_some(),
                    "Assembled algo '{}' for '{}' yielded 0 sectors",
                    raw_algo.name,
                    chip_name
                );
                assert!(assembled.pc_program_page > 0);
                assert!(assembled.pc_erase_sector > 0);
                assembled_count += 1;
            }
        }
        assert_eq!(
            assembled_count, 4,
            "All 4 INGChips FLM algorithms must assemble cleanly in probe-rs"
        );

        // Verify fuzzy aliases (ing918xx -> ING91800, ing916xx -> ING91600) & PDSC SVD lookup
        assert_eq!(resolve_target_name("ing918xx"), "ING91800");
        assert_eq!(resolve_target_name("ing916xx"), "ING91600");
        let (_, svd_918) = lookup_svd_binding("ing918xx").expect("SVD binding for ing918xx");
        assert_eq!(svd_918, "SVD/ing918.svd");
    }
}
