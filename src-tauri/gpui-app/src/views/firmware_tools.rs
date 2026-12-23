#[path = "firmware/ble_rf_console.rs"]
mod ble_rf_console;
#[path = "firmware/ble_workbench_panels.rs"]
mod ble_workbench_panels;
#[path = "firmware/image_merger.rs"]
mod image_merger;
#[path = "firmware/resource_analyzer.rs"]
mod resource_analyzer;
#[path = "firmware/swd_flasher.rs"]
mod swd_flasher;

pub use ble_rf_console::BleRfHciConsoleView;
pub use image_merger::FirmwareMergerView;
pub use resource_analyzer::FirmwareResourceAnalyzerView;
pub use swd_flasher::PyocdFlasherView;

#[cfg(test)]
mod tests {
    use super::ble_rf_console::{
        consume_hci_h4_stream, BleProtocolMode, BleRfHciConsoleView, BleRxShared, PcapRecord,
    };
    use super::image_merger::{detect_segment_overlaps, MergeSegment};
    use super::resource_analyzer::classify_elf_section_usage;
    use super::swd_flasher::{parse_hex_addr_strict, parse_readout_length};
    use hil_desktop_core::ElfSectionSummary;

    #[test]
    fn hci_h4_stream_parses_ble52_iso_data_and_events_without_false_desync() {
        // Construct a BLE 5.2+ ISO Data packet (0x05, 4-byte header, 14-bit length = 6 bytes,
        // note payload contains 0x04 which would trigger false Command Complete sync if 0x05 weren't framed!)
        // followed immediately by an LE Test End Command Complete Event (0x04 0x0E 0x06 0x01 0x1F 0x20 0x00 0x34 0x12).
        let mut raw = vec![
            0x05, 0x10, 0x00, 0x06, 0x00, // ISO header: handle=0x0010, data_load_length=6 (14-bit)
            0x04, 0x0E, 0x06, 0xAA, 0xBB, 0xCC, // 6B ISO payload containing 0x04 0x0E!
            0x04, 0x0E, 0x06, 0x01, 0x1F, 0x20, 0x00, 0x34, 0x12, // Real HCI Event (0x1234 = 4660 RX pkts)
        ];
        let mut st = BleRxShared {
            active_port: Some("VCOM0".into()),
            protocol_mode: BleProtocolMode::HciH4,
            rx_acc: std::mem::take(&mut raw),
            pending_frames: Vec::new(),
            rx_logs: Vec::new(),
            last_rx_packets: None,
            last_command_status: None,
            dirty: false,
        };

        consume_hci_h4_stream(&mut st, 1_700_000_000_500_000);
        assert!(st.rx_acc.is_empty());
        assert_eq!(st.pending_frames.len(), 2);
        assert_eq!(st.pending_frames[0].bytes[0], 0x05);
        assert_eq!(st.pending_frames[0].bytes.len(), 1 + 4 + 6);
        assert_eq!(st.pending_frames[1].bytes[0], 0x04);
        assert_eq!(st.last_rx_packets, Some(0x1234));
        assert_eq!(st.last_command_status, Some(0x00));

        // Verify PCAP export sorts TX & RX chronologically by monotonic microsecond timestamp
        let pcap = BleRfHciConsoleView::build_pcap_bytes(&[
            PcapRecord {
                timestamp_us: 2_000_100,
                direction_rx: true,
                bytes: st.pending_frames[1].bytes.clone(),
            },
            PcapRecord {
                timestamp_us: 2_000_050,
                direction_rx: false,
                bytes: vec![0x01, 0x1F, 0x20, 0x00],
            },
        ]);
        // Global header is 24 bytes; first record ts_sec=2, ts_usec=50 (TX before RX)
        assert_eq!(&pcap[0..4], &0xa1b2c3d4u32.to_le_bytes());
        assert_eq!(u32::from_le_bytes(pcap[24..28].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(pcap[28..32].try_into().unwrap()), 50);
    }

    #[test]
    fn swd_flasher_strict_hex_addr_and_readout_len_parsers() {
        // 8-digit hex without 0x prefix must parse as 0x0800_4000 (NOT decimal 80,040,000!)
        assert_eq!(
            parse_hex_addr_strict("08004000", 0x0200_0000).unwrap(),
            0x0800_4000
        );
        assert_eq!(
            parse_hex_addr_strict("0x0200_4000", 0x0800_0000).unwrap(),
            0x0200_4000
        );
        assert_eq!(parse_hex_addr_strict("  ", 0x0200_0000).unwrap(), 0x0200_0000);
        // Invalid hex must fail explicitly instead of silently falling back to 0x0200_0000!
        assert!(parse_hex_addr_strict("0x0200ZZZZ", 0x0200_0000).is_err());

        assert_eq!(parse_readout_length("64K").unwrap(), 65_536);
        assert_eq!(parse_readout_length("16KB").unwrap(), 16_384);
        assert_eq!(parse_readout_length("0x2000").unwrap(), 8_192);
        assert!(parse_readout_length("8").is_err());
        assert!(parse_readout_length("16M").is_err());
    }

    #[test]
    fn firmware_merger_sparse_hex_overlap_detection_respects_holes() {
        // Sparse Intel HEX with bootloader @ [0x0200_0000..0x0200_2000) and app @ [0x0204_0000..0x0205_0000)
        let sparse_hex = MergeSegment {
            name: "platform_sparse.hex".into(),
            path: "platform_sparse.hex".into(),
            is_hex: true,
            base_addr: 0x0200_0000,
            data_bytes: 0x2000 + 0x10000,
            span_bytes: 0x50000,
            sub_ranges: vec![
                (0x0200_0000, 0x0200_2000),
                (0x0204_0000, 0x0205_0000),
            ],
        };
        // Placing a BIN partition inside the sparse hole [0x0200_4000..0x0201_4000) has ZERO overlap!
        let hole_bin = MergeSegment::new_bin("nvds.bin".into(), "nvds.bin".into(), 0x0200_4000, 0x10000);
        assert!(detect_segment_overlaps(&[sparse_hex.clone(), hole_bin]).is_empty());

        // Moving the BIN partition to 0x0204_8000 collides with the upper sparse HEX range!
        let colliding_bin =
            MergeSegment::new_bin("bad.bin".into(), "bad.bin".into(), 0x0204_8000, 0x2000);
        let overlaps = detect_segment_overlaps(&[sparse_hex, colliding_bin]);
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn elf_section_usage_classifier_handles_ccmram_and_zero_based_vectors() {
        // `.vectors` at 0x0000_0000 (nRF52 / ITCM Flash) -> Flash!
        let vectors = ElfSectionSummary {
            name: ".vectors".into(),
            address: 0x0000_0000,
            size: 256,
            is_alloc: true,
            is_writable: false,
            is_executable: false,
            is_nobits: false,
        };
        assert_eq!(classify_elf_section_usage(&vectors), (256, 0));

        // `.stack` in CCMRAM 0x1000_0000 -> SRAM (never misclassified into Flash!)
        let ccm_stack = ElfSectionSummary {
            name: ".stack".into(),
            address: 0x1000_0000,
            size: 4096,
            is_alloc: true,
            is_writable: true,
            is_executable: false,
            is_nobits: true,
        };
        assert_eq!(classify_elf_section_usage(&ccm_stack), (0, 4096));

        // `.data` -> occupies LMA in Flash AND VMA in SRAM
        let init_data = ElfSectionSummary {
            name: ".data".into(),
            address: 0x2000_0000,
            size: 512,
            is_alloc: true,
            is_writable: true,
            is_executable: false,
            is_nobits: false,
        };
        assert_eq!(classify_elf_section_usage(&init_data), (512, 512));
    }
}
