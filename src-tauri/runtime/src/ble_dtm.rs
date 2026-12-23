//! Pure-Rust BLE 2-Wire DTM & HCI H4 LE RF Test encoder/decoder for `hil_serial(action="ble_dtm")`.
//!
//! Strictly follows Bluetooth Core Spec Vol 6 Part F (Direct Test Mode) & Vol 4 Part E (HCI LE Test):
//! - Never fabricates packet counts or substitutes serial chunk counts for controller responses.
//! - Rejects out-of-range 2-Wire DTM parameters (length > 63 or payload > 3) instead of silent truncation.

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct EncodedDtmCommand {
    pub mode: &'static str,
    pub cmd: &'static str,
    pub bytes: Vec<u8>,
    pub hex: String,
    pub frequency_mhz: Option<u16>,
    pub expected_opcode: Option<u16>,
}

pub fn format_hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_hex_string(raw: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit() || c.is_ascii_whitespace())
        .collect();
    for tok in cleaned.split_whitespace() {
        if tok.len() == 2 {
            if let Ok(b) = u8::from_str_radix(tok, 16) {
                out.push(b);
            }
        } else if tok.len() > 2 && tok.len() % 2 == 0 {
            for i in (0..tok.len()).step_by(2) {
                if let Ok(b) = u8::from_str_radix(&tok[i..i + 2], 16) {
                    out.push(b);
                }
            }
        }
    }
    out
}

pub fn encode_ble_dtm_command(args: &Value) -> Result<EncodedDtmCommand, String> {
    let mode_raw = args["dtm_mode"]
        .as_str()
        .or_else(|| args["mode"].as_str())
        .unwrap_or("two_wire")
        .trim()
        .to_ascii_lowercase();
    let mode: &'static str = match mode_raw.as_str() {
        "two_wire" | "2wire" | "dtm" | "2-wire" => "two_wire",
        "hci_h4" | "hci" | "h4" => "hci_h4",
        other => {
            return Err(format!(
                "Unsupported `dtm_mode` '{other}'. Expected 'two_wire' or 'hci_h4'."
            ));
        }
    };

    let cmd_raw = args["dtm_cmd"]
        .as_str()
        .or_else(|| args["command"].as_str())
        .ok_or("`dtm_cmd` required for ble_dtm ('reset' | 'rx_test' | 'tx_test' | 'test_end')")?
        .trim()
        .to_ascii_lowercase();
    let cmd: &'static str = match cmd_raw.as_str() {
        "reset" => "reset",
        "rx_test" | "rx" => "rx_test",
        "tx_test" | "tx" => "tx_test",
        "test_end" | "end" | "stop" => "test_end",
        other => {
            return Err(format!(
                "Unsupported `dtm_cmd` '{other}'. Expected 'reset', 'rx_test', 'tx_test', or 'test_end'."
            ));
        }
    };

    let channel = args["channel"].as_u64().unwrap_or(0);
    let length = args["length"].as_u64().unwrap_or(37);
    let payload = args["payload"].as_u64().unwrap_or(0);
    let phy = args["phy"].as_u64().unwrap_or(1);

    if matches!(cmd, "rx_test" | "tx_test") && channel > 39 {
        return Err(format!(
            "BLE RF channel {channel} out of range (valid: 0..=39, corresponding to 2402..=2480 MHz)"
        ));
    }

    let freq_mhz = if matches!(cmd, "rx_test" | "tx_test") {
        Some(2402 + (channel as u16) * 2)
    } else {
        None
    };

    if mode == "two_wire" {
        if phy != 1 {
            return Err(format!(
                "2-Wire DTM only supports 1M PHY (phy=1, got {phy}); switch `dtm_mode='hci_h4'` for 2M/Coded PHY."
            ));
        }
        let word: u16 = match cmd {
            "reset" => 0x0000,
            "test_end" => 0xC000,
            "rx_test" | "tx_test" => {
                if length > 63 {
                    return Err(format!(
                        "2-Wire DTM payload length {length} exceeds max 63 bytes; switch `dtm_mode='hci_h4'` for 0..=255 bytes."
                    ));
                }
                if payload > 3 {
                    return Err(format!(
                        "2-Wire DTM payload pattern {payload} out of range (0=PRBS9, 1=0x0F, 2=0x55, 3=PRBS15); switch `dtm_mode='hci_h4'` for extended patterns."
                    ));
                }
                let code: u16 = if cmd == "rx_test" { 1 } else { 2 };
                (code << 14) | ((channel as u16) << 8) | ((length as u16) << 2) | (payload as u16)
            }
            _ => unreachable!(),
        };
        let bytes = word.to_be_bytes().to_vec();
        let hex = format_hex_spaced(&bytes);
        return Ok(EncodedDtmCommand {
            mode,
            cmd,
            bytes,
            hex,
            frequency_mhz: freq_mhz,
            expected_opcode: None,
        });
    }

    // HCI H4 mode
    if matches!(cmd, "rx_test" | "tx_test") && !(1..=4).contains(&phy) {
        return Err(format!(
            "HCI LE PHY {phy} out of range (1=1M, 2=2M, 3=Coded S=8, 4=Coded S=2)"
        ));
    }
    if cmd == "tx_test" {
        if length > 255 {
            return Err(format!("HCI LE TX length {length} exceeds max 255 bytes"));
        }
        if payload > 7 {
            return Err(format!("HCI LE TX payload {payload} out of range (0..=7)"));
        }
    }

    let (bytes, expected_opcode) = match cmd {
        "reset" => (vec![0x01, 0x03, 0x0C, 0x00], Some(0x0C03)),
        "test_end" => (vec![0x01, 0x1F, 0x20, 0x00], Some(0x201F)),
        "rx_test" => {
            if phy == 1 {
                (vec![0x01, 0x1D, 0x20, 0x01, channel as u8], Some(0x201D))
            } else {
                // LE Receiver Test v2 (0x2033): RX_Channel, PHY, Modulation_Index (0=Standard)
                (
                    vec![0x01, 0x33, 0x20, 0x03, channel as u8, phy as u8, 0x00],
                    Some(0x2033),
                )
            }
        }
        "tx_test" => {
            if phy == 1 {
                (
                    vec![
                        0x01,
                        0x1E,
                        0x20,
                        0x03,
                        channel as u8,
                        length as u8,
                        payload as u8,
                    ],
                    Some(0x201E),
                )
            } else {
                // LE Transmitter Test v2 (0x2034): TX_Channel, Test_Data_Length, Packet_Payload, PHY
                (
                    vec![
                        0x01,
                        0x34,
                        0x20,
                        0x04,
                        channel as u8,
                        length as u8,
                        payload as u8,
                        phy as u8,
                    ],
                    Some(0x2034),
                )
            }
        }
        _ => unreachable!(),
    };
    let hex = format_hex_spaced(&bytes);
    Ok(EncodedDtmCommand {
        mode,
        cmd,
        bytes,
        hex,
        frequency_mhz: freq_mhz,
        expected_opcode,
    })
}

pub fn decode_ble_dtm_response(encoded: &EncodedDtmCommand, rx_bytes: &[u8]) -> Value {
    let rx_hex = format_hex_spaced(rx_bytes);
    if rx_bytes.is_empty() {
        return json!({
            "parsed": false,
            "ok": false,
            "reason": "no_response_bytes",
            "rx_hex": rx_hex
        });
    }

    if encoded.mode == "two_wire" {
        if rx_bytes.len() < 2 {
            return json!({
                "parsed": false,
                "ok": false,
                "reason": format!("truncated 2-Wire DTM reply ({} byte, expected 2)", rx_bytes.len()),
                "rx_hex": rx_hex
            });
        }
        // Take the final 2-byte event word if multiple words arrived
        let off = rx_bytes.len() - 2;
        let word = u16::from_be_bytes([rx_bytes[off], rx_bytes[off + 1]]);
        if (word & 0x8000) != 0 {
            let count = word & 0x7FFF;
            return json!({
                "parsed": true,
                "ok": true,
                "report_type": "packet_report",
                "raw_word": format!("0x{word:04X}"),
                "rx_packets": count,
                "rx_hex": rx_hex
            });
        } else {
            let err_bit = word & 0x0001;
            return json!({
                "parsed": true,
                "ok": err_bit == 0,
                "report_type": "status",
                "raw_word": format!("0x{word:04X}"),
                "status_code": err_bit,
                "rx_hex": rx_hex
            });
        }
    }

    // HCI H4: find Command Complete Event (0x04 0x0E <plen> <num_hci_cmd_pkts> <opcode_lo> <opcode_hi> <status> [ret...])
    for i in 0..rx_bytes.len() {
        if rx_bytes[i] == 0x04 && i + 7 <= rx_bytes.len() && rx_bytes[i + 1] == 0x0E {
            let plen = rx_bytes[i + 2] as usize;
            if i + 3 + plen <= rx_bytes.len() && plen >= 4 {
                let opcode = u16::from_le_bytes([rx_bytes[i + 4], rx_bytes[i + 5]]);
                if let Some(exp) = encoded.expected_opcode {
                    if opcode != exp {
                        continue;
                    }
                }
                let hci_status = rx_bytes[i + 6];
                let rx_packets = if opcode == 0x201F && plen >= 6 {
                    Some(u16::from_le_bytes([rx_bytes[i + 7], rx_bytes[i + 8]]))
                } else {
                    None
                };
                return json!({
                    "parsed": true,
                    "ok": hci_status == 0x00,
                    "report_type": "hci_command_complete",
                    "opcode": format!("0x{opcode:04X}"),
                    "hci_status": format!("0x{hci_status:02X}"),
                    "rx_packets": rx_packets,
                    "rx_hex": rx_hex
                });
            }
        }
    }

    json!({
        "parsed": false,
        "ok": false,
        "reason": "no matching HCI Command Complete event found",
        "rx_hex": rx_hex
    })
}

/// Pure-Rust `hil_ble` Compact MCP dispatcher:
/// - Offline protocol tools (`adv_decode`, `adv_build`, `hci_decode`, `param_calc`, `dtm_encode`) run directly in `hil-native` (<1ms, 0 extra deps).
/// - Live PC Bluetooth Central actions (`scan_start`, `scan_stop`, `devices`, `connect`, `disconnect`, `gatt_read`, `gatt_write`, `gatt_subscribe`)
///   forward cleanly over the authenticated Desktop Bridge to share the single OS adapter with GPUI UI.
pub fn dispatch_compact_ble(args: &Value) -> Result<Value, String> {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "dtm_encode" | "dtm" => {
            let enc = encode_ble_dtm_command(args)?;
            Ok(json!({
                "status": "ok",
                "dtm_mode": enc.mode,
                "dtm_cmd": enc.cmd,
                "frequency_mhz": enc.frequency_mhz,
                "tx_hex": enc.hex,
                "tx_bytes": enc.bytes.len(),
                "backend": "rust-native"
            }))
        }
        "adv_decode" => {
            let raw_hex = args["hex"]
                .as_str()
                .or_else(|| args["data"].as_str())
                .ok_or("`hex` required for adv_decode")?;
            let bytes = parse_hex_string(raw_hex);
            if bytes.is_empty() {
                return Err("No valid hex bytes found in `hex`".into());
            }
            let mut fields = Vec::new();
            let mut i = 0usize;
            while i < bytes.len() {
                let len = bytes[i] as usize;
                if len == 0 {
                    break;
                }
                if i + 1 + len > bytes.len() {
                    return Err(format!("Truncated AD structure at offset {i}"));
                }
                let ty = bytes[i + 1];
                let payload = &bytes[i + 2..i + 1 + len];
                let mut entry = json!({
                    "type": format!("0x{ty:02X}"),
                    "raw_hex": format_hex_spaced(payload)
                });
                match ty {
                    0x01 if !payload.is_empty() => {
                        entry["name"] = json!("Flags");
                        entry["flags"] = json!(format!("0x{:02X}", payload[0]));
                    }
                    0x02 | 0x03 => {
                        entry["name"] = json!("16-bit Service UUIDs");
                        let uuids: Vec<String> = payload
                            .chunks_exact(2)
                            .map(|c| format!("0x{:04X}", u16::from_le_bytes([c[0], c[1]])))
                            .collect();
                        entry["uuids"] = json!(uuids);
                    }
                    0x08 | 0x09 => {
                        entry["name"] = json!(if ty == 0x08 { "Short Local Name" } else { "Complete Local Name" });
                        entry["text"] = json!(String::from_utf8_lossy(payload));
                    }
                    0x0A if !payload.is_empty() => {
                        entry["name"] = json!("Tx Power Level");
                        entry["tx_power_dbm"] = json!(payload[0] as i8);
                    }
                    0xFF if payload.len() >= 2 => {
                        let cid = u16::from_le_bytes([payload[0], payload[1]]);
                        entry["name"] = json!("Manufacturer Specific Data");
                        entry["company_id"] = json!(format!("0x{cid:04X}"));
                        if cid == 0x004C && payload.len() >= 25 && payload[2] == 0x02 && payload[3] == 0x15 {
                            entry["ibeacon"] = json!({
                                "major": u16::from_be_bytes([payload[20], payload[21]]),
                                "minor": u16::from_be_bytes([payload[22], payload[23]]),
                                "tx_power_dbm": payload[24] as i8
                            });
                        }
                    }
                    _ => {
                        entry["name"] = json!("AD Field");
                    }
                }
                fields.push(entry);
                i += 1 + len;
            }
            Ok(json!({
                "status": "ok",
                "total_bytes": bytes.len(),
                "fields": fields,
                "backend": "rust-native"
            }))
        }
        "adv_build" => {
            let mut bytes = Vec::new();
            let push_tlv = |buf: &mut Vec<u8>, ty: u8, v: &[u8]| {
                if v.len() <= 254 {
                    buf.push((v.len() + 1) as u8);
                    buf.push(ty);
                    buf.extend_from_slice(v);
                }
            };
            if args["flags"].as_bool().unwrap_or(true) {
                push_tlv(&mut bytes, 0x01, &[0x06]);
            }
            if let Some(arr) = args["uuids"].as_array() {
                let mut u_bytes = Vec::new();
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let clean = s.trim().trim_start_matches("0x").trim_start_matches("0X");
                        if let Ok(u) = u16::from_str_radix(clean, 16) {
                            u_bytes.extend_from_slice(&u.to_le_bytes());
                        }
                    }
                }
                if !u_bytes.is_empty() {
                    push_tlv(&mut bytes, 0x03, &u_bytes);
                }
            }
            if let Some(nm) = args["local_name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                push_tlv(&mut bytes, 0x09, nm.as_bytes());
            }
            if let Some(cid_str) = args["company_id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let clean = cid_str.trim_start_matches("0x").trim_start_matches("0X");
                if let Ok(cid) = u16::from_str_radix(clean, 16) {
                    let mut mfg = cid.to_le_bytes().to_vec();
                    if let Some(mp) = args["mfg_hex"].as_str() {
                        mfg.extend_from_slice(&parse_hex_string(mp));
                    }
                    push_tlv(&mut bytes, 0xFF, &mfg);
                }
            }
            let max_bytes = if args["extended"].as_bool().unwrap_or(false) { 255 } else { 31 };
            let hex = format_hex_spaced(&bytes);
            let c_array = format!(
                "static const uint8_t adv_data[{}] = {{ {} }};",
                bytes.len(),
                bytes.iter().map(|b| format!("0x{b:02X}")).collect::<Vec<_>>().join(", ")
            );
            Ok(json!({
                "status": "ok",
                "length": bytes.len(),
                "max_bytes": max_bytes,
                "overflow": bytes.len() > max_bytes,
                "hex": hex,
                "c_array": c_array,
                "backend": "rust-native"
            }))
        }
        "hci_decode" => {
            let raw_hex = args["hex"]
                .as_str()
                .or_else(|| args["data"].as_str())
                .ok_or("`hex` required for hci_decode")?;
            let bytes = parse_hex_string(raw_hex);
            if bytes.is_empty() {
                return Err("No valid hex bytes found in `hex`".into());
            }
            let summary = match bytes[0] {
                0x01 if bytes.len() >= 4 => json!({
                    "layer": "HCI CMD",
                    "opcode": format!("0x{:04X}", u16::from_le_bytes([bytes[1], bytes[2]])),
                    "param_len": bytes[3]
                }),
                0x04 if bytes.len() >= 3 => {
                    let evt = bytes[1];
                    let mut obj = json!({ "layer": "HCI EVT", "event_code": format!("0x{evt:02X}") });
                    if evt == 0x05 && bytes.len() >= 7 {
                        obj["event"] = json!("Disconnection Complete");
                        obj["reason"] = json!(format!("0x{:02X}", bytes[6]));
                    } else if evt == 0x0E && bytes.len() >= 7 {
                        let op = u16::from_le_bytes([bytes[4], bytes[5]]);
                        obj["event"] = json!("Command Complete");
                        obj["opcode"] = json!(format!("0x{op:04X}"));
                        obj["hci_status"] = json!(format!("0x{:02X}", bytes[6]));
                        if op == 0x201F && bytes.len() >= 9 {
                            obj["rx_packets"] = json!(u16::from_le_bytes([bytes[7], bytes[8]]));
                        }
                    } else if evt == 0x3E && bytes.len() >= 4 {
                        obj["event"] = json!("LE Meta Event");
                        obj["subevent"] = json!(format!("0x{:02X}", bytes[3]));
                    }
                    obj
                }
                0x02 if bytes.len() >= 5 => json!({
                    "layer": "HCI ACL",
                    "handle": format!("0x{:03X}", u16::from_le_bytes([bytes[1], bytes[2]]) & 0x0FFF),
                    "len": u16::from_le_bytes([bytes[3], bytes[4]])
                }),
                _ => json!({ "layer": "RAW", "len": bytes.len() }),
            };
            Ok(json!({ "status": "ok", "decoded": summary, "backend": "rust-native" }))
        }
        "param_calc" => {
            let ci_ms = args["conn_interval_ms"].as_f64().unwrap_or(15.0);
            let lat = args["slave_latency"].as_u64().unwrap_or(0);
            let timeout_ms = args["supervision_timeout_ms"].as_u64().unwrap_or(4000);
            let mtu = args["att_mtu"].as_u64().unwrap_or(247).clamp(23, 517);
            let dle = args["dle_payload"].as_u64().unwrap_or(251).clamp(27, 251);
            let pkts = args["packets_per_ci"].as_u64().unwrap_or(4).clamp(1, 12);
            let min_to = (1.0 + lat as f64) * ci_ms * 2.0;
            let spec_valid = (7.5..=4000.0).contains(&ci_ms)
                && lat <= 499
                && (100..=32000).contains(&timeout_ms)
                && (timeout_ms as f64) > min_to;
            let app_bytes = mtu.saturating_sub(3);
            let pkts_per_att = ((app_bytes + 4 + dle - 1) / dle).max(1);
            let eff_per_pkt = app_bytes / pkts_per_att;
            let bytes_per_sec = (pkts as f64 * eff_per_pkt as f64) / (ci_ms.max(7.5) / 1000.0);
            Ok(json!({
                "status": "ok",
                "spec_valid": spec_valid,
                "min_supervision_timeout_ms": min_to,
                "max_throughput_kbps": (bytes_per_sec * 8.0) / 1000.0,
                "max_throughput_kbs": bytes_per_sec / 1024.0,
                "backend": "rust-native"
            }))
        }
        "scan_start" | "scan_stop" | "devices" | "connect" | "disconnect" | "gatt_read"
        | "gatt_write" | "gatt_subscribe" => {
            let bridge_action = format!("ble_{action}");
            let mut norm = args.as_object().cloned().unwrap_or_default();
            norm.remove("action");
            match crate::ui_bridge::call(&bridge_action, &Value::Object(norm))? {
                Some(resp) => Ok(resp),
                None => Err(
                    "PC Bluetooth Central requires running AI-HIL Debugger desktop app (Desktop Bridge not active)."
                        .into(),
                ),
            }
        }
        other => Err(format!("Unknown hil_ble action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_two_wire_dtm_with_strict_bounds() {
        let tx = encode_ble_dtm_command(&json!({
            "dtm_mode": "two_wire",
            "dtm_cmd": "tx_test",
            "channel": 19,
            "length": 37,
            "payload": 0
        }))
        .unwrap();
        assert_eq!(tx.bytes, vec![0x93, 0x94]); // (2<<14)|(19<<8)|(37<<2)|0 = 0x9394
        assert_eq!(tx.frequency_mhz, Some(2440));

        // Out-of-bounds length > 63 MUST be rejected in 2-Wire DTM
        assert!(encode_ble_dtm_command(&json!({
            "dtm_mode": "two_wire",
            "dtm_cmd": "tx_test",
            "channel": 0,
            "length": 64,
            "payload": 0
        }))
        .is_err());

        // Packet report decode (bit15=1, count=1234 -> 0x84D2)
        let end = encode_ble_dtm_command(&json!({"dtm_mode": "two_wire", "dtm_cmd": "test_end"})).unwrap();
        assert_eq!(end.bytes, vec![0xC0, 0x00]);
        let dec = decode_ble_dtm_response(&end, &[0x84, 0xD2]);
        assert_eq!(dec["ok"], true);
        assert_eq!(dec["rx_packets"], 1234);
    }

    #[test]
    fn encodes_and_decodes_hci_h4_le_test_v1_v2_and_test_end() {
        let tx2m = encode_ble_dtm_command(&json!({
            "dtm_mode": "hci_h4",
            "dtm_cmd": "tx_test",
            "channel": 20,
            "length": 255,
            "payload": 2,
            "phy": 2
        }))
        .unwrap();
        assert_eq!(tx2m.bytes, vec![0x01, 0x34, 0x20, 0x04, 20, 255, 2, 2]);
        assert_eq!(tx2m.expected_opcode, Some(0x2034));

        let end = encode_ble_dtm_command(&json!({"dtm_mode": "hci_h4", "dtm_cmd": "test_end"})).unwrap();
        assert_eq!(end.bytes, vec![0x01, 0x1F, 0x20, 0x00]);
        let dec = decode_ble_dtm_response(
            &end,
            &[0x04, 0x0E, 0x06, 0x01, 0x1F, 0x20, 0x00, 0x34, 0x01],
        );
        assert_eq!(dec["ok"], true);
        assert_eq!(dec["rx_packets"], 0x0134);
    }
}
