//! Pure-Rust PCAP Importer & BLE Link-Layer (Air Packet) / HCI H4 Dissector.
//!
//! Supports Wireshark `.pcap` files (LE/BE, µs/ns) across:
//! - LinkType 201 (`DLT_BLUETOOTH_HCI_H4_WITH_PHDR`)
//! - LinkType 187 (`DLT_BLUETOOTH_HCI_H4`)
//! - LinkType 251 (`DLT_BLUETOOTH_LE_LL`)
//! - LinkType 256 (`DLT_BLUETOOTH_LE_LL_WITH_PHDR` — nRF Sniffer / Ubertooth air captures)

use crate::ble_protocol::{decode_ad_structures, decode_hci_h4_packet, format_hex_spaced, DecodedHciPacket};

pub const DLT_BLUETOOTH_HCI_H4: u32 = 187;
pub const DLT_BLUETOOTH_HCI_H4_WITH_PHDR: u32 = 201;
pub const DLT_BLUETOOTH_LE_LL: u32 = 251;
pub const DLT_BLUETOOTH_LE_LL_WITH_PHDR: u32 = 256;

#[derive(Debug, Clone)]
pub struct PcapDecodedFrame {
    pub timestamp_us: u64,
    pub direction_rx: bool,
    pub hci_bytes: Vec<u8>,
    pub decoded: DecodedHciPacket,
}

#[derive(Debug, Clone)]
pub struct ParsedPcapFile {
    pub link_type: u32,
    pub link_name: &'static str,
    pub frames: Vec<PcapDecodedFrame>,
}

pub fn parse_pcap_bytes(data: &[u8]) -> Result<ParsedPcapFile, String> {
    if data.len() < 24 {
        return Err("PCAP 文件过短（不足 24 字节全局头）".into());
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let (little_endian, is_nanos) = match magic {
        0xA1B2_C3D4 => (true, false),
        0xA1B2_3C4D => (true, true),
        0xD4C3_B2A1 => (false, false),
        0x4D3C_B2A1 => (false, true),
        other => {
            return Err(format!(
                "不支持的 PCAP 魔数 0x{other:08X}（仅支持标准 Libpcap .pcap 文件）"
            ));
        }
    };
    let read_u32 = |slice: &[u8]| -> u32 {
        if little_endian {
            u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
        } else {
            u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
        }
    };

    let link_type = read_u32(&data[20..24]);
    let link_name = match link_type {
        DLT_BLUETOOTH_HCI_H4_WITH_PHDR => "Bluetooth HCI H4 + PHDR (201)",
        DLT_BLUETOOTH_HCI_H4 => "Bluetooth HCI H4 (187)",
        DLT_BLUETOOTH_LE_LL => "Bluetooth LE Link-Layer (251)",
        DLT_BLUETOOTH_LE_LL_WITH_PHDR => "Bluetooth LE LL + RF PHDR (256)",
        _ => "Other LinkType",
    };

    let mut frames = Vec::new();
    let mut off = 24usize;
    const MAX_FRAMES: usize = 20_000;

    while off + 16 <= data.len() && frames.len() < MAX_FRAMES {
        let ts_sec = read_u32(&data[off..off + 4]) as u64;
        let ts_sub = read_u32(&data[off + 4..off + 8]) as u64;
        let incl_len = read_u32(&data[off + 8..off + 12]) as usize;
        off += 16;
        if off + incl_len > data.len() {
            break;
        }
        let pkt = &data[off..off + incl_len];
        off += incl_len;
        let ts_us = ts_sec * 1_000_000 + if is_nanos { ts_sub / 1000 } else { ts_sub };

        let (dir_rx, hci_bytes, decoded) = match link_type {
            DLT_BLUETOOTH_HCI_H4_WITH_PHDR if pkt.len() >= 4 => {
                let dir = u32::from_be_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]) != 0;
                let body = pkt[4..].to_vec();
                let dec = decode_hci_h4_packet(&body);
                (dir, body, dec)
            }
            DLT_BLUETOOTH_HCI_H4 => {
                let dir = pkt.first().copied() == Some(0x04);
                let body = pkt.to_vec();
                let dec = decode_hci_h4_packet(&body);
                (dir, body, dec)
            }
            DLT_BLUETOOTH_LE_LL => {
                let dec = decode_ble_ll_air_packet(pkt, None, None);
                (true, pkt.to_vec(), dec)
            }
            DLT_BLUETOOTH_LE_LL_WITH_PHDR if pkt.len() >= 10 => {
                // DLT 256 RF header (10B): rf_channel(1B), signal_power(i8), noise_power(i8), ...
                let ch = pkt[0];
                let rssi = pkt[1] as i8;
                let ll = &pkt[10..];
                let dec = decode_ble_ll_air_packet(ll, Some(ch), Some(rssi));
                (true, ll.to_vec(), dec)
            }
            _ => {
                let dec = DecodedHciPacket {
                    layer: format!("DLT {link_type}"),
                    title: format!("Frame ({} B)", pkt.len()),
                    detail: format_hex_spaced(&pkt[..pkt.len().min(16)]),
                    is_error: false,
                };
                (true, pkt.to_vec(), dec)
            }
        };

        frames.push(PcapDecodedFrame {
            timestamp_us: ts_us,
            direction_rx: dir_rx,
            hci_bytes,
            decoded,
        });
    }

    Ok(ParsedPcapFile {
        link_type,
        link_name,
        frames,
    })
}

/// Dissect raw BLE Link-Layer air packet (`AccessAddress(4B) + PDU Header(2B) + Payload + CRC(3B)`).
pub fn decode_ble_ll_air_packet(
    ll: &[u8],
    rf_ch: Option<u8>,
    rssi_dbm: Option<i8>,
) -> DecodedHciPacket {
    if ll.len() < 6 {
        return DecodedHciPacket {
            layer: "BLE LL".into(),
            title: "Short LL Frame".into(),
            detail: format_hex_spaced(ll),
            is_error: true,
        };
    }
    let aa = u32::from_le_bytes([ll[0], ll[1], ll[2], ll[3]]);
    let hdr0 = ll[4];
    let plen = ll[5] as usize;
    let rf_tag = match (rf_ch, rssi_dbm) {
        (Some(c), Some(r)) => format!("CH{c} {r}dBm | "),
        (Some(c), None) => format!("CH{c} | "),
        _ => String::new(),
    };

    // Standard Advertising Access Address = 0x8E89BED6
    if aa == 0x8E89_BED6 {
        let pdu_type = hdr0 & 0x0F;
        let pdu_name = match pdu_type {
            0x00 => "ADV_IND",
            0x01 => "ADV_DIRECT_IND",
            0x02 => "ADV_NONCONN_IND",
            0x03 => "SCAN_REQ",
            0x04 => "SCAN_RSP",
            0x05 => "CONNECT_IND",
            0x06 => "ADV_SCAN_IND",
            0x07 => "ADV_EXT_IND",
            _ => "ADV_PDU",
        };
        let payload = &ll[6..ll.len().min(6 + plen)];
        let detail = if payload.len() >= 6 {
            let addr = format!(
                "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                payload[5], payload[4], payload[3], payload[2], payload[1], payload[0]
            );
            let ad_part = if matches!(pdu_type, 0x00 | 0x02 | 0x04 | 0x06) && payload.len() > 6 {
                decode_ad_structures(&payload[6..])
                    .ok()
                    .map(|fs| {
                        fs.into_iter()
                            .map(|f| format!("{}: {}", f.type_name, f.summary))
                            .collect::<Vec<_>>()
                            .join(" ; ")
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!("{rf_tag}AdvA={addr} ({plen}B){}", if ad_part.is_empty() { String::new() } else { format!(" | {ad_part}") })
        } else {
            format!("{rf_tag}Len={plen}B")
        };
        return DecodedHciPacket {
            layer: "BLE ADV".into(),
            title: pdu_name.into(),
            detail,
            is_error: false,
        };
    }

    // Data channel PDU
    let llid = hdr0 & 0x03;
    let llid_name = match llid {
        1 => "LL Data Cont/Empty",
        2 => "LL Data Start (L2CAP)",
        3 => "LL Control PDU",
        _ => "LL Data",
    };
    DecodedHciPacket {
        layer: "BLE LL".into(),
        title: format!("{llid_name} (AA=0x{aa:08X})"),
        detail: format!("{rf_tag}Len={plen}B"),
        is_error: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hci_h4_and_ble_ll_adv_pcap_files() {
        // 1. Build a DLT 201 PCAP containing LE Test End Command Complete
        let mut pcap = Vec::new();
        pcap.extend_from_slice(&0xA1B2_C3D4u32.to_le_bytes());
        pcap.extend_from_slice(&2u16.to_le_bytes());
        pcap.extend_from_slice(&4u16.to_le_bytes());
        pcap.extend_from_slice(&0i32.to_le_bytes());
        pcap.extend_from_slice(&0u32.to_le_bytes());
        pcap.extend_from_slice(&65535u32.to_le_bytes());
        pcap.extend_from_slice(&DLT_BLUETOOTH_HCI_H4_WITH_PHDR.to_le_bytes());

        let h4 = [0x04u8, 0x0E, 0x06, 0x01, 0x1F, 0x20, 0x00, 0x34, 0x01];
        let incl = (4 + h4.len()) as u32;
        pcap.extend_from_slice(&100u32.to_le_bytes());
        pcap.extend_from_slice(&500u32.to_le_bytes());
        pcap.extend_from_slice(&incl.to_le_bytes());
        pcap.extend_from_slice(&incl.to_le_bytes());
        pcap.extend_from_slice(&1u32.to_be_bytes()); // RX
        pcap.extend_from_slice(&h4);

        let parsed = parse_pcap_bytes(&pcap).unwrap();
        assert_eq!(parsed.frames.len(), 1);
        assert!(parsed.frames[0].decoded.detail.contains("RX Packets=308"));

        // 2. Decode BLE LL ADV_IND air packet directly
        let mut ll = Vec::new();
        ll.extend_from_slice(&0x8E89_BED6u32.to_le_bytes());
        ll.push(0x00); // ADV_IND
        ll.push(6 + 9); // AdvA(6) + AD(9)
        ll.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]); // MAC
        ll.extend_from_slice(&[0x02, 0x01, 0x06, 0x05, 0x09, b'I', b'N', b'G', b'!']);
        ll.extend_from_slice(&[0x00, 0x00, 0x00]); // CRC
        let adv = decode_ble_ll_air_packet(&ll, Some(37), Some(-52));
        assert_eq!(adv.title, "ADV_IND");
        assert!(adv.detail.contains("CH37 -52dBm"));
        assert!(adv.detail.contains("ING!"));
    }
}
