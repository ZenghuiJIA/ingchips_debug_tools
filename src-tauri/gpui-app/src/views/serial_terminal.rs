//! Modularized Multi-Tab & Multi-Transport Serial / Network / SWD-RTT Terminal Workspace.
//! Facade module re-exporting public types for 100% compatibility with `app.rs` and `lib.rs`.

#[path = "serial/types.rs"]
mod types;
#[path = "serial/store.rs"]
mod store;
#[path = "serial/pane.rs"]
mod pane;
#[path = "serial/pane_events.rs"]
mod pane_events;
#[path = "serial/pane_lifecycle.rs"]
mod pane_lifecycle;
#[path = "serial/connection.rs"]
mod connection;
#[path = "serial/net_rtt.rs"]
mod net_rtt;
#[path = "serial/tx_transfer.rs"]
mod tx_transfer;
#[path = "serial/toolbar_conn.rs"]
mod toolbar_conn;
#[path = "serial/toolbar_display.rs"]
mod toolbar_display;
#[path = "serial/toolbar_send.rs"]
mod toolbar_send;
#[path = "serial/viewport_log.rs"]
mod viewport_log;
#[path = "serial/viewport_tty_wave.rs"]
mod viewport_tty_wave;
#[path = "serial/drawer_control_pad.rs"]
mod drawer_control_pad;
#[path = "serial/drawer_protocol.rs"]
mod drawer_protocol;
#[path = "serial/drawer_cmd_triggers.rs"]
mod drawer_cmd_triggers;
#[path = "serial/drawer_modbus_isp.rs"]
mod drawer_modbus_isp;
#[path = "serial/workspace.rs"]
mod workspace;
#[path = "serial/workspace_render.rs"]
mod workspace_render;

pub use crate::views::ansi::TextEncoding;
pub use pane::SerialSessionPane;
pub use store::LogEntry;
pub use types::{
    ControlWidget, ControlWidgetKind, CustomTriggerRule, RightDrawer, RxFramingMode,
    SessionTransport, SplitMode,
};
pub use workspace::SerialTerminalView;

#[cfg(test)]
mod serial_ux_tests {
    use super::types::{
        format_framing_label, format_proto_value, match_highlight_color, match_log_filter,
        parse_custom_baud, split_search_highlights,
    };
    use super::*;
    use hil_desktop_core::{
        checksum::ChecksumAlgo,
        config::default_highlight_rules,
        encode_tx_payload,
        serial::{CustomProtoFieldKind, SerialFraming},
        SerialDataBits, TxEol, TxFormat,
    };
    use regex::Regex;

    #[test]
    fn regex_and_plain_log_filters_match_accurately() {
        let re = Regex::new("(?i)err|fault").unwrap();
        assert!(match_log_filter(
            "HardFault at 0x08001234",
            "err|fault",
            true,
            Some(&re)
        ));
        assert!(!match_log_filter("BOOT OK", "err|fault", true, Some(&re)));
        assert!(match_log_filter("BLE Ready", "ready", false, None));
    }

    #[test]
    fn keyword_highlight_rules_tint_error_warn_ok_lines() {
        let rules = default_highlight_rules();
        assert!(match_highlight_color("[SYS] HardFault detected", &rules).is_some());
        assert!(match_highlight_color("WARN: voltage low", &rules).is_some());
        assert!(match_highlight_color("BOOT READY", &rules).is_some());
        assert!(match_highlight_color("plain telemetry 123", &rules).is_none());
    }

    #[test]
    fn text_encoding_decodes_gbk_and_latin1_cleanly() {
        let gbk_bytes = [0xD6u8, 0xD0, 0xCE, 0xC4];
        assert_eq!(TextEncoding::Gbk.decode_bytes(&gbk_bytes), "中文");
        assert_eq!(TextEncoding::Latin1.decode_bytes(&[0x41, 0xE9]), "Aé");
        assert_eq!(TextEncoding::Utf8.decode_bytes(b"OK"), "OK");
    }

    #[test]
    fn inline_search_highlights_split_plain_and_regex() {
        let pieces = split_search_highlights("ERR: fault at 0x10", "fault", None);
        assert_eq!(
            pieces,
            vec![
                ("ERR: ".into(), false),
                ("fault".into(), true),
                (" at 0x10".into(), false)
            ]
        );
        let re = Regex::new("(?i)0x[0-9a-f]+").unwrap();
        let re_pieces = split_search_highlights("PC=0x08001234!", "0x[0-9a-f]+", Some(&re));
        assert_eq!(
            re_pieces,
            vec![
                ("PC=".into(), false),
                ("0x08001234".into(), true),
                ("!".into(), false)
            ]
        );
    }

    #[test]
    fn orthogonal_tx_encoding_and_dynamic_framing_labels_never_conflict() {
        // P0-SER-1: ASCII widgets/capsules work cleanly regardless of Hex mode
        let asc = encode_tx_payload("PWM=350", TxFormat::Ascii, TxEol::Crlf, ChecksumAlgo::None)
            .unwrap();
        assert_eq!(asc, b"PWM=350\r\n");
        let hex =
            encode_tx_payload("AA 55 01", TxFormat::Hex, TxEol::Crlf, ChecksumAlgo::Sum8).unwrap();
        assert_eq!(hex, vec![0xAA, 0x55, 0x01, 0x00]);

        // P1-SER-6: 7-bit + Even parity renders "7E1", not contradictory "8E1"
        assert_eq!(
            format_framing_label(SerialDataBits::Seven, SerialFraming::E81),
            "7E1"
        );
        assert_eq!(
            format_framing_label(SerialDataBits::Six, SerialFraming::O81),
            "6O1"
        );
        assert_eq!(parse_custom_baud("1.5M"), Some(1_500_000));
        assert_eq!(parse_custom_baud("74880"), Some(74_880));

        // P2-SER-10/11: Fractional values preserved in widgets & F32 protocol fields
        let w = ControlWidget {
            name: "Kp".into(),
            kind: ControlWidgetKind::Slider,
            template: "KP={{val}}".into(),
            value: 3.15,
            min: 0.0,
            max: 10.0,
            step: 0.05,
            unit: String::new(),
            toggle_on: "1".into(),
            toggle_off: "0".into(),
            send_hex: false,
        };
        assert_eq!(w.render_command(), "KP=3.15");
        assert_eq!(format_proto_value(3.1415, CustomProtoFieldKind::F32Le), "3.1415");
        assert_eq!(
            SplitMode::from_config_str(SplitMode::Horizontal.as_config_str()),
            SplitMode::Horizontal
        );
        assert_eq!(
            RightDrawer::from_config_str(RightDrawer::Protocol.as_config_str()),
            RightDrawer::Protocol
        );
    }
}

#[cfg(test)]
mod serial_rx_framing_tests {
    use super::store::{
        collect_selected_entries, evaluate_triggers_on_lines, flush_expired_rx_line,
        ingest_rx_bytes, push_discrete_log_entry, RxStreamState,
    };
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    #[test]
    fn rx_by_newline_never_breaks_single_byte_chunks_without_lf() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        for (i, ch) in [b"1", b"2", b"3", b"4"].iter().enumerate() {
            let done = ingest_rx_bytes(
                &mut logs,
                &mut st,
                RxFramingMode::ByNewline,
                TextEncoding::Utf8,
                *ch,
                1000 + i as u64 * 10,
                &last_ts,
                None,
            );
            assert!(done.is_empty());
        }
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].seq_id, 1);
        assert_eq!(logs[0].text.as_ref(), "1234");
        assert!(!logs[0].closed);

        let d1 = ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByNewline,
            TextEncoding::Utf8,
            b"\r",
            1050,
            &last_ts,
            None,
        );
        assert!(d1.is_empty());
        let d2 = ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByNewline,
            TextEncoding::Utf8,
            b"\nOK\n",
            1060,
            &last_ts,
            None,
        );
        assert_eq!(d2.len(), 2);
        assert_eq!(d2[0].0, "1234");
        assert_eq!(d2[1].0, "OK");
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].seq_id, 1);
        assert_eq!(logs[1].seq_id, 2);
        assert!(logs[0].closed && logs[1].closed);
    }

    #[test]
    fn rx_by_newline_reassembles_split_utf8_and_multiline_tcp_rtt_chunks() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        let cn = "中文测试\r\n第二行".as_bytes();
        ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByNewline,
            TextEncoding::Utf8,
            &cn[..2],
            2000,
            &last_ts,
            Some("127.0.0.1:9000"),
        );
        let done = ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByNewline,
            TextEncoding::Utf8,
            &cn[2..],
            2005,
            &last_ts,
            Some("127.0.0.1:9000"),
        );
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, "[127.0.0.1:9000] 中文测试");
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[1].text.as_ref(), "[127.0.0.1:9000] 第二行");
    }

    #[test]
    fn rx_by_timeout_auto_flushes_trailing_frame_on_silence_and_fires_triggers() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByTimeout30ms,
            TextEncoding::Utf8,
            b"BOOT ",
            100,
            &last_ts,
            None,
        );
        ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::ByTimeout30ms,
            TextEncoding::Utf8,
            b"READY",
            112,
            &last_ts,
            None,
        );
        assert_eq!(logs.len(), 1);
        assert!(!logs[0].closed);

        // Before 30ms silence: must stay open
        assert!(flush_expired_rx_line(
            &mut logs,
            &mut st,
            RxFramingMode::ByTimeout30ms,
            TextEncoding::Utf8,
            130
        )
        .is_none());

        // After >=30ms silence: background tick seals frame and triggers fire!
        let sealed = flush_expired_rx_line(
            &mut logs,
            &mut st,
            RxFramingMode::ByTimeout30ms,
            TextEncoding::Utf8,
            145,
        )
        .expect("must auto-seal after 30ms silence");
        assert_eq!(sealed.0, "BOOT READY");
        assert!(logs[0].closed);

        let rules = vec![CustomTriggerRule {
            keyword: "BOOT".into(),
            reply: "ACK".into(),
            enabled: true,
        }];
        let (alerts, replies) = evaluate_triggers_on_lines(&[sealed], true, true, &rules);
        assert_eq!(alerts.len(), 2);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].1, b"AT+START\r\n");
        assert_eq!(replies[1].1, b"ACK\r\n");
    }

    #[test]
    fn seq_id_selection_survives_ring_eviction_and_filtering_without_drift() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        for idx in 1..=5 {
            push_discrete_log_entry(
                &mut logs,
                &mut st,
                "RX",
                format!("row-{}", idx),
                Arc::from(&[][..]),
                idx * 10,
                None,
            );
        }
        // Anchor selection to seq_id 3..=4
        let selected_range = Some((3u64, 4u64));
        // Evict oldest 2 rows (`pop_front`) + filter out row-3
        logs.pop_front();
        logs.pop_front();
        let filtered: Vec<Arc<LogEntry>> = logs
            .iter()
            .filter(|e| e.text.as_ref() != "row-3")
            .cloned()
            .collect();
        let picked = collect_selected_entries(&filtered, selected_range);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].seq_id, 4);
        assert_eq!(picked[0].text.as_ref(), "row-4");
    }

    #[test]
    fn rx_continuous_never_splits_on_lf_or_timeout() {
        let mut logs = VecDeque::new();
        let mut st = RxStreamState::default();
        let last_ts = AtomicU64::new(0);
        ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::Continuous,
            TextEncoding::Utf8,
            b"A\nB",
            100,
            &last_ts,
            None,
        );
        ingest_rx_bytes(
            &mut logs,
            &mut st,
            RxFramingMode::Continuous,
            TextEncoding::Utf8,
            b"C\r\nD",
            500,
            &last_ts,
            None,
        );
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].raw.as_ref(), b"A\nBC\r\nD");
        assert!(!logs[0].closed);
    }
}
