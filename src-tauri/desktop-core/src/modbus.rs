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

pub fn build_rtu_request(slave_id: u8, func: ModbusFunction, start_addr: u16, value_or_qty: u16) -> Vec<u8> {
    let mut frame = vec![
        slave_id,
        func as u8,
        (start_addr >> 8) as u8,
        (start_addr & 0xFF) as u8,
        (value_or_qty >> 8) as u8,
        (value_or_qty & 0xFF) as u8,
    ];
    append_modbus_crc(&mut frame);
    frame
}

pub fn build_ascii_request(slave_id: u8, func: ModbusFunction, start_addr: u16, value_or_qty: u16) -> String {
    let pdu = [
        slave_id,
        func as u8,
        (start_addr >> 8) as u8,
        (start_addr & 0xFF) as u8,
        (value_or_qty >> 8) as u8,
        (value_or_qty & 0xFF) as u8,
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

pub fn describe_rtu_frame(frame: &[u8]) -> String {
    if frame.len() < 4 {
        return "帧长度不足".to_string();
    }
    let crc_ok = validate_modbus_crc(frame);
    format!(
        "Slave=0x{:02X} FC=0x{:02X} Len={} CRC={} [{}]",
        frame[0],
        frame[1],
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
    }
}
