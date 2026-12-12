pub use hil_debug_core::checksum::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumAlgo {
    None,
    Sum8,
    Xor8,
    Crc16Modbus,
    Crc16Ccitt,
    Crc32,
}

impl ChecksumAlgo {
    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Sum8 => "SUM8",
            Self::Xor8 => "XOR8",
            Self::Crc16Modbus => "CRC16-Modbus",
            Self::Crc16Ccitt => "CRC16-CCITT",
            Self::Crc32 => "CRC32",
        }
    }
}

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

pub fn append_checksum(data: &mut Vec<u8>, algo: ChecksumAlgo) {
    match algo {
        ChecksumAlgo::None => {}
        ChecksumAlgo::Sum8 => data.push(checksum8(data)),
        ChecksumAlgo::Xor8 => data.push(xor8(data)),
        ChecksumAlgo::Crc16Modbus => append_modbus_crc(data),
        ChecksumAlgo::Crc16Ccitt => {
            let c = crc16_ccitt(data);
            data.push((c >> 8) as u8);
            data.push((c & 0xFF) as u8);
        }
        ChecksumAlgo::Crc32 => {
            let c = crc32_ieee(data);
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
}

pub fn parse_hex_bytes(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input
        .replace("0x", "")
        .replace("0X", "")
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '-' && *c != ':')
        .collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned.len() % 2 != 0 {
        return Err("HEX 字符串长度必须为偶数".to_string());
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for i in (0..cleaned.len()).step_by(2) {
        let byte = u8::from_str_radix(&cleaned[i..i + 2], 16)
            .map_err(|_| format!("无效的十六进制字节: {}", &cleaned[i..i + 2]))?;
        out.push(byte);
    }
    Ok(out)
}

pub fn format_hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_and_hex_roundtrip() {
        let bytes = parse_hex_bytes("01 03 00 00 00 02").unwrap();
        assert_eq!(format_hex_bytes(&bytes), "01 03 00 00 00 02");
        let mut frame = bytes.clone();
        append_checksum(&mut frame, ChecksumAlgo::Crc16Modbus);
        assert!(validate_modbus_crc(&frame));
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }
}
