//! Pure-Rust, zero-overhead BLE protocol toolkit:
//! - Bluetooth SIG Company ID & GATT UUID lookup tables
//! - Advertising (AD) structure decoder (including Apple iBeacon) & builder with C array generator
//! - Lightweight HCI H4 / L2CAP / ATT / SMP packet dissector + Chinese error code lookup
//! - BLE Connection Parameter Core Spec validator & airtime/throughput calculator

use serde::{Deserialize, Serialize};

// ============================================================================
// 1. Bluetooth SIG Company ID & Standard GATT UUID Lookup Tables
// ============================================================================

pub fn lookup_company_name(company_id: u16) -> Option<&'static str> {
    match company_id {
        0x0001 => Some("Nokia"),
        0x0002 => Some("Intel"),
        0x0006 => Some("Microsoft"),
        0x000A => Some("Qualcomm / CSR"),
        0x000D => Some("Texas Instruments"),
        0x000F => Some("Broadcom"),
        0x004C => Some("Apple Inc."),
        0x0059 => Some("Nordic Semiconductor"),
        0x005D => Some("Realtek Semiconductor"),
        0x0075 => Some("Samsung Electronics"),
        0x0087 => Some("Garmin"),
        0x00D2 => Some("Dialog / Renesas"),
        0x00E0 => Some("Google"),
        0x0131 => Some("Cypress / Infineon"),
        0x0157 => Some("Anhui Huami / Zepp"),
        0x0171 => Some("Amazon"),
        0x027D => Some("Huawei"),
        0x02E5 => Some("Espressif Systems"),
        0x02FF => Some("Silicon Labs"),
        0x038F => Some("Xiaomi"),
        0x06AC => Some("INGChips Technology"),
        0x079A => Some("OPPO"),
        0x0822 => Some("Shenzhen Goodix"),
        0x08A9 => Some("Telink Semiconductor"),
        _ => None,
    }
}

pub fn lookup_gatt_uuid_name(uuid_str: &str) -> Option<&'static str> {
    let norm = uuid_str.trim().to_ascii_lowercase();
    // Standard 128-bit vendor UUIDs
    match norm.as_str() {
        "6e400001-b5a3-f393-e0a9-e50e24dcca9e" => return Some("Nordic UART Service (NUS)"),
        "6e400002-b5a3-f393-e0a9-e50e24dcca9e" => return Some("NUS RX Characteristic (Write)"),
        "6e400003-b5a3-f393-e0a9-e50e24dcca9e" => return Some("NUS TX Characteristic (Notify)"),
        "3345c2f0-6f36-45c5-8541-92f56728d5f3" => return Some("INGChips FOTA Service"),
        "3345c2f1-6f36-45c5-8541-92f56728d5f3" => return Some("INGChips FOTA Version"),
        "3345c2f2-6f36-45c5-8541-92f56728d5f3" => return Some("INGChips FOTA Control"),
        "3345c2f3-6f36-45c5-8541-92f56728d5f3" => return Some("INGChips FOTA Data"),
        _ => {}
    }
    // Extract 16-bit SIG UUID if in Bluetooth Base UUID format `0000xxxx-0000-1000-8000-00805f9b34fb` or `xxxx` / `0xxxxx`
    let short_hex = if norm.ends_with("-0000-1000-8000-00805f9b34fb") && norm.starts_with("0000") {
        &norm[4..8]
    } else {
        norm.strip_prefix("0x").unwrap_or(&norm)
    };
    let code = u16::from_str_radix(short_hex, 16).ok()?;
    match code {
        // Services
        0x1800 => Some("Generic Access (GAP)"),
        0x1801 => Some("Generic Attribute (GATT)"),
        0x1802 => Some("Immediate Alert"),
        0x1803 => Some("Link Loss"),
        0x1804 => Some("Tx Power"),
        0x1805 => Some("Current Time"),
        0x1808 => Some("Glucose"),
        0x1809 => Some("Health Thermometer"),
        0x180A => Some("Device Information"),
        0x180D => Some("Heart Rate"),
        0x180F => Some("Battery Service"),
        0x1810 => Some("Blood Pressure"),
        0x1812 => Some("Human Interface Device (HID)"),
        0x181A => Some("Environmental Sensing"),
        0x181C => Some("User Data"),
        0xFE59 => Some("Nordic DFU Service"),
        0xFFE0 => Some("Serial Transparent Service (FFE0)"),
        0xFFF0 => Some("Custom Transparent Service (FFF0)"),
        // Characteristics
        0x2A00 => Some("Device Name"),
        0x2A01 => Some("Appearance"),
        0x2A04 => Some("Peripheral Preferred Connection Params"),
        0x2A05 => Some("Service Changed"),
        0x2A19 => Some("Battery Level"),
        0x2A23 => Some("System ID"),
        0x2A24 => Some("Model Number String"),
        0x2A25 => Some("Serial Number String"),
        0x2A26 => Some("Firmware Revision String"),
        0x2A27 => Some("Hardware Revision String"),
        0x2A28 => Some("Software Revision String"),
        0x2A29 => Some("Manufacturer Name String"),
        0x2A37 => Some("Heart Rate Measurement"),
        0x2A38 => Some("Body Sensor Location"),
        0x2A6E => Some("Temperature"),
        0x2A6F => Some("Humidity"),
        0xFFE1 => Some("Serial TX/RX Characteristic (FFE1)"),
        // Descriptors
        0x2900 => Some("Characteristic Extended Properties"),
        0x2901 => Some("Characteristic User Description"),
        0x2902 => Some("Client Characteristic Configuration (CCCD)"),
        0x2903 => Some("Server Characteristic Configuration"),
        0x2904 => Some("Characteristic Presentation Format"),
        _ => None,
    }
}

pub fn format_short_uuid(uuid_str: &str) -> String {
    let norm = uuid_str.trim().to_ascii_lowercase();
    if norm.len() == 36
        && norm.starts_with("0000")
        && norm.ends_with("-0000-1000-8000-00805f9b34fb")
    {
        return format!("0x{}", &norm[4..8].to_ascii_uppercase());
    }
    uuid_str.to_ascii_uppercase()
}

pub fn parse_hex_bytes_flexible(raw: &str) -> Result<Vec<u8>, String> {
    let mut cleaned = String::with_capacity(raw.len());
    for token in raw.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';') {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("非法十六进制片段 `{t}`"));
        }
        if hex.len() == 1 {
            cleaned.push('0');
        }
        cleaned.push_str(hex);
    }
    if cleaned.len() % 2 != 0 {
        return Err("十六进制字节数必须为偶数个字符".into());
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for i in (0..cleaned.len()).step_by(2) {
        let b = u8::from_str_radix(&cleaned[i..i + 2], 16)
            .map_err(|e| format!("解析十六进制字节失败: {e}"))?;
        out.push(b);
    }
    Ok(out)
}

pub fn format_hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================================
// 2. BLE Error Code Dictionaries (HCI / ATT / SMP)
// ============================================================================

pub fn hci_error_reason(code: u8) -> (&'static str, &'static str) {
    match code {
        0x00 => ("Success", "操作成功"),
        0x01 => ("Unknown HCI Command", "控制器不支持该 HCI 指令 Opcode"),
        0x02 => ("Unknown Connection Identifier", "连接句柄无效或已断开"),
        0x05 => ("Authentication Failure", "配对/加密认证失败（检查 LTK/Pin/Bond 信息）"),
        0x06 => ("PIN or Key Missing", "本端或对端缺少绑定密钥，请清除绑定重新配对"),
        0x07 => ("Memory Capacity Exceeded", "控制器缓存或最大连接数已满"),
        0x08 => ("Connection Timeout", "连接监控超时（检查射频距离、晶振频偏或 Supervision Timeout）"),
        0x09 => ("Connection Limit Exceeded", "超出最大同时连接数限制"),
        0x0C => ("Command Disallowed", "当前状态禁止该命令（如广播中重复配置广播参数）"),
        0x11 => ("Unsupported Feature or Parameter", "对端或控制器不支持该特性/参数（如 2M PHY/DLE）"),
        0x12 => ("Invalid HCI Command Parameters", "HCI 参数越界或长度非法"),
        0x13 => ("Remote User Terminated Connection", "对端用户主动断开连接"),
        0x14 => ("Remote Terminated (Low Resources)", "对端因内存/资源不足断开"),
        0x15 => ("Remote Terminated (Power Off)", "对端关机断开"),
        0x16 => ("Connection Terminated By Local Host", "本端主机主动断开"),
        0x1A => ("Unsupported Remote Feature", "对端不支持所请求的 LL 特性"),
        0x22 => ("LMP/LL Response Timeout", "链路层控制流程响应超时（常见于中断关太久或主循环卡死）"),
        0x28 => ("Instant Passed", "连接更新/信道图更新的 Instant 已过期（时序调度延迟）"),
        0x2A => ("Different Transaction Collision", "两端同时发起冲突的 LL 控制事务"),
        0x3B => ("Unacceptable Connection Parameters", "对端拒绝所请求的连接间隔/Latency 参数"),
        0x3C => ("Advertising Timeout", "定向或限时广播超时停止"),
        0x3D => ("Connection Terminated due to MIC Failure", "加密包 MIC 校验失败（密钥不同步或强干扰）"),
        0x3E => ("Connection Failed to be Established", "建连失败（扫描到广播但未收到首包同步，检查 32kHz SCA/频偏）"),
        0x42 => ("Unknown Advertising Identifier", "未知扩展广播句柄"),
        _ => ("Vendor/Other HCI Error", "请查阅 Bluetooth Core Spec Vol 1 Part F Error Codes"),
    }
}

pub fn att_error_reason(code: u8) -> (&'static str, &'static str) {
    match code {
        0x01 => ("Invalid Handle", "属性句柄不存在"),
        0x02 => ("Read Not Permitted", "该特征禁止读取（无 READ 权限）"),
        0x03 => ("Write Not Permitted", "该特征禁止写入（无 WRITE 权限）"),
        0x05 => ("Insufficient Authentication", "需要先完成配对认证"),
        0x06 => ("Request Not Supported", "服务端不支持该 ATT 请求"),
        0x07 => ("Invalid Offset", "长读/长写偏移量越界"),
        0x08 => ("Insufficient Authorization", "应用层授权未通过"),
        0x0A => ("Attribute Not Found", "指定句柄范围内未找到属性（服务发现结束标志）"),
        0x0D => ("Invalid Attribute Value Length", "写入长度与特征要求不匹配"),
        0x0F => ("Insufficient Encryption", "当前链路未加密，需先触发配对加密"),
        0x11 => ("Insufficient Resources", "服务端资源不足"),
        0x80..=0x9F => ("Application Error", "厂商应用层自定义 ATT 错误码"),
        _ => ("ATT Protocol Error", "请查阅 Core Spec Vol 3 Part F Table 3.4"),
    }
}

pub fn smp_error_reason(code: u8) -> (&'static str, &'static str) {
    match code {
        0x01 => ("Passkey Entry Failed", "配对码输入错误或取消"),
        0x02 => ("OOB Not Available", "带外数据不可用"),
        0x03 => ("Authentication Requirements", "双方 IO 能力/MITM 认证要求不匹配"),
        0x04 => ("Confirm Value Failed", "配对确认值校验失败"),
        0x05 => ("Pairing Not Supported", "对端不支持配对"),
        0x06 => ("Encryption Key Size", "加密密钥长度低于最小要求"),
        0x07 => ("Command Not Supported", "不支持的 SMP 命令"),
        0x08 => ("Unspecified Reason", "未指明配对失败原因"),
        0x09 => ("Repeated Attempts", "短时间内重复配对触发冷却保护"),
        0x0B => ("DHKey Check Failed", "LE Secure Connections DHKey 校验失败"),
        0x0C => ("Numeric Comparison Failed", "数值比对未确认"),
        _ => ("SMP Pairing Error", "请查阅 Core Spec Vol 3 Part H Table 3.7"),
    }
}

// ============================================================================
// 3. Advertising (AD) Structure Decoder & Builder (+ C Array Export)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecodedAdField {
    pub ad_type: u8,
    pub type_name: String,
    pub raw_hex: String,
    pub summary: String,
}

pub fn ad_type_name(ad_type: u8) -> &'static str {
    match ad_type {
        0x01 => "Flags",
        0x02 => "Incomplete 16-bit Service UUIDs",
        0x03 => "Complete 16-bit Service UUIDs",
        0x04 => "Incomplete 32-bit Service UUIDs",
        0x05 => "Complete 32-bit Service UUIDs",
        0x06 => "Incomplete 128-bit Service UUIDs",
        0x07 => "Complete 128-bit Service UUIDs",
        0x08 => "Shortened Local Name",
        0x09 => "Complete Local Name",
        0x0A => "Tx Power Level",
        0x12 => "Peripheral Connection Interval Range",
        0x16 => "Service Data (16-bit UUID)",
        0x19 => "Appearance",
        0x20 => "Service Data (32-bit UUID)",
        0x21 => "Service Data (128-bit UUID)",
        0x24 => "URI",
        0xFF => "Manufacturer Specific Data",
        _ => "Other AD Type",
    }
}

pub fn decode_ad_structures(raw: &[u8]) -> Result<Vec<DecodedAdField>, String> {
    let mut fields = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let len = raw[i] as usize;
        if len == 0 {
            break; // Standard zero-padding terminator in 31-byte legacy adv
        }
        if i + 1 + len > raw.len() {
            return Err(format!(
                "AD 结构在偏移 {i} 处截断：声明长度 {len} B，但仅剩 {} B",
                raw.len() - i - 1
            ));
        }
        let ad_type = raw[i + 1];
        let payload = &raw[i + 2..i + 1 + len];
        let summary = decode_ad_payload(ad_type, payload);
        fields.push(DecodedAdField {
            ad_type,
            type_name: ad_type_name(ad_type).to_string(),
            raw_hex: format_hex_spaced(payload),
            summary,
        });
        i += 1 + len;
    }
    Ok(fields)
}

fn decode_ad_payload(ad_type: u8, data: &[u8]) -> String {
    match ad_type {
        0x01 if !data.is_empty() => {
            let f = data[0];
            let mut bits = Vec::new();
            if f & 0x01 != 0 {
                bits.push("LE Limited Disc");
            }
            if f & 0x02 != 0 {
                bits.push("LE General Disc");
            }
            if f & 0x04 != 0 {
                bits.push("BR/EDR Not Supported");
            }
            if f & 0x08 != 0 {
                bits.push("Simul LE+BR Controller");
            }
            if f & 0x10 != 0 {
                bits.push("Simul LE+BR Host");
            }
            format!("0x{f:02X} ({})", bits.join(" | "))
        }
        0x02 | 0x03 => {
            let uuids: Vec<String> = data
                .chunks_exact(2)
                .map(|c| {
                    let u = u16::from_le_bytes([c[0], c[1]]);
                    let hex = format!("0x{u:04X}");
                    if let Some(nm) = lookup_gatt_uuid_name(&hex) {
                        format!("{hex} ({nm})")
                    } else {
                        hex
                    }
                })
                .collect();
            uuids.join(", ")
        }
        0x06 | 0x07 => {
            let uuids: Vec<String> = data
                .chunks_exact(16)
                .map(|c| {
                    // BLE AD 128-bit UUIDs are transmitted little-endian
                    let mut be = [0u8; 16];
                    for (k, &b) in c.iter().enumerate() {
                        be[15 - k] = b;
                    }
                    let u = format!(
                        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                        be[0], be[1], be[2], be[3], be[4], be[5], be[6], be[7],
                        be[8], be[9], be[10], be[11], be[12], be[13], be[14], be[15]
                    );
                    if let Some(nm) = lookup_gatt_uuid_name(&u) {
                        format!("{u} ({nm})")
                    } else {
                        u
                    }
                })
                .collect();
            uuids.join(", ")
        }
        0x08 | 0x09 => format!("\"{}\"", String::from_utf8_lossy(data)),
        0x0A if !data.is_empty() => format!("{} dBm", data[0] as i8),
        0x12 if data.len() >= 4 => {
            let min_ms = u16::from_le_bytes([data[0], data[1]]) as f32 * 1.25;
            let max_ms = u16::from_le_bytes([data[2], data[3]]) as f32 * 1.25;
            format!("{min_ms:.2} ms ~ {max_ms:.2} ms")
        }
        0x16 if data.len() >= 2 => {
            let u = u16::from_le_bytes([data[0], data[1]]);
            let nm = lookup_gatt_uuid_name(&format!("0x{u:04X}")).unwrap_or("Service");
            format!("UUID 0x{u:04X} ({nm}) | Data: {}", format_hex_spaced(&data[2..]))
        }
        0x19 if data.len() >= 2 => {
            let ap = u16::from_le_bytes([data[0], data[1]]);
            format!("0x{ap:04X} (Category {})", ap >> 6)
        }
        0xFF if data.len() >= 2 => {
            let cid = u16::from_le_bytes([data[0], data[1]]);
            let vendor = lookup_company_name(cid).unwrap_or("Unknown Vendor");
            let body = &data[2..];
            // Apple iBeacon detection: Company 0x004C, Type 0x02, Length 0x15, 16B UUID, 2B Major, 2B Minor, 1B TxPower
            if cid == 0x004C && body.len() >= 23 && body[0] == 0x02 && body[1] == 0x15 {
                let u = &body[2..18];
                let uuid = format!(
                    "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
                    u[0], u[1], u[2], u[3], u[4], u[5], u[6], u[7],
                    u[8], u[9], u[10], u[11], u[12], u[13], u[14], u[15]
                );
                let major = u16::from_be_bytes([body[18], body[19]]);
                let minor = u16::from_be_bytes([body[20], body[21]]);
                let tx_pwr = body[22] as i8;
                return format!(
                    "Apple iBeacon | UUID={uuid} Major={major} Minor={minor} TxPwr={tx_pwr}dBm"
                );
            }
            format!("0x{cid:04X} ({vendor}) | {}", format_hex_spaced(body))
        }
        _ => format_hex_spaced(data),
    }
}

#[derive(Debug, Clone)]
pub struct AdBuildInput {
    pub flags: Option<u8>,
    pub local_name: String,
    pub short_name: bool,
    pub uuid16_list: Vec<u16>,
    pub tx_power_dbm: Option<i8>,
    pub mfg_company_id: Option<u16>,
    pub mfg_payload: Vec<u8>,
    pub extended_mode: bool,
}

#[derive(Debug, Clone)]
pub struct AdBuildOutput {
    pub bytes: Vec<u8>,
    pub hex: String,
    pub c_array: String,
    pub max_bytes: usize,
    pub overflow: bool,
}

pub fn build_ad_payload(inp: &AdBuildInput) -> AdBuildOutput {
    let mut bytes = Vec::new();
    let push_tlv = |buf: &mut Vec<u8>, ad_type: u8, val: &[u8]| {
        if val.len() <= 254 {
            buf.push((val.len() + 1) as u8);
            buf.push(ad_type);
            buf.extend_from_slice(val);
        }
    };
    if let Some(f) = inp.flags {
        push_tlv(&mut bytes, 0x01, &[f]);
    }
    if !inp.uuid16_list.is_empty() {
        let mut raw_u = Vec::with_capacity(inp.uuid16_list.len() * 2);
        for &u in &inp.uuid16_list {
            raw_u.extend_from_slice(&u.to_le_bytes());
        }
        push_tlv(&mut bytes, 0x03, &raw_u);
    }
    if !inp.local_name.is_empty() {
        let ty = if inp.short_name { 0x08 } else { 0x09 };
        push_tlv(&mut bytes, ty, inp.local_name.as_bytes());
    }
    if let Some(pwr) = inp.tx_power_dbm {
        push_tlv(&mut bytes, 0x0A, &[pwr as u8]);
    }
    if let Some(cid) = inp.mfg_company_id {
        let mut mfg = Vec::with_capacity(2 + inp.mfg_payload.len());
        mfg.extend_from_slice(&cid.to_le_bytes());
        mfg.extend_from_slice(&inp.mfg_payload);
        push_tlv(&mut bytes, 0xFF, &mfg);
    }

    let max_bytes = if inp.extended_mode { 255 } else { 31 };
    let overflow = bytes.len() > max_bytes;
    let hex = format_hex_spaced(&bytes);
    let c_elems = bytes
        .chunks(12)
        .map(|chunk| {
            format!(
                "    {}",
                chunk
                    .iter()
                    .map(|b| format!("0x{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join(",\n");
    let c_array = format!(
        "/* BLE Advertising Data ({} bytes / max {} bytes) */\nstatic const uint8_t adv_data[{}] = {{\n{}\n}};",
        bytes.len(),
        max_bytes,
        bytes.len(),
        c_elems
    );
    AdBuildOutput {
        bytes,
        hex,
        c_array,
        max_bytes,
        overflow,
    }
}

// ============================================================================
// 4. Lightweight HCI H4 / L2CAP / ATT / SMP Protocol Dissector
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecodedHciPacket {
    pub layer: String,
    pub title: String,
    pub detail: String,
    pub is_error: bool,
}

fn hci_opcode_name(opcode: u16) -> &'static str {
    match opcode {
        0x0406 => "Disconnect",
        0x0C01 => "Set_Event_Mask",
        0x0C03 => "HCI_Reset",
        0x1001 => "Read_Local_Version",
        0x1003 => "Read_Local_Supported_Features",
        0x1009 => "Read_BD_ADDR",
        0x2001 => "LE_Set_Event_Mask",
        0x2006 => "LE_Set_Advertising_Parameters",
        0x2008 => "LE_Set_Advertising_Data",
        0x2009 => "LE_Set_Scan_Response_Data",
        0x200A => "LE_Set_Advertising_Enable",
        0x200B => "LE_Set_Scan_Parameters",
        0x200C => "LE_Set_Scan_Enable",
        0x200D => "LE_Create_Connection",
        0x200E => "LE_Create_Connection_Cancel",
        0x2013 => "LE_Connection_Update",
        0x201D => "LE_Receiver_Test [v1]",
        0x201E => "LE_Transmitter_Test [v1]",
        0x201F => "LE_Test_End",
        0x2022 => "LE_Set_Data_Length",
        0x2031 => "LE_Read_PHY",
        0x2032 => "LE_Set_PHY",
        0x2033 => "LE_Receiver_Test [v2]",
        0x2034 => "LE_Transmitter_Test [v2]",
        0x2036 => "LE_Set_Extended_Advertising_Params",
        0x2039 => "LE_Set_Extended_Advertising_Enable",
        _ => "HCI_Cmd",
    }
}

pub fn decode_hci_h4_packet(raw: &[u8]) -> DecodedHciPacket {
    if raw.is_empty() {
        return DecodedHciPacket {
            layer: "RAW".into(),
            title: "Empty".into(),
            detail: String::new(),
            is_error: false,
        };
    }
    match raw[0] {
        // HCI Command: 01 <ocf/ogf lo> <hi> <plen> <params...>
        0x01 if raw.len() >= 4 => {
            let opcode = u16::from_le_bytes([raw[1], raw[2]]);
            let ogf = opcode >> 10;
            let ocf = opcode & 0x03FF;
            let plen = raw[3] as usize;
            let name = hci_opcode_name(opcode);
            DecodedHciPacket {
                layer: "HCI CMD".into(),
                title: format!("{name} (0x{opcode:04X})"),
                detail: format!("OGF=0x{ogf:02X} OCF=0x{ocf:03X} Len={plen}"),
                is_error: false,
            }
        }
        // HCI ACL Data: 02 <handle+flags 2B> <len 2B> [L2CAP len 2B, CID 2B, payload...]
        0x02 if raw.len() >= 5 => {
            let hf = u16::from_le_bytes([raw[1], raw[2]]);
            let handle = hf & 0x0FFF;
            let acl_len = u16::from_le_bytes([raw[3], raw[4]]) as usize;
            if raw.len() >= 9 {
                let l2_len = u16::from_le_bytes([raw[5], raw[6]]);
                let cid = u16::from_le_bytes([raw[7], raw[8]]);
                let payload = &raw[9..];
                if cid == 0x0004 && !payload.is_empty() {
                    return decode_att_pdu(handle, payload);
                } else if cid == 0x0006 && !payload.is_empty() {
                    return decode_smp_pdu(handle, payload);
                }
                return DecodedHciPacket {
                    layer: "L2CAP".into(),
                    title: format!("ACL H=0x{handle:03X} CID=0x{cid:04X}"),
                    detail: format!("L2CAP Len={l2_len} (ACL {acl_len}B)"),
                    is_error: false,
                };
            }
            DecodedHciPacket {
                layer: "HCI ACL".into(),
                title: format!("ACL Handle=0x{handle:03X}"),
                detail: format!("Len={acl_len}B"),
                is_error: false,
            }
        }
        // HCI Event: 04 <evt_code> <plen> <params...>
        0x04 if raw.len() >= 3 => {
            let evt = raw[1];
            let p = &raw[3..];
            match evt {
                0x05 if p.len() >= 4 => {
                    let st = p[0];
                    let handle = u16::from_le_bytes([p[1], p[2]]);
                    let reason = p[3];
                    let (rname, rdesc) = hci_error_reason(reason);
                    DecodedHciPacket {
                        layer: "HCI EVT".into(),
                        title: format!("Disconnection Complete H=0x{handle:03X}"),
                        detail: format!("Status=0x{st:02X} Reason=0x{reason:02X} ({rname}: {rdesc})"),
                        is_error: reason != 0x13 && reason != 0x16,
                    }
                }
                0x0E if p.len() >= 4 => {
                    let opcode = u16::from_le_bytes([p[1], p[2]]);
                    let st = p[3];
                    let (sname, sdesc) = hci_error_reason(st);
                    let extra = if opcode == 0x201F && p.len() >= 6 {
                        let pkts = u16::from_le_bytes([p[4], p[5]]);
                        format!(" | RX Packets={pkts}")
                    } else {
                        String::new()
                    };
                    DecodedHciPacket {
                        layer: "HCI EVT".into(),
                        title: format!("Cmd Complete: {} (0x{opcode:04X})", hci_opcode_name(opcode)),
                        detail: format!("Status=0x{st:02X} ({sname}: {sdesc}){extra}"),
                        is_error: st != 0x00,
                    }
                }
                0x0F if p.len() >= 4 => {
                    let st = p[0];
                    let opcode = u16::from_le_bytes([p[2], p[3]]);
                    let (sname, sdesc) = hci_error_reason(st);
                    DecodedHciPacket {
                        layer: "HCI EVT".into(),
                        title: format!("Cmd Status: {} (0x{opcode:04X})", hci_opcode_name(opcode)),
                        detail: format!("Status=0x{st:02X} ({sname}: {sdesc})"),
                        is_error: st != 0x00,
                    }
                }
                0x13 => DecodedHciPacket {
                    layer: "HCI EVT".into(),
                    title: "Number Of Completed Packets".into(),
                    detail: format!("Len={}B", p.len()),
                    is_error: false,
                },
                0x3E if !p.is_empty() => {
                    let sub = p[0];
                    let sub_name = match sub {
                        0x01 => "LE Connection Complete",
                        0x02 => "LE Advertising Report",
                        0x03 => "LE Connection Update Complete",
                        0x07 => "LE Data Length Change",
                        0x0A => "LE Enhanced Connection Complete",
                        0x0C => "LE PHY Update Complete",
                        0x0D => "LE Extended Advertising Report",
                        _ => "LE Meta SubEvent",
                    };
                    let (is_err, extra) = if matches!(sub, 0x01 | 0x03 | 0x0A | 0x0C) && p.len() >= 2 {
                        let st = p[1];
                        let (sn, sd) = hci_error_reason(st);
                        (st != 0, format!("Status=0x{st:02X} ({sn}: {sd})"))
                    } else {
                        (false, format!("SubEvent=0x{sub:02X} Len={}B", p.len()))
                    };
                    DecodedHciPacket {
                        layer: "LE META".into(),
                        title: sub_name.into(),
                        detail: extra,
                        is_error: is_err,
                    }
                }
                _ => DecodedHciPacket {
                    layer: "HCI EVT".into(),
                    title: format!("Event 0x{evt:02X}"),
                    detail: format!("Len={}B", p.len()),
                    is_error: false,
                },
            }
        }
        0x05 => DecodedHciPacket {
            layer: "HCI ISO".into(),
            title: "BLE 5.2 ISO Data".into(),
            detail: format!("{}B", raw.len()),
            is_error: false,
        },
        _ => DecodedHciPacket {
            layer: "RAW".into(),
            title: format!("Packet ({}B)", raw.len()),
            detail: format_hex_spaced(&raw[..raw.len().min(16)]),
            is_error: false,
        },
    }
}

fn decode_att_pdu(handle: u16, pdu: &[u8]) -> DecodedHciPacket {
    let op = pdu[0];
    match op {
        0x01 if pdu.len() >= 5 => {
            let req_op = pdu[1];
            let attr_h = u16::from_le_bytes([pdu[2], pdu[3]]);
            let err = pdu[4];
            let (en, ed) = att_error_reason(err);
            DecodedHciPacket {
                layer: "ATT ERR".into(),
                title: format!("ATT Error Resp (H=0x{handle:03X}, Attr=0x{attr_h:04X})"),
                detail: format!("ReqOp=0x{req_op:02X} Err=0x{err:02X} ({en}: {ed})"),
                is_error: true,
            }
        }
        0x02 | 0x03 if pdu.len() >= 3 => {
            let mtu = u16::from_le_bytes([pdu[1], pdu[2]]);
            DecodedHciPacket {
                layer: "ATT".into(),
                title: if op == 0x02 { "Exchange MTU Req" } else { "Exchange MTU Resp" }.into(),
                detail: format!("H=0x{handle:03X} MTU={mtu}B"),
                is_error: false,
            }
        }
        0x0A | 0x0B | 0x12 | 0x13 | 0x52 | 0x1B | 0x1D => {
            let name = match op {
                0x0A => "ATT Read Req",
                0x0B => "ATT Read Resp",
                0x12 => "ATT Write Req",
                0x13 => "ATT Write Resp",
                0x52 => "ATT Write Command",
                0x1B => "ATT Notification",
                0x1D => "ATT Indication",
                _ => "ATT PDU",
            };
            let attr_info = if pdu.len() >= 3 && !matches!(op, 0x0B | 0x13) {
                let ah = u16::from_le_bytes([pdu[1], pdu[2]]);
                format!("Attr=0x{ah:04X} ValLen={}B", pdu.len().saturating_sub(3))
            } else {
                format!("Len={}B", pdu.len().saturating_sub(1))
            };
            DecodedHciPacket {
                layer: "ATT".into(),
                title: format!("{name} (H=0x{handle:03X})"),
                detail: attr_info,
                is_error: false,
            }
        }
        _ => DecodedHciPacket {
            layer: "ATT".into(),
            title: format!("ATT Opcode 0x{op:02X} (H=0x{handle:03X})"),
            detail: format!("Len={}B", pdu.len()),
            is_error: false,
        },
    }
}

fn decode_smp_pdu(handle: u16, pdu: &[u8]) -> DecodedHciPacket {
    let code = pdu[0];
    if code == 0x05 && pdu.len() >= 2 {
        let reason = pdu[1];
        let (rn, rd) = smp_error_reason(reason);
        return DecodedHciPacket {
            layer: "SMP ERR".into(),
            title: format!("SMP Pairing Failed (H=0x{handle:03X})"),
            detail: format!("Reason=0x{reason:02X} ({rn}: {rd})"),
            is_error: true,
        };
    }
    let name = match code {
        0x01 => "Pairing Request",
        0x02 => "Pairing Response",
        0x03 => "Pairing Confirm",
        0x04 => "Pairing Random",
        0x0B => "Security Request",
        0x0C => "Pairing Public Key",
        _ => "SMP Command",
    };
    DecodedHciPacket {
        layer: "SMP".into(),
        title: format!("{name} (0x{code:02X}, H=0x{handle:03X})"),
        detail: format!("Len={}B", pdu.len()),
        is_error: false,
    }
}

// ============================================================================
// 5. BLE Connection Parameter Core Spec Validator & Throughput Calculator
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlePhyKind {
    Le1M,
    Le2M,
    LeCodedS2,
    LeCodedS8,
}

impl BlePhyKind {
    pub const ALL: [BlePhyKind; 4] = [
        Self::Le1M,
        Self::Le2M,
        Self::LeCodedS2,
        Self::LeCodedS8,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Le1M => "LE 1M (1 Mbps)",
            Self::Le2M => "LE 2M (2 Mbps)",
            Self::LeCodedS2 => "LE Coded S=2 (500 kbps)",
            Self::LeCodedS8 => "LE Coded S=8 (125 kbps)",
        }
    }

    /// Airtime in microseconds for a single BLE link-layer packet carrying `ll_payload_bytes` (0..=251).
    pub fn packet_airtime_us(self, ll_payload_bytes: u32) -> u32 {
        // LL PDU = Header(2B) + Payload(N) + MIC(0 or 4, use unencrypted baseline here) + CRC(3B)
        let bits = (2 + ll_payload_bytes + 3) * 8;
        match self {
            // Preamble(1B=8us) + AA(4B=32us) + bits * 1us
            Self::Le1M => 40 + bits,
            // Preamble(2B=8us) + AA(4B=16us) + bits * 0.5us
            Self::Le2M => 24 + (bits / 2),
            // Coded: Preamble(80us) + FEC1(AA 256 + CI 16 + TERM1 24 = 296us) + FEC2((bits + 3) * S)
            Self::LeCodedS2 => 376 + (bits + 3) * 2,
            Self::LeCodedS8 => 376 + (bits + 3) * 8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleCalcInput {
    pub conn_interval_ms: f64,
    pub slave_latency: u16,
    pub supervision_timeout_ms: u32,
    pub att_mtu: u16,
    pub dle_payload: u16,
    pub phy: BlePhyKind,
    pub packets_per_ci: u8,
}

impl Default for BleCalcInput {
    fn default() -> Self {
        Self {
            conn_interval_ms: 15.0,
            slave_latency: 0,
            supervision_timeout_ms: 4000,
            att_mtu: 247,
            dle_payload: 251,
            phy: BlePhyKind::Le2M,
            packets_per_ci: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleCalcReport {
    pub spec_valid: bool,
    pub violations: Vec<String>,
    pub warnings: Vec<String>,
    pub single_pkt_airtime_us: u32,
    pub event_airtime_us: u32,
    pub effective_att_payload_per_pkt: u32,
    pub max_throughput_kbps: f64,
    pub max_throughput_kbs: f64,
    pub radio_duty_cycle_pct: f64,
}

pub fn evaluate_ble_connection_params(inp: &BleCalcInput) -> BleCalcReport {
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    if inp.conn_interval_ms < 7.5 || inp.conn_interval_ms > 4000.0 {
        violations.push("Connection Interval 必须在 7.5 ms ~ 4000.0 ms 范围内 (Core Spec)".into());
    }
    if inp.slave_latency > 499 {
        violations.push("Slave Latency 不能超过 499".into());
    }
    if inp.supervision_timeout_ms < 100 || inp.supervision_timeout_ms > 32000 {
        violations.push("Supervision Timeout 必须在 100 ms ~ 32000 ms 范围内".into());
    }
    let min_timeout = (1.0 + inp.slave_latency as f64) * inp.conn_interval_ms * 2.0;
    if (inp.supervision_timeout_ms as f64) <= min_timeout {
        violations.push(format!(
            "违反 Core Spec：Supervision Timeout ({} ms) 必须严格大于 (1 + Latency) × CI × 2 = {:.1} ms",
            inp.supervision_timeout_ms, min_timeout
        ));
    }
    if inp.att_mtu < 23 || inp.att_mtu > 517 {
        violations.push("ATT MTU 必须在 23 ~ 517 字节范围内".into());
    }
    if inp.dle_payload < 27 || inp.dle_payload > 251 {
        violations.push("LL DLE Payload 必须在 27 ~ 251 字节范围内".into());
    }

    // iOS Accessory Design Guidelines hint
    if inp.conn_interval_ms < 15.0 {
        warnings.push("Apple iOS 通常要求 Connection Interval >= 15 ms（HID 除外）".into());
    }
    if inp.att_mtu > 23 && inp.dle_payload <= 27 {
        warnings.push("ATT MTU 已增大但 DLE 仍为 27B，大包将在链路层频繁分片，建议开启 DLE=251B".into());
    }

    // Effective application bytes per LL packet (subtract 4B L2CAP + 3B ATT Notification header on first packet)
    let ll_payload = inp.dle_payload.clamp(27, 251) as u32;
    let att_app_max = inp.att_mtu.saturating_sub(3) as u32;
    let l2cap_total = att_app_max + 4; // 4B L2CAP header + ATT Notification payload
    let pkts_per_att = ((l2cap_total + ll_payload - 1) / ll_payload).max(1);
    let effective_att_per_pkt = att_app_max / pkts_per_att;

    let tx_air_us = inp.phy.packet_airtime_us(ll_payload);
    let rx_ack_us = inp.phy.packet_airtime_us(0); // Empty ACK packet
    let single_pair_us = tx_air_us + 150 + rx_ack_us + 150; // T_IFS = 150us each direction

    let ci_us = (inp.conn_interval_ms.max(7.5) * 1000.0) as u32;
    let max_fit_pkts = (ci_us / single_pair_us.max(1)).max(1);
    let actual_pkts = (inp.packets_per_ci.max(1) as u32).min(max_fit_pkts);
    if (inp.packets_per_ci as u32) > max_fit_pkts {
        warnings.push(format!(
            "当前连接间隔 ({:.1} ms) 与 PHY 最多容纳 {} 包/事件，已按上限封顶计算",
            inp.conn_interval_ms, max_fit_pkts
        ));
    }

    let event_airtime_us = actual_pkts * single_pair_us;
    let bytes_per_sec =
        (actual_pkts as f64 * effective_att_per_pkt as f64) / (inp.conn_interval_ms.max(7.5) / 1000.0);
    let max_throughput_kbps = (bytes_per_sec * 8.0) / 1000.0;
    let max_throughput_kbs = bytes_per_sec / 1024.0;
    let radio_duty_cycle_pct = ((event_airtime_us as f64) / (ci_us as f64) * 100.0).min(100.0);

    BleCalcReport {
        spec_valid: violations.is_empty(),
        violations,
        warnings,
        single_pkt_airtime_us: tx_air_us,
        event_airtime_us,
        effective_att_payload_per_pkt: effective_att_per_pkt,
        max_throughput_kbps,
        max_throughput_kbs,
        radio_duty_cycle_pct,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_builds_ad_structures_and_ibeacon() {
        // Apple iBeacon sample packet
        let ibeacon_raw = parse_hex_bytes_flexible(
            "02 01 06 1A FF 4C 00 02 15 E2 C5 6D B5 DF FB 48 D2 B0 60 D0 F5 A7 10 96 E0 00 01 00 02 C5",
        )
        .unwrap();
        let fields = decode_ad_structures(&ibeacon_raw).unwrap();
        assert_eq!(fields.len(), 2);
        assert!(fields[0].summary.contains("LE General Disc"));
        assert!(fields[1].summary.contains("Apple iBeacon"));
        assert!(fields[1].summary.contains("Major=1 Minor=2"));

        // Builder -> C array roundtrip
        let built = build_ad_payload(&AdBuildInput {
            flags: Some(0x06),
            local_name: "ING_BLE".into(),
            short_name: false,
            uuid16_list: vec![0x180F, 0xFFE0],
            tx_power_dbm: Some(-4),
            mfg_company_id: Some(0x06AC),
            mfg_payload: vec![0x01, 0x02],
            extended_mode: false,
        });
        assert!(!built.overflow);
        assert!(built.c_array.contains("static const uint8_t adv_data"));
        let decoded = decode_ad_structures(&built.bytes).unwrap();
        assert_eq!(decoded.len(), 5);
        assert!(decoded.iter().any(|f| f.summary.contains("INGChips")));
    }

    #[test]
    fn dissects_hci_disconnection_att_error_and_le_test_end() {
        let disc = decode_hci_h4_packet(&[0x04, 0x05, 0x04, 0x00, 0x40, 0x00, 0x08]);
        assert!(disc.is_error);
        assert!(disc.detail.contains("Connection Timeout"));

        let att_err = decode_hci_h4_packet(&[
            0x02, 0x40, 0x00, 0x09, 0x00, 0x05, 0x00, 0x04, 0x00, 0x01, 0x0A, 0x12, 0x00, 0x02,
        ]);
        assert!(att_err.is_error);
        assert!(att_err.detail.contains("Read Not Permitted"));

        let test_end = decode_hci_h4_packet(&[0x04, 0x0E, 0x06, 0x01, 0x1F, 0x20, 0x00, 0x34, 0x01]);
        assert!(!test_end.is_error);
        assert!(test_end.detail.contains("RX Packets=308"));
    }

    #[test]
    fn validates_ble_connection_params_and_computes_throughput() {
        let ok = evaluate_ble_connection_params(&BleCalcInput::default());
        assert!(ok.spec_valid);
        assert!(ok.max_throughput_kbps > 400.0);

        let bad = evaluate_ble_connection_params(&BleCalcInput {
            conn_interval_ms: 100.0,
            slave_latency: 10,
            supervision_timeout_ms: 1000, // <= (1+10)*100*2 = 2200ms!
            ..Default::default()
        });
        assert!(!bad.spec_valid);
        assert!(bad.violations.iter().any(|v| v.contains("Supervision Timeout")));
    }
}
