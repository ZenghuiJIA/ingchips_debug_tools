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
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // If separated by whitespace/delimiters and using 0x prefixes (e.g. "0x1 0x0A, 0xFF"),
    // parse token-by-token so short tokens like "0x1" don't merge across boundaries.
    if trimmed.contains("0x") || trimmed.contains("0X") {
        let mut out = Vec::new();
        for tok in trimmed.split(|c: char| c.is_whitespace() || matches!(c, ',' | '-' | ':' | ';'))
        {
            if tok.is_empty() {
                continue;
            }
            let hex_part = tok
                .strip_prefix("0x")
                .or_else(|| tok.strip_prefix("0X"))
                .unwrap_or(tok);
            if hex_part.is_empty() {
                return Err(format!("无效的十六进制令牌: {}", tok));
            }
            if !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("包含非十六进制字符: {}", tok));
            }
            if hex_part.len() <= 2 {
                let byte = u8::from_str_radix(hex_part, 16)
                    .map_err(|_| format!("无效的十六进制字节: {}", tok))?;
                out.push(byte);
            } else if hex_part.len() % 2 == 0 {
                let bytes = hex_part.as_bytes();
                for pair in bytes.chunks_exact(2) {
                    let s = std::str::from_utf8(pair).map_err(|_| "无效 UTF-8 字节".to_string())?;
                    let byte = u8::from_str_radix(s, 16)
                        .map_err(|_| format!("无效的十六进制字节: {}", s))?;
                    out.push(byte);
                }
            } else {
                return Err(format!("HEX 令牌长度必须为偶数: {}", tok));
            }
        }
        return Ok(out);
    }

    let mut hex_chars: Vec<u8> = Vec::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_whitespace() || matches!(ch, ',' | '-' | ':' | ';') {
            continue;
        }
        if !ch.is_ascii_hexdigit() {
            return Err(format!("无效的十六进制字符: '{}'", ch));
        }
        hex_chars.push(ch as u8);
    }
    if hex_chars.is_empty() {
        return Ok(Vec::new());
    }
    if hex_chars.len() % 2 != 0 {
        return Err("HEX 字符串长度必须为偶数".to_string());
    }
    let mut out = Vec::with_capacity(hex_chars.len() / 2);
    for pair in hex_chars.chunks_exact(2) {
        let s = std::str::from_utf8(pair).map_err(|_| "无效 HEX 字符".to_string())?;
        let byte = u8::from_str_radix(s, 16)
            .map_err(|_| format!("无效的十六进制字节: {}", s))?;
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

    #[test]
    fn parse_hex_bytes_never_panics_on_non_ascii_and_handles_0x_tokens() {
        // Previously "AA，，55" panicked mid-UTF-8 codepoint (aborted the app).
        assert!(parse_hex_bytes("AA，，55").is_err());
        assert!(parse_hex_bytes("中文HEX").is_err());
        assert_eq!(parse_hex_bytes("0x1 0x2, 0x0A 0xFF").unwrap(), vec![0x01, 0x02, 0x0A, 0xFF]);
        assert_eq!(parse_hex_bytes("0xAA55 0x0D0A").unwrap(), vec![0xAA, 0x55, 0x0D, 0x0A]);
    }
}
