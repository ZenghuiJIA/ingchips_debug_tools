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
