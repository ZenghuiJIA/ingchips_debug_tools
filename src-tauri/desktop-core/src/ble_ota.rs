//! Pure-Rust BLE Wireless Firmware Update (INGChips FOTA & Generic GATT OTA) engine.
//!
//! Zero external runtime dependencies; reuses `BleCentralService` over PC native Bluetooth.

use crate::ble_central::BleCentralService;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const INGCHIPS_FOTA_SERVICE_UUID: &str = "3345c2f0-6f36-45c5-8541-92f56728d5f3";
pub const INGCHIPS_FOTA_VERSION_UUID: &str = "3345c2f1-6f36-45c5-8541-92f56728d5f3";
pub const INGCHIPS_FOTA_CTRL_UUID: &str = "3345c2f2-6f36-45c5-8541-92f56728d5f3";
pub const INGCHIPS_FOTA_DATA_UUID: &str = "3345c2f3-6f36-45c5-8541-92f56728d5f3";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BleOtaProfile {
    IngChipsFota,
    GenericGatt,
}

impl BleOtaProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::IngChipsFota => "INGChips 标准 FOTA",
            Self::GenericGatt => "通用 GATT 分块 OTA",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BleOtaConfig {
    pub profile: BleOtaProfile,
    pub service_uuid: String,
    pub ctrl_uuid: String,
    pub data_uuid: String,
    pub chunk_size: usize,
    pub with_response: bool,
    pub pacing_ms: u64,
    pub entry_addr: u32,
}

impl Default for BleOtaConfig {
    fn default() -> Self {
        Self {
            profile: BleOtaProfile::IngChipsFota,
            service_uuid: INGCHIPS_FOTA_SERVICE_UUID.into(),
            ctrl_uuid: INGCHIPS_FOTA_CTRL_UUID.into(),
            data_uuid: INGCHIPS_FOTA_DATA_UUID.into(),
            chunk_size: 180,
            with_response: false,
            pacing_ms: 10,
            entry_addr: 0x0202_8000,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BleOtaProgress {
    pub running: bool,
    pub done: bool,
    pub failed: bool,
    pub cancelled: bool,
    pub sent_bytes: usize,
    pub total_bytes: usize,
    pub sent_chunks: usize,
    pub total_chunks: usize,
    pub speed_kbs: f64,
    pub crc16: u16,
    pub status_text: String,
}

/// Standard CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF) used by INGChips FOTA page verification.
pub fn crc16_ccitt_false(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// INGChips FOTA control frame builders:
/// - `0x01`: Start / Unlock FOTA session
/// - `0x02`: Prepare Flash Page (`[0x02, addr_le(4B), len_le(2B), crc16_le(2B)]`)
/// - `0x04`: Commit & Reboot (`[0x04, entry_addr_le(4B), total_len_le(4B), crc16_le(2B)]`)
pub fn build_ingchips_fota_start() -> Vec<u8> {
    vec![0x01]
}

pub fn build_ingchips_fota_page_meta(page_addr: u32, page_bytes: &[u8]) -> Vec<u8> {
    let crc = crc16_ccitt_false(page_bytes);
    let mut out = Vec::with_capacity(9);
    out.push(0x02);
    out.extend_from_slice(&page_addr.to_le_bytes());
    out.extend_from_slice(&(page_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

pub fn build_ingchips_fota_commit(entry_addr: u32, firmware: &[u8]) -> Vec<u8> {
    let crc = crc16_ccitt_false(firmware);
    let mut out = Vec::with_capacity(11);
    out.push(0x04);
    out.extend_from_slice(&entry_addr.to_le_bytes());
    out.extend_from_slice(&(firmware.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

pub fn split_firmware_chunks(firmware: &[u8], chunk_size: usize) -> Vec<Vec<u8>> {
    let sz = chunk_size.clamp(20, 244);
    firmware.chunks(sz).map(|c| c.to_vec()).collect()
}

/// Spawn a non-blocking pure-Rust OTA transfer thread over the active `BleCentralService` connection.
pub fn spawn_ble_ota_transfer(
    ble_central: Arc<BleCentralService>,
    firmware: Vec<u8>,
    cfg: BleOtaConfig,
    progress: Arc<Mutex<BleOtaProgress>>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    if firmware.is_empty() {
        return Err("固件文件为空，无法启动无线升级".into());
    }
    let snap = ble_central.snapshot();
    if snap.connected_device_id.is_none() {
        return Err("请先在「蓝牙 Central」标签页连接目标 BLE 设备".into());
    }
    let total_bytes = firmware.len();
    let crc16 = crc16_ccitt_false(&firmware);
    let chunks = split_firmware_chunks(&firmware, cfg.chunk_size);
    let total_chunks = chunks.len();

    if let Ok(mut p) = progress.lock() {
        *p = BleOtaProgress {
            running: true,
            done: false,
            failed: false,
            cancelled: false,
            sent_bytes: 0,
            total_bytes,
            sent_chunks: 0,
            total_chunks,
            speed_kbs: 0.0,
            crc16,
            status_text: format!(
                "启动 {} ({} B, {} 分块, CRC16=0x{:04X})...",
                cfg.profile.label(),
                total_bytes,
                total_chunks,
                crc16
            ),
        };
    }
    cancel.store(false, Ordering::Release);

    std::thread::Builder::new()
        .name("ble-ota-tx".into())
        .spawn(move || {
            let started = Instant::now();
            // 1. Optional INGChips FOTA start control packet
            if cfg.profile == BleOtaProfile::IngChipsFota && !cfg.ctrl_uuid.trim().is_empty() {
                if let Err(e) = ble_central.write_characteristic(
                    &cfg.service_uuid,
                    &cfg.ctrl_uuid,
                    build_ingchips_fota_start(),
                    true,
                ) {
                    if let Ok(mut p) = progress.lock() {
                        p.running = false;
                        p.failed = true;
                        p.status_text = format!("发送 FOTA Start 失败: {e}");
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(60));
            }

            // 2. Stream data chunks (emitting 4KB page metadata for INGChips FOTA)
            let mut sent_bytes = 0usize;
            let mut next_page_offset = 0usize;
            const PAGE_SIZE: usize = 4096;

            for (idx, chunk) in chunks.iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    if let Ok(mut p) = progress.lock() {
                        p.running = false;
                        p.cancelled = true;
                        p.status_text = format!("用户已取消升级 (已发 {sent_bytes}/{total_bytes} B)");
                    }
                    return;
                }
                if cfg.profile == BleOtaProfile::IngChipsFota
                    && !cfg.ctrl_uuid.trim().is_empty()
                    && sent_bytes >= next_page_offset
                {
                    let end = (next_page_offset + PAGE_SIZE).min(total_bytes);
                    let meta = build_ingchips_fota_page_meta(
                        cfg.entry_addr.wrapping_add(next_page_offset as u32),
                        &firmware[next_page_offset..end],
                    );
                    if let Err(e) = ble_central.write_characteristic(
                        &cfg.service_uuid,
                        &cfg.ctrl_uuid,
                        meta,
                        true,
                    ) {
                        if let Ok(mut p) = progress.lock() {
                            p.running = false;
                            p.failed = true;
                            p.status_text = format!("写入页校验头失败: {e}");
                        }
                        return;
                    }
                    next_page_offset = end;
                    std::thread::sleep(Duration::from_millis(20));
                }

                if let Err(e) = ble_central.write_characteristic(
                    &cfg.service_uuid,
                    &cfg.data_uuid,
                    chunk.clone(),
                    cfg.with_response,
                ) {
                    if let Ok(mut p) = progress.lock() {
                        p.running = false;
                        p.failed = true;
                        p.status_text = format!("第 {}/{total_chunks} 块写入失败: {e}", idx + 1);
                    }
                    return;
                }

                sent_bytes += chunk.len();
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let speed_kbs = (sent_bytes as f64 / 1024.0) / elapsed;
                if let Ok(mut p) = progress.lock() {
                    p.sent_bytes = sent_bytes;
                    p.sent_chunks = idx + 1;
                    p.speed_kbs = speed_kbs;
                    p.status_text = format!(
                        "传输中 {}/{} 块 ({:.1}%) · {:.2} KB/s",
                        idx + 1,
                        total_chunks,
                        (sent_bytes as f64 / total_bytes as f64) * 100.0,
                        speed_kbs
                    );
                }
                if cfg.pacing_ms > 0 {
                    std::thread::sleep(Duration::from_millis(cfg.pacing_ms));
                }
            }

            // 3. Final commit / reboot command for INGChips FOTA
            if cfg.profile == BleOtaProfile::IngChipsFota && !cfg.ctrl_uuid.trim().is_empty() {
                let commit = build_ingchips_fota_commit(cfg.entry_addr, &firmware);
                if let Err(e) = ble_central.write_characteristic(
                    &cfg.service_uuid,
                    &cfg.ctrl_uuid,
                    commit,
                    true,
                ) {
                    if let Ok(mut p) = progress.lock() {
                        p.running = false;
                        p.failed = true;
                        p.status_text = format!("发送 FOTA Commit 失败: {e}");
                    }
                    return;
                }
            }

            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let speed_kbs = (total_bytes as f64 / 1024.0) / elapsed;
            if let Ok(mut p) = progress.lock() {
                p.running = false;
                p.done = true;
                p.sent_bytes = total_bytes;
                p.sent_chunks = total_chunks;
                p.speed_kbs = speed_kbs;
                p.status_text = format!(
                    "升级数据发送完成 ({total_bytes} B, CRC16=0x{crc16:04X}, 均速 {speed_kbs:.2} KB/s) — 请通过串口或重新扫描验证新固件启动"
                );
            }
        })
        .map_err(|e| format!("无法启动 OTA 传输线程: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_ccitt_and_fota_frames_are_exact() {
        // Standard test vector: CRC-16/CCITT-FALSE("123456789") == 0x29B1
        assert_eq!(crc16_ccitt_false(b"123456789"), 0x29B1);

        let fw = vec![0xA5u8; 500];
        let chunks = split_firmware_chunks(&fw, 180);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 180);
        assert_eq!(chunks[2].len(), 140);

        let meta = build_ingchips_fota_page_meta(0x0202_8000, &fw);
        assert_eq!(meta.len(), 9);
        assert_eq!(meta[0], 0x02);
        let commit = build_ingchips_fota_commit(0x0202_8000, &fw);
        assert_eq!(commit.len(), 11);
        assert_eq!(commit[0], 0x04);
    }
}
