use crate::checksum::{append_modbus_crc, format_hex_bytes, validate_modbus_crc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModbusFunction {
    ReadCoils = 0x01,
    ReadDiscreteInputs = 0x02,
    ReadHoldingRegisters = 0x03,
    ReadInputRegisters = 0x04,
    WriteSingleCoil = 0x05,
    WriteSingleRegister = 0x06,
}

impl ModbusFunction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::ReadCoils => "0x01 Read Coils",
            Self::ReadDiscreteInputs => "0x02 Read Discrete Inputs",
            Self::ReadHoldingRegisters => "0x03 Read Holding Registers",
            Self::ReadInputRegisters => "0x04 Read Input Registers",
            Self::WriteSingleCoil => "0x05 Write Single Coil",
            Self::WriteSingleRegister => "0x06 Write Single Register",
        }
    }
}

fn encode_pdu_value(func: ModbusFunction, value_or_qty: u16) -> u16 {
    match func {
        // Per Modbus spec, FC 0x05 requires 0xFF00 for ON and 0x0000 for OFF.
        ModbusFunction::WriteSingleCoil => {
            if value_or_qty != 0 {
                0xFF00
            } else {
                0x0000
            }
        }
        _ => value_or_qty,
    }
}

pub fn validate_request_params(
    slave_id: u8,
    func: ModbusFunction,
    value_or_qty: u16,
) -> Result<(), String> {
    if slave_id > 247 {
        return Err(format!("Modbus 从站地址必须在 0..=247 之间 (当前 {})", slave_id));
    }
    match func {
        ModbusFunction::ReadCoils | ModbusFunction::ReadDiscreteInputs => {
            if !(1..=2000).contains(&value_or_qty) {
                return Err(format!("线圈读取数量必须在 1..=2000 之间 (当前 {})", value_or_qty));
            }
        }
        ModbusFunction::ReadHoldingRegisters | ModbusFunction::ReadInputRegisters => {
            if !(1..=125).contains(&value_or_qty) {
                return Err(format!("寄存器读取数量必须在 1..=125 之间 (当前 {})", value_or_qty));
            }
        }
        ModbusFunction::WriteSingleCoil | ModbusFunction::WriteSingleRegister => {}
    }
    Ok(())
}

pub fn build_rtu_request(slave_id: u8, func: ModbusFunction, start_addr: u16, value_or_qty: u16) -> Vec<u8> {
    let encoded_val = encode_pdu_value(func, value_or_qty);
    let mut frame = vec![
        slave_id,
        func as u8,
        (start_addr >> 8) as u8,
        (start_addr & 0xFF) as u8,
        (encoded_val >> 8) as u8,
        (encoded_val & 0xFF) as u8,
    ];
    append_modbus_crc(&mut frame);
    frame
}

pub fn build_ascii_request(slave_id: u8, func: ModbusFunction, start_addr: u16, value_or_qty: u16) -> String {
    let encoded_val = encode_pdu_value(func, value_or_qty);
    let pdu = [
        slave_id,
        func as u8,
        (start_addr >> 8) as u8,
        (start_addr & 0xFF) as u8,
        (encoded_val >> 8) as u8,
        (encoded_val & 0xFF) as u8,
    ];
    let sum: u8 = pdu.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    let lrc = (!sum).wrapping_add(1);
    let mut out = String::from(":");
    for b in pdu {
        out.push_str(&format!("{:02X}", b));
    }
    out.push_str(&format!("{:02X}\r\n", lrc));
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModbusRtuResponse {
    pub slave_id: u8,
    pub function_code: u8,
    pub crc_valid: bool,
    pub exception_code: Option<u8>,
    pub exception_label: Option<&'static str>,
    pub registers_u16: Vec<u16>,
    pub coils: Vec<bool>,
}

pub fn modbus_exception_name(code: u8) -> &'static str {
    match code {
        0x01 => "Illegal Function (非法功能码)",
        0x02 => "Illegal Data Address (非法数据地址)",
        0x03 => "Illegal Data Value (非法数据值)",
        0x04 => "Server Device Failure (从站设备故障)",
        0x05 => "Acknowledge (已确认/处理中)",
        0x06 => "Server Device Busy (从站忙)",
        0x0A => "Gateway Path Unavailable",
        0x0B => "Gateway Target Failed to Respond",
        _ => "Unknown Exception",
    }
}

pub fn parse_rtu_response(frame: &[u8]) -> Result<ModbusRtuResponse, String> {
    if frame.len() < 5 {
        return Err("RTU 响应帧长度不足 (<5B)".into());
    }
    let slave_id = frame[0];
    let fc = frame[1];
    if (fc & 0x80) != 0 {
        let crc_valid = validate_modbus_crc(&frame[..5]);
        let code = frame[2];
        return Ok(ModbusRtuResponse {
            slave_id,
            function_code: fc & 0x7F,
            crc_valid,
            exception_code: Some(code),
            exception_label: Some(modbus_exception_name(code)),
            registers_u16: Vec::new(),
            coils: Vec::new(),
        });
    }
    let mut registers_u16 = Vec::new();
    let mut coils = Vec::new();
    let expected_len = match fc {
        0x01 | 0x02 => {
            let byte_count = frame[2] as usize;
            let need = 3 + byte_count + 2;
            if frame.len() < need {
                return Err(format!("RTU FC=0x{:02X} 响应帧被截断（需要 {} B，实际 {} B）", fc, need, frame.len()));
            }
            for &b in &frame[3..3 + byte_count] {
                for bit in 0..8 {
                    coils.push(((b >> bit) & 1) != 0);
                }
            }
            need
        }
        0x03 | 0x04 => {
            let byte_count = frame[2] as usize;
            if byte_count % 2 != 0 {
                return Err(format!("RTU FC=0x{:02X} 字节数 {} 不是偶数", fc, byte_count));
            }
            let need = 3 + byte_count + 2;
            if frame.len() < need {
                return Err(format!("RTU FC=0x{:02X} 响应帧被截断（需要 {} B，实际 {} B）", fc, need, frame.len()));
            }
            for pair in frame[3..3 + byte_count].chunks_exact(2) {
                registers_u16.push(u16::from_be_bytes([pair[0], pair[1]]));
            }
            need
        }
        0x05 | 0x06 | 0x0F | 0x10 => {
            if frame.len() < 8 {
                return Err(format!("RTU FC=0x{:02X} 响应帧长度不足（需要 8 B，实际 {} B）", fc, frame.len()));
            }
            registers_u16.push(u16::from_be_bytes([frame[4], frame[5]]));
            8
        }
        _ => frame.len(),
    };
    let crc_valid = validate_modbus_crc(&frame[..expected_len]);
    Ok(ModbusRtuResponse {
        slave_id,
        function_code: fc,
        crc_valid,
        exception_code: None,
        exception_label: None,
        registers_u16,
        coils,
    })
}

pub fn describe_rtu_frame(frame: &[u8]) -> String {
    if frame.len() < 4 {
        return "帧长度不足".to_string();
    }
    let crc_ok = validate_modbus_crc(frame);
    let fc = frame[1];
    if (fc & 0x80) != 0 && frame.len() >= 5 {
        return format!(
            "Slave=0x{:02X} EXCEPTION FC=0x{:02X} Code=0x{:02X} ({}) CRC={} [{}]",
            frame[0],
            fc & 0x7F,
            frame[2],
            modbus_exception_name(frame[2]),
            if crc_ok { "OK" } else { "ERR" },
            format_hex_bytes(frame)
        );
    }
    format!(
        "Slave=0x{:02X} FC=0x{:02X} Len={} CRC={} [{}]",
        frame[0],
        fc,
        frame.len(),
        if crc_ok { "OK" } else { "ERR" },
        format_hex_bytes(frame)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_rtu_and_ascii_requests() {
        let rtu = build_rtu_request(1, ModbusFunction::ReadHoldingRegisters, 0x0000, 2);
        assert_eq!(rtu, vec![0x01, 0x03, 0x00, 0x00, 0x00, 0x02, 0xC4, 0x0B]);
        assert!(validate_modbus_crc(&rtu));
        let ascii = build_ascii_request(1, ModbusFunction::ReadHoldingRegisters, 0x0000, 2);
        assert!(ascii.starts_with(":010300000002"));
        assert!(ascii.ends_with("\r\n"));

        // FC 0x05 WriteSingleCoil must encode ON as 0xFF00 and OFF as 0x0000
        let coil_on = build_rtu_request(1, ModbusFunction::WriteSingleCoil, 0x0010, 1);
        assert_eq!(&coil_on[4..6], &[0xFF, 0x00]);
        let coil_off = build_rtu_request(1, ModbusFunction::WriteSingleCoil, 0x0010, 0);
        assert_eq!(&coil_off[4..6], &[0x00, 0x00]);
        assert!(validate_modbus_crc(&coil_on));
    }

    #[test]
    fn parses_rtu_register_and_exception_responses() {
        let mut resp = vec![0x01, 0x03, 0x04, 0x01, 0x2C, 0xFF, 0xFE];
        append_modbus_crc(&mut resp);
        let parsed = parse_rtu_response(&resp).unwrap();
        assert!(parsed.crc_valid);
        assert_eq!(parsed.registers_u16, vec![300, 0xFFFE]);

        let mut exc = vec![0x01, 0x83, 0x02];
        append_modbus_crc(&mut exc);
        let parsed_exc = parse_rtu_response(&exc).unwrap();
        assert!(parsed_exc.crc_valid);
        assert_eq!(parsed_exc.exception_code, Some(0x02));
        assert!(describe_rtu_frame(&exc).contains("EXCEPTION"));
    }
}
