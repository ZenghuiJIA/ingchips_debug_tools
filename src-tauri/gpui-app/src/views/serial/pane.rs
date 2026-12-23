use super::store::{push_discrete_log_entry, LogEntry, RxStreamState};
use super::types::{
    compile_highlight_rules, framing_items_for_databits, parse_checksum_algo,
    parse_dynamic_framing, CommandPresetItem, CompiledHighlightRule, ControlWidget,
    ControlWidgetKind, CustomTriggerRule, FileSendMode, RightDrawer, RxFramingMode,
    SessionTransport, BAUD_PRESETS,
};
use crate::i18n::Locale;
use crate::views::ansi::{TextEncoding, TtyScreenBuffer};
use gpui::{
    point, prelude::*, px, Bounds, Context, Entity, FocusHandle, Hsla, ListAlignment, ListState,
    Pixels, Point, Subscription, UniformListScrollHandle, Window,
};
use gpui_component::{input::InputState, select::SelectState, IndexPath};
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    modbus::{build_rtu_request, ModbusFunction},
    serial::{CustomProtoField, CustomProtoFieldKind, PortInfo, SerialFraming},
    AutoLogger, DesktopBackend, SerialDataBits, SerialFlowControl, TxEol, TxFormat,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn default_control_widgets() -> Vec<ControlWidget> {
    vec![
        ControlWidget {
            name: "LED 指示灯".into(), kind: ControlWidgetKind::Switch, template: "LED={{val}}".into(),
            value: 1.0, min: 0.0, max: 1.0, step: 1.0, unit: String::new(),
            toggle_on: "1".into(), toggle_off: "0".into(), send_hex: false,
        },
        ControlWidget {
            name: "PWM 占空比".into(), kind: ControlWidgetKind::Slider, template: "PWM={{val}}".into(),
            value: 350.0, min: 0.0, max: 1000.0, step: 10.0, unit: "‰".into(),
            toggle_on: "1".into(), toggle_off: "0".into(), send_hex: false,
        },
        ControlWidget {
            name: "PID Kp 增益".into(), kind: ControlWidgetKind::Number, template: "KP={{val}}".into(),
            value: 2.5, min: 0.0, max: 200.0, step: 0.5, unit: String::new(),
            toggle_on: "1".into(), toggle_off: "0".into(), send_hex: false,
        },
        ControlWidget {
            name: "电机急停".into(), kind: ControlWidgetKind::Button, template: "MOTOR=STOP".into(),
            value: 0.0, min: 0.0, max: 1.0, step: 1.0, unit: String::new(),
            toggle_on: "1".into(), toggle_off: "0".into(), send_hex: false,
        },
    ]
}

fn default_command_presets() -> Vec<CommandPresetItem> {
    vec![
        CommandPresetItem { name: "查询固件版本".into(), payload: "AT+VER".into(), format: TxFormat::Ascii, eol: TxEol::Crlf, delay_ms: 50 },
        CommandPresetItem { name: "系统运行状态".into(), payload: "AT+STAT?".into(), format: TxFormat::Ascii, eol: TxEol::Crlf, delay_ms: 50 },
        CommandPresetItem { name: "查看 CLI 帮助".into(), payload: "help".into(), format: TxFormat::Ascii, eol: TxEol::Crlf, delay_ms: 50 },
        CommandPresetItem { name: "软复位重启".into(), payload: "reboot".into(), format: TxFormat::Ascii, eol: TxEol::Crlf, delay_ms: 100 },
        CommandPresetItem { name: "IMU 二进制请求".into(), payload: "AA 55 01 00".into(), format: TxFormat::Hex, eol: TxEol::None, delay_ms: 50 },
    ]
}

pub struct SerialSessionPane {
    pub(crate) tab_id: usize,
    pub(crate) owner_tag: String,
    pub(crate) backend: DesktopBackend,
    pub locale: Locale,
    pub(crate) transport: SessionTransport,
    pub(crate) transport_atomic: Arc<AtomicU8>,
    pub(crate) net_addr_input: Entity<InputState>,
    pub(crate) udp_target_input: Entity<InputState>,
    pub(crate) rtt_use_tcp: bool,
    pub(crate) rtt_ram_start_input: Entity<InputState>,
    pub(crate) rtt_ram_size_input: Entity<InputState>,
    pub(crate) target_tcp_peer: Option<String>,
    pub(crate) net_session_id: Arc<Mutex<Option<u64>>>,
    pub(crate) net_peer_count: Arc<AtomicUsize>,
    pub(crate) rtt_stop_flag: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    pub(crate) net_tx_sender: Arc<Mutex<Option<std::sync::mpsc::SyncSender<Vec<u8>>>>>,
    pub(crate) ports: Vec<PortInfo>,
    pub(crate) selected_port_idx: usize,
    pub(crate) active_port_filter: Arc<Mutex<Option<String>>>,
    pub(crate) leased_serial_port: Arc<Mutex<Option<String>>>,
    pub(crate) reconnect_target_port: Arc<Mutex<Option<String>>>,
    pub(crate) busy_takeover_prompt: Option<(String, String)>,
    pub(crate) port_select: Entity<SelectState<Vec<String>>>,
    pub(crate) baud_idx: usize,
    pub(crate) baud_custom_mode: bool,
    pub(crate) custom_baud_value: u32,
    pub(crate) baud_select: Entity<SelectState<Vec<String>>>,
    pub(crate) custom_baud_input: Entity<InputState>,
    pub(crate) framing: SerialFraming,
    pub(crate) framing_select: Entity<SelectState<Vec<String>>>,
    pub(crate) data_bits: SerialDataBits,
    pub(crate) data_bits_select: Entity<SelectState<Vec<String>>>,
    pub(crate) flow_control: SerialFlowControl,
    pub(crate) flow_select: Entity<SelectState<Vec<String>>>,
    pub(crate) tx_format: TxFormat,
    pub(crate) tx_eol: TxEol,
    pub(crate) eol_select: Entity<SelectState<Vec<String>>>,
    pub(crate) crc_select: Entity<SelectState<Vec<String>>>,
    pub(crate) auto_logger: Arc<Mutex<AutoLogger>>,
    pub(crate) last_reported_log_err: Option<String>,
    pub(crate) regex_filter: bool,
    pub(crate) search_match_idx: usize,
    pub(crate) compiled_highlights: Vec<CompiledHighlightRule>,
    pub(crate) selected_seq_range: Option<(u64, u64)>,
    pub(crate) context_menu_open: bool,
    pub(crate) context_menu_pos: Point<Pixels>,
    pub(crate) context_menu_seq: Option<u64>,
    pub(crate) word_wrap: bool,
    pub(crate) wrap_list_state: ListState,
    pub(crate) wrap_synced_state: Mutex<(usize, String, bool, bool, bool, usize)>,
    pub(crate) rx_framing_mode: Arc<AtomicU8>,
    pub(crate) rx_framing_select: Entity<SelectState<Vec<String>>>,
    pub(crate) rx_stream_state: Arc<Mutex<RxStreamState>>,
    pub(crate) text_encoding: Arc<AtomicU8>,
    pub(crate) log_focus: FocusHandle,
    pub(crate) cached_filter_key: Mutex<(usize, String, bool, bool, bool)>,
    pub(crate) cached_filtered_logs: Mutex<Arc<Vec<Arc<LogEntry>>>>,
    pub(crate) last_regex_err: Mutex<Option<String>>,
    pub(crate) file_send_mode: FileSendMode,
    pub(crate) file_transfer_cancel: Option<Arc<AtomicBool>>,
    pub(crate) file_transfer_status: Option<String>,
    pub(crate) file_transfer_progress: Arc<Mutex<Option<String>>>,
    pub(crate) ing_flashing: bool,
    pub(crate) port_refreshing: bool,
    pub(crate) connecting_in_flight: Arc<AtomicBool>,
    pub(crate) clear_on_open: bool,
    pub(crate) force_dark_terminal: bool,
    pub(crate) ansi_color_enabled: bool,
    pub(crate) rx_text_color_hex: Option<u32>,
    pub(crate) show_tx_data: bool,
    pub(crate) show_options_menu: bool,
    pub(crate) show_export_menu: bool,
    pub(crate) proto_rx_decode: bool,
    pub(crate) proto_include_header_crc: bool,
    pub(crate) log_seq: Arc<AtomicUsize>,
    pub(crate) last_scrolled_seq: AtomicUsize,
    pub(crate) last_rx_ts: Arc<AtomicU64>,
    pub(crate) last_rate_check: Mutex<(Instant, usize, usize, f32, f32)>,
    pub(crate) reconnecting_in_flight: Arc<AtomicBool>,
    pub(crate) show_mini_wave: bool,
    pub(crate) mini_wave: Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>>,
    pub(crate) drawer_width_px: f32,
    pub(crate) drawer_resizing: bool,
    pub(crate) drawer_resize_start_x: f32,
    pub(crate) drawer_resize_start_w: f32,
    pub(crate) slider_bounds: Arc<Mutex<Vec<Option<Bounds<Pixels>>>>>,
    pub(crate) active_slider_drag: Option<usize>,
    pub(crate) history_cursor: Option<usize>,
    pub(crate) is_connected: Arc<AtomicBool>,
    pub(crate) dtr: bool,
    pub(crate) rts: bool,
    pub(crate) hex_mode: bool,
    pub(crate) tty_mode: bool,
    pub(crate) local_echo: bool,
    pub(crate) paused: bool,
    pub(crate) frozen_logs: Vec<Arc<LogEntry>>,
    pub(crate) auto_reconnect: bool,
    pub(crate) reconnect_pending: Arc<AtomicBool>,
    pub(crate) last_reconnect_attempt: Option<Instant>,
    pub(crate) tty_buffer: Arc<Mutex<TtyScreenBuffer>>,
    pub(crate) tty_focus: FocusHandle,
    pub(crate) tty_scroll_handle: UniformListScrollHandle,
    pub(crate) last_tty_lines: AtomicUsize,
    pub(crate) show_timestamp: bool,
    pub(crate) auto_scroll: bool,
    pub(crate) keep_input: bool,
    pub(crate) checksum_algo: ChecksumAlgo,
    pub(crate) drawer: RightDrawer,
    pub(crate) last_drawer: RightDrawer,
    pub(crate) control_widgets: Vec<ControlWidget>,
    pub(crate) widget_auto_send: bool,
    pub(crate) widget_tpl_input: Entity<InputState>,
    pub(crate) widget_step_idx: usize,
    pub(crate) proto_header: String,
    pub(crate) proto_header_input: Entity<InputState>,
    pub(crate) proto_tail: String,
    pub(crate) proto_tail_input: Entity<InputState>,
    pub(crate) proto_new_field_input: Entity<InputState>,
    pub(crate) proto_checksum: ChecksumAlgo,
    pub(crate) proto_auto_send: bool,
    pub(crate) proto_fields: Vec<CustomProtoField>,
    pub(crate) proto_field_inputs: Vec<Entity<InputState>>,
    pub(crate) proto_input_subs: Vec<Subscription>,
    pub(crate) repeat_enabled: bool,
    pub(crate) repeat_interval_idx: usize,
    pub(crate) repeat_select: Entity<SelectState<Vec<String>>>,
    pub(crate) file_send_select: Entity<SelectState<Vec<String>>>,
    pub(crate) ing_chip_select: Entity<SelectState<Vec<String>>>,
    pub(crate) last_repeat_instant: Instant,
    pub(crate) repeat_sent_count: usize,
    pub(crate) rx_bytes: Arc<AtomicUsize>,
    pub(crate) rx_dirty: Arc<AtomicBool>,
    pub(crate) tx_bytes: Arc<AtomicUsize>,
    pub(crate) logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
    pub(crate) log_scroll_handle: UniformListScrollHandle,
    pub(crate) cmd_input: Entity<InputState>,
    pub(crate) filter_input: Entity<InputState>,
    pub(crate) cmd_history: Vec<String>,
    pub(crate) custom_presets: Vec<CommandPresetItem>,
    pub(crate) batch_sending: bool,
    pub(crate) preset_delay_input: Entity<InputState>,
    pub(crate) trigger_1_enabled: Arc<AtomicBool>,
    pub(crate) trigger_2_enabled: Arc<AtomicBool>,
    pub(crate) custom_triggers: Arc<Mutex<Vec<CustomTriggerRule>>>,
    pub(crate) trig_kw_input: Entity<InputState>,
    pub(crate) trig_reply_input: Entity<InputState>,
    pub(crate) ing_file_path: Option<String>,
    pub(crate) ing_chip_idx: usize,
    pub(crate) modbus_slave: u8,
    pub(crate) modbus_func: ModbusFunction,
    pub(crate) modbus_addr: u16,
    pub(crate) modbus_qty: u16,
    pub(crate) modbus_preview: String,
    pub(crate) status_msg: Option<String>,
    pub(crate) sub_id: u64,
    pub(crate) _subscriptions: Vec<Subscription>,
}

impl Drop for SerialSessionPane {
    fn drop(&mut self) {
        if let Some(sid) = self.net_session_id.lock().unwrap().take() {
            self.backend.network.stop_session(sid);
        }
        if let Some(flag) = self.rtt_stop_flag.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
        *self.net_tx_sender.lock().unwrap() = None;
        if let Some(leased) = self.leased_serial_port.lock().unwrap().take() {
            self.backend.serial.clear_port_telemetry_override(&leased);
            let _ = self.backend.serial.close_for_owner(&leased, &self.owner_tag);
        }
        self.auto_logger.lock().unwrap().stop();
        self.backend.events.unsubscribe(self.sub_id);
    }
}

impl SerialSessionPane {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tab_id: usize,
        backend: DesktopBackend,
        locale: Locale,
        transport: SessionTransport,
        preferred_port_idx: usize,
        default_drawer: RightDrawer,
        is_connected: Arc<AtomicBool>,
        logs: Arc<Mutex<VecDeque<Arc<LogEntry>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner_tag = format!("Tab#{}", tab_id);
        let app_cfg = backend.config.get();

        let net_addr_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(transport.default_endpoint())
                .placeholder("host:port (或 native:0x20000000:65536)")
        });
        let udp_target_input = cx.new(|cx| InputState::new(window, cx).placeholder("远端目标 host:port (留空=监听回复)"));
        let rtt_ram_start_input = cx.new(|cx| InputState::new(window, cx).default_value("0x20000000").placeholder("SRAM起始(0x20000000)"));
        let rtt_ram_size_input = cx.new(|cx| InputState::new(window, cx).default_value("65536").placeholder("扫描字节(65536)"));

        let init_proto_hdr = app_cfg.custom_protocol_header.clone();
        let init_proto_tail = app_cfg.custom_protocol_tail.clone();
        let init_proto_ck = parse_checksum_algo(&app_cfg.custom_protocol_checksum);
        let proto_header_input = cx.new(|cx| InputState::new(window, cx).default_value(&init_proto_hdr).placeholder("帧头 HEX (如 AA 55)"));
        let proto_tail_input = cx.new(|cx| InputState::new(window, cx).default_value(&init_proto_tail).placeholder("帧尾 HEX (如 0D 0A)"));
        let proto_new_field_input = cx.new(|cx| InputState::new(window, cx).placeholder("新字段名 (如 TEMP)"));

        let text_encoding = Arc::new(AtomicU8::new(TextEncoding::Utf8 as u8));
        let transport_atomic = Arc::new(AtomicU8::new(transport as u8));
        let net_session_id = Arc::new(Mutex::new(None));
        let net_peer_count = Arc::new(AtomicUsize::new(0));
        let rtt_stop_flag = Arc::new(Mutex::new(None));
        let net_tx_sender = Arc::new(Mutex::new(None));

        let saved_baud = app_cfg.serial_default_baud.max(300);
        let preset_baud_pos = BAUD_PRESETS.iter().position(|(_, b)| *b == saved_baud);
        let (init_baud_idx, init_baud_custom) = match preset_baud_pos {
            Some(idx) => (idx, false),
            None => (4, true),
        };
        let custom_baud_input = cx.new(|cx| {
            let st = InputState::new(window, cx).placeholder("如 74880 或 3M");
            if init_baud_custom { st.default_value(saved_baud.to_string()) } else { st }
        });

        let trig_kw_input = cx.new(|cx| InputState::new(window, cx).placeholder("匹配关键词 (如 OK)"));
        let trig_reply_input = cx.new(|cx| InputState::new(window, cx).placeholder("自动回复 (可选)"));
        let widget_tpl_input = cx.new(|cx| InputState::new(window, cx).placeholder("模板 (如 SERVO={{val}})"));
        let preset_delay_input = cx.new(|cx| InputState::new(window, cx).default_value("50").placeholder("延时ms"));

        let custom_triggers = Arc::new(Mutex::new(
            app_cfg.custom_triggers.iter().map(|t| CustomTriggerRule {
                keyword: t.keyword.clone(), reply: t.reply.clone(), enabled: t.enabled,
            }).collect::<Vec<_>>(),
        ));

        let ports = backend.serial.list_ports();
        let selected_port_idx = if ports.is_empty() { 0 } else { preferred_port_idx % ports.len() };
        let port_items = Self::build_port_select_items(&ports, &backend, &owner_tag);
        let port_select = cx.new(|cx| SelectState::new(port_items, Some(IndexPath::default().row(selected_port_idx)), window, cx));

        let init_data_bits = SerialDataBits::from_u8(app_cfg.serial_default_data_bits);
        let init_data_bits_idx = match init_data_bits {
            SerialDataBits::Eight => 0, SerialDataBits::Seven => 1, SerialDataBits::Six => 2, SerialDataBits::Five => 3,
        };
        let init_framing = parse_dynamic_framing(&app_cfg.serial_default_framing);
        let init_framing_idx = match init_framing {
            SerialFraming::N81 => 0, SerialFraming::E81 => 1, SerialFraming::O81 => 2, SerialFraming::N82 => 3,
        };
        let init_flow = SerialFlowControl::from_label(&app_cfg.serial_default_flow_control);
        let init_flow_idx = match init_flow {
            SerialFlowControl::None => 0, SerialFlowControl::Hardware => 1, SerialFlowControl::Software => 2,
        };

        let mut baud_items: Vec<String> = BAUD_PRESETS.iter().map(|(lbl, _)| (*lbl).to_string()).collect();
        baud_items.push("自定义...".into());
        let baud_row = if init_baud_custom { BAUD_PRESETS.len() } else { init_baud_idx };
        let baud_select = cx.new(|cx| SelectState::new(baud_items, Some(IndexPath::default().row(baud_row)), window, cx));
        let framing_select = cx.new(|cx| SelectState::new(framing_items_for_databits(init_data_bits), Some(IndexPath::default().row(init_framing_idx)), window, cx));
        let data_bits_select = cx.new(|cx| SelectState::new(vec!["8 bit".into(), "7 bit".into(), "6 bit".into(), "5 bit".into()], Some(IndexPath::default().row(init_data_bits_idx)), window, cx));
        let flow_select = cx.new(|cx| SelectState::new(vec!["None".into(), "RTS/CTS".into(), "XON/XOFF".into()], Some(IndexPath::default().row(init_flow_idx)), window, cx));
        let eol_select = cx.new(|cx| SelectState::new(vec![TxEol::Crlf.label().into(), TxEol::Lf.label().into(), TxEol::Cr.label().into(), TxEol::None.label().into()], Some(IndexPath::default().row(0)), window, cx));
        let crc_select = cx.new(|cx| SelectState::new(vec!["无校验".into(), "SUM8".into(), "XOR8".into(), "CRC16-Modbus".into(), "CRC16-CCITT".into(), "CRC32".into()], Some(IndexPath::default().row(0)), window, cx));
        let repeat_select = cx.new(|cx| SelectState::new(super::types::REPEAT_LABELS.iter().map(|s| (*s).to_string()).collect(), Some(IndexPath::default().row(2)), window, cx));
        let file_send_select = cx.new(|cx| SelectState::new(vec![FileSendMode::RawPaced.label().into(), FileSendMode::XmodemCrc.label().into(), FileSendMode::Ymodem1k.label().into()], Some(IndexPath::default().row(0)), window, cx));
        let ing_chip_select = cx.new(|cx| SelectState::new(vec!["ING918".into(), "ING916".into(), "ING20".into()], Some(IndexPath::default().row(0)), window, cx));

        let active_port_filter: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let leased_serial_port: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let reconnect_target_port: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let rx_framing_mode = Arc::new(AtomicU8::new(RxFramingMode::ByNewline as u8));
        let rx_framing_select = cx.new(|cx| SelectState::new(
            vec![RxFramingMode::ByNewline.label().into(), RxFramingMode::ByTimeout30ms.label().into(), RxFramingMode::Continuous.label().into()],
            Some(IndexPath::default().row(0)), window, cx,
        ));
        let rx_stream_state = Arc::new(Mutex::new(RxStreamState::default()));
        {
            let mut q = logs.lock().unwrap();
            let mut st = rx_stream_state.lock().unwrap();
            push_discrete_log_entry(
                &mut q, &mut st, "SYS",
                format!("会话 #{} 就绪 — 全通道统一流式分帧 / 端口独占租约 / 正交发送编码已启用", tab_id),
                Arc::from(&[][..]), 0, None,
            );
        }

        let rx_bytes = Arc::new(AtomicUsize::new(0));
        let tx_bytes = Arc::new(AtomicUsize::new(0));
        let rx_dirty = Arc::new(AtomicBool::new(false));
        let trigger_1_enabled = Arc::new(AtomicBool::new(false));
        let trigger_2_enabled = Arc::new(AtomicBool::new(true));
        let tty_buffer = Arc::new(Mutex::new(TtyScreenBuffer::new(1500)));
        let tty_focus = cx.focus_handle();
        let reconnect_pending = Arc::new(AtomicBool::new(false));
        let reconnecting_in_flight = Arc::new(AtomicBool::new(false));
        let connecting_in_flight = Arc::new(AtomicBool::new(false));
        let log_seq = Arc::new(AtomicUsize::new(1));
        let last_rx_ts = Arc::new(AtomicU64::new(0));
        let auto_logger = Arc::new(Mutex::new(AutoLogger::new()));
        let mini_wave: Arc<Mutex<Vec<(String, Hsla, VecDeque<f64>)>>> = Arc::new(Mutex::new(Vec::new()));

        let sub_id = Self::subscribe_backend_events(
            tab_id, &backend, &is_connected, &transport_atomic, &active_port_filter,
            &leased_serial_port, &reconnect_target_port, &reconnect_pending, &rx_bytes, &tx_bytes,
            &rx_dirty, &log_seq, &last_rx_ts, &text_encoding, &rx_framing_mode, &rx_stream_state,
            &logs, &tty_buffer, &auto_logger, &trigger_1_enabled, &trigger_2_enabled,
            &custom_triggers, &mini_wave,
        );

        let cmd_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入发送内容后按 Enter 发送 (ASCII 文本或 HEX 字节如 AA 55 01)..."));
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索 / 过滤当前会话日志..."));

        let proto_fields: Vec<CustomProtoField> = if !app_cfg.custom_protocol_fields.is_empty() {
            app_cfg.custom_protocol_fields.iter().map(|f| CustomProtoField {
                name: f.name.clone(), kind: CustomProtoFieldKind::from_config_key(&f.kind), value: f.value,
            }).collect()
        } else {
            vec![
                CustomProtoField { name: "CMD".into(), kind: CustomProtoFieldKind::U8, value: 1.0 },
                CustomProtoField { name: "PWM".into(), kind: CustomProtoFieldKind::U16Le, value: 350.0 },
                CustomProtoField { name: "LED".into(), kind: CustomProtoFieldKind::Bool, value: 1.0 },
                CustomProtoField { name: "TARGET".into(), kind: CustomProtoFieldKind::I16Le, value: 1200.0 },
            ]
        };

        let control_widgets = if !app_cfg.custom_widgets.is_empty() {
            app_cfg.custom_widgets.iter().map(ControlWidget::from_persisted).collect()
        } else {
            default_control_widgets()
        };
        let custom_presets = if let Some(grp) = app_cfg.command_groups.first().filter(|g| !g.items.is_empty()) {
            grp.items.iter().map(CommandPresetItem::from_persisted).collect()
        } else {
            default_command_presets()
        };

        let rtu = build_rtu_request(1, ModbusFunction::ReadHoldingRegisters, 0, 2);
        let modbus_preview = format!("RTU: {}", format_hex_bytes(&rtu));
        let slider_count = control_widgets.len();

        let mut this = Self {
            tab_id, owner_tag, backend, locale, transport, transport_atomic,
            net_addr_input, udp_target_input, rtt_use_tcp: false, rtt_ram_start_input, rtt_ram_size_input,
            target_tcp_peer: None, net_session_id, net_peer_count, rtt_stop_flag, net_tx_sender,
            ports, selected_port_idx, active_port_filter, leased_serial_port, reconnect_target_port,
            busy_takeover_prompt: None, port_select, baud_idx: init_baud_idx, baud_custom_mode: init_baud_custom,
            custom_baud_value: saved_baud, baud_select, custom_baud_input, framing: init_framing,
            framing_select, data_bits: init_data_bits, data_bits_select, flow_control: init_flow,
            flow_select, tx_format: TxFormat::Ascii, tx_eol: TxEol::Crlf, eol_select, crc_select,
            auto_logger, last_reported_log_err: None, regex_filter: false, search_match_idx: 0,
            compiled_highlights: compile_highlight_rules(&app_cfg.highlight_rules),
            selected_seq_range: None,
            context_menu_open: false,
            context_menu_pos: point(px(16.), px(16.)),
            context_menu_seq: None,
            word_wrap: false,
            wrap_list_state: ListState::new(0, ListAlignment::Top, px(240.)),
            wrap_synced_state: Mutex::new((usize::MAX, String::new(), false, false, true, 0)),
            rx_framing_mode, rx_framing_select, rx_stream_state, text_encoding,
            log_focus: cx.focus_handle(),
            cached_filter_key: Mutex::new((usize::MAX, String::new(), false, false, true)),
            cached_filtered_logs: Mutex::new(Arc::new(Vec::new())),
            last_regex_err: Mutex::new(None),
            file_send_mode: FileSendMode::RawPaced, file_transfer_cancel: None,
            file_transfer_status: None, file_transfer_progress: Arc::new(Mutex::new(None)),
            ing_flashing: false, port_refreshing: false, connecting_in_flight,
            clear_on_open: app_cfg.serial_clear_on_open,
            force_dark_terminal: app_cfg.force_dark_terminal,
            ansi_color_enabled: app_cfg.serial_ansi_color,
            rx_text_color_hex: app_cfg.serial_rx_color_hex,
            show_tx_data: app_cfg.serial_show_tx,
            show_options_menu: false, show_export_menu: false,
            proto_rx_decode: app_cfg.custom_protocol_rx_decode,
            proto_include_header_crc: app_cfg.custom_protocol_include_header_crc,
            log_seq, last_scrolled_seq: AtomicUsize::new(0), last_rx_ts,
            last_rate_check: Mutex::new((Instant::now(), 0, 0, 0.0, 0.0)),
            reconnecting_in_flight, show_mini_wave: app_cfg.serial_show_mini_wave, mini_wave,
            drawer_width_px: app_cfg.serial_drawer_width.clamp(220.0, 520.0),
            drawer_resizing: false, drawer_resize_start_x: 0.0,
            drawer_resize_start_w: app_cfg.serial_drawer_width.clamp(220.0, 520.0),
            slider_bounds: Arc::new(Mutex::new(vec![None; slider_count])),
            active_slider_drag: None, history_cursor: None, is_connected,
            dtr: false, rts: false, hex_mode: false, tty_mode: false, local_echo: false,
            paused: false, frozen_logs: Vec::new(), auto_reconnect: true, reconnect_pending,
            last_reconnect_attempt: None, tty_buffer, tty_focus,
            tty_scroll_handle: UniformListScrollHandle::new(),
            last_tty_lines: AtomicUsize::new(0),
            show_timestamp: true, auto_scroll: true, keep_input: !app_cfg.serial_shell_send_mode,
            checksum_algo: ChecksumAlgo::None, drawer: default_drawer,
            last_drawer: if default_drawer == RightDrawer::None { RightDrawer::ControlPad } else { default_drawer },
            control_widgets, widget_auto_send: true, widget_tpl_input, widget_step_idx: 2,
            proto_header: init_proto_hdr, proto_header_input, proto_tail: init_proto_tail,
            proto_tail_input, proto_new_field_input, proto_checksum: init_proto_ck,
            proto_auto_send: false, proto_fields, proto_field_inputs: Vec::new(),
            proto_input_subs: Vec::new(), repeat_enabled: false, repeat_interval_idx: 2,
            repeat_select, file_send_select, ing_chip_select,
            last_repeat_instant: Instant::now(), repeat_sent_count: 0,
            rx_bytes, rx_dirty, tx_bytes, logs,
            log_scroll_handle: UniformListScrollHandle::new(),
            cmd_input, filter_input, cmd_history: app_cfg.cmd_history.clone(),
            custom_presets, batch_sending: false, preset_delay_input,
            trigger_1_enabled, trigger_2_enabled, custom_triggers, trig_kw_input, trig_reply_input,
            ing_file_path: None, ing_chip_idx: 0, modbus_slave: 1,
            modbus_func: ModbusFunction::ReadHoldingRegisters, modbus_addr: 0, modbus_qty: 2,
            modbus_preview, status_msg: None, sub_id, _subscriptions: Vec::new(),
        };

        this.rebuild_proto_field_inputs(window, cx);
        this.sync_custom_protocol_rx_schema();
        this.install_ui_subscriptions(window, cx);
        this.spawn_background_tick_loop(cx);

        if !cfg!(test) && tab_id == 1 && transport == SessionTransport::Serial && app_cfg.auto_connect_on_startup {
            this.toggle_connection(cx);
        }
        this
    }
}
