use super::pane::SerialSessionPane;
use super::store::{close_open_rx_line, push_discrete_log_entry, LogEntry};
use super::types::{format_hms_ms, now_ms_u64, FileSendMode, SessionTransport};
use crate::views::ansi::TextEncoding;
use gpui::{Context, Window};
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    encode_tx_payload, TxEol, TxFormat,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

impl SerialSessionPane {
    pub fn send_payload(&mut self, text: &str, cx: &mut Context<Self>) {
        self.send_payload_explicit(
            text,
            self.tx_format,
            self.tx_eol,
            self.checksum_algo,
            true,
            cx,
        );
    }

    pub fn send_payload_explicit(
        &mut self,
        text: &str,
        format: TxFormat,
        eol: TxEol,
        checksum: ChecksumAlgo,
        record_history: bool,
        cx: &mut Context<Self>,
    ) {
        if record_history {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                self.cmd_history.retain(|s| s != trimmed);
                self.cmd_history.insert(0, trimmed.to_string());
                if self.cmd_history.len() > 60 {
                    self.cmd_history.truncate(60);
                }
                self.history_cursor = None;
                self.persist_serial_prefs(cx);
            }
        }

        if !self.is_connected.load(Ordering::Acquire) {
            self.backend
                .notify_warn("当前会话未连接，请先打开串口或网络/RTT 连接后再发送");
            self.status_msg = Some("未连接状态，已拦截发送（未向硬件写入数据）".into());
            cx.notify();
            return;
        }

        match encode_tx_payload(text, format, eol, checksum) {
            Ok(bytes) => {
                if let Err(e) = self.write_bytes_to_active_transport(&bytes) {
                    self.status_msg = Some(e.clone());
                    self.push_sys_log(format!("发送失败: {}", e));
                    self.backend.notify_error(format!("发送失败: {}", e));
                    cx.notify();
                    return;
                }
                let ts_now = now_ms_u64();
                self.tx_bytes.fetch_add(bytes.len(), Ordering::Relaxed);
                let mode_tag = match format {
                    TxFormat::Hex => format!("HEX · {}", checksum.label()),
                    TxFormat::Ascii => format!("{} · {}", eol.label(), checksum.label()),
                };
                let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                let flushed = {
                    let mut q = self.logs.lock().unwrap();
                    let mut st = self.rx_stream_state.lock().unwrap();
                    let done = close_open_rx_line(&mut q, &mut st, enc);
                    push_discrete_log_entry(
                        &mut q,
                        &mut st,
                        "TX",
                        format!("{}  [{}]", text, mode_tag),
                        Arc::from(bytes.clone().into_boxed_slice()),
                        ts_now,
                        None,
                    );
                    done
                };
                self.log_seq.fetch_add(1, Ordering::Relaxed);
                {
                    let mut logger = self.auto_logger.lock().unwrap();
                    if logger.is_active() {
                        if let Some((rx_txt, rx_ts)) = flushed {
                            logger.write_entry(&format_hms_ms(rx_ts), "RX", rx_txt.trim_end());
                        }
                        let log_body = if format == TxFormat::Hex {
                            format_hex_bytes(&bytes)
                        } else {
                            text.trim_end().to_string()
                        };
                        logger.write_entry(&format_hms_ms(ts_now), "TX", &log_body);
                    }
                }
                cx.notify();
            }
            Err(e) => {
                self.status_msg = Some(e.clone());
                self.push_sys_log(format!("编码错误: {}", e));
                cx.notify();
            }
        }
    }

    pub(crate) fn write_bytes_to_active_transport(&self, bytes: &[u8]) -> Result<(), String> {
        if self.transport == SessionTransport::Serial {
            let port = self
                .leased_serial_port
                .lock()
                .unwrap()
                .clone()
                .or_else(|| self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone()));
            if let Some(p) = port {
                self.backend.serial.send(&p, bytes).map(|_| ())
            } else {
                Err("未选择有效串口".into())
            }
        } else if let Some(sid) = *self.net_session_id.lock().unwrap() {
            if self.transport == SessionTransport::TcpServer {
                if let Some(ref peer) = self.target_tcp_peer {
                    self.backend
                        .network
                        .send_to_peer(sid, Some(peer.clone()), bytes.to_vec())
                } else {
                    self.backend.network.send(sid, bytes.to_vec())
                }
            } else {
                self.backend.network.send(sid, bytes.to_vec())
            }
        } else {
            let net_tx = self.net_tx_sender.lock().unwrap().clone();
            if let Some(tx) = net_tx {
                tx.try_send(bytes.to_vec())
                    .map_err(|e| format!("RTT 发送队列繁忙或已断开: {}", e))
            } else {
                Err("网络/RTT 发送通道未就绪".into())
            }
        }
    }

    pub fn send_raw_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        if !self.is_connected.load(Ordering::Acquire) {
            self.status_msg =
                Some("当前会话未连接：TTY 键盘按键未发送，请先点击顶部「连接」".into());
            self.backend.notify_warn("会话未连接，按键未发送");
            cx.notify();
            return;
        }
        match self.write_bytes_to_active_transport(bytes) {
            Ok(()) => {
                let ts_now = now_ms_u64();
                self.tx_bytes.fetch_add(bytes.len(), Ordering::Relaxed);
                if self.local_echo {
                    let enc = TextEncoding::from_u8(self.text_encoding.load(Ordering::Relaxed));
                    self.tty_buffer
                        .lock()
                        .unwrap()
                        .feed_bytes_with_encoding(bytes, enc);
                }
                let mut logger = self.auto_logger.lock().unwrap();
                if logger.is_active() {
                    logger.write_entry(
                        &format_hms_ms(ts_now),
                        "TX",
                        &format!("TTY_RAW({})", format_hex_bytes(bytes)),
                    );
                }
            }
            Err(e) => {
                self.status_msg = Some(e);
            }
        }
        cx.notify();
    }

    pub(crate) fn step_cmd_history(
        &mut self,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cmd_history.is_empty() {
            return;
        }
        let len = self.cmd_history.len();
        let next = match (self.history_cursor, up) {
            (None, true) => Some(0),
            (None, false) => None,
            (Some(i), true) => Some((i + 1).min(len - 1)),
            (Some(0), false) => None,
            (Some(i), false) => Some(i - 1),
        };
        self.history_cursor = next;
        let val = next
            .and_then(|idx| self.cmd_history.get(idx).cloned())
            .unwrap_or_default();
        self.cmd_input
            .update(cx, |st, cx| st.set_value(val, window, cx));
        cx.notify();
    }

    pub(crate) fn toggle_auto_log(&mut self, cx: &mut Context<Self>) {
        let stopped_info: Option<(u64, String)> = {
            let mut logger = self.auto_logger.lock().unwrap();
            if logger.is_active() {
                let bytes = logger.bytes_written();
                let path = logger
                    .path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                logger.stop();
                Some((bytes, path))
            } else {
                None
            }
        };
        if let Some((bytes, path)) = stopped_info {
            self.last_reported_log_err = None;
            self.push_sys_log(format!("实时日志存盘已停止 ({} B) → {}", bytes, path));
            self.backend
                .notify_info(format!("实时日志存盘已停止 ({} B)", bytes));
            cx.notify();
            return;
        }
        let logger_arc = Arc::clone(&self.auto_logger);
        let backend = self.backend.clone();
        let tab_id = self.tab_id;
        cx.spawn(async move |view, cx| {
            let picked = crate::file_dialog::run_sta_file_dialog(cx, move || {
                rfd::FileDialog::new()
                    .add_filter("Serial Log", &["log", "txt"])
                    .set_file_name(format!("serial_session_{}.log", tab_id))
                    .save_file()
            })
            .await;
            if let Some(path) = picked {
                let res = logger_arc.lock().unwrap().start(path.clone());
                let _ = view.update(cx, |v, cx| {
                    v.last_reported_log_err = None;
                    match res {
                        Ok(()) => {
                            v.push_sys_log(format!(
                                "已开启实时日志自动落盘 → {}",
                                path.display()
                            ));
                            backend.notify_success(format!("实时存盘已启动: {}", path.display()));
                        }
                        Err(e) => {
                            v.push_sys_log(e.clone());
                            backend.notify_error(e);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn export_logs_with_format(&self, fmt: &'static str, cx: &mut Context<Self>) {
        let entries: Vec<Arc<LogEntry>> = self.logs.lock().unwrap().iter().cloned().collect();
        let backend = self.backend.clone();
        let tab_id = self.tab_id;
        cx.spawn(async move |_this, cx| {
            let saved = crate::file_dialog::run_sta_file_dialog(cx, move || match fmt {
                "csv" => {
                    let mut csv = String::from("seq_id,direction,timestamp_ms,ascii,hex\n");
                    for e in &entries {
                        let clean =
                            crate::views::ansi::strip_ansi(e.text.trim_end()).replace('"', "\"\"");
                        let hex = if e.raw.is_empty() {
                            String::new()
                        } else {
                            format_hex_bytes(&e.raw)
                        };
                        csv.push_str(&format!(
                            "{},{},{},\"{}\",\"{}\"\n",
                            e.seq_id, e.direction, e.timestamp_ms, clean, hex
                        ));
                    }
                    let p = rfd::FileDialog::new()
                        .add_filter("CSV Table", &["csv"])
                        .set_file_name(format!("serial_session_{}.csv", tab_id))
                        .save_file()?;
                    Some((p.clone(), std::fs::write(&p, csv)))
                }
                "bin" => {
                    let mut raw = Vec::new();
                    for e in &entries {
                        if e.direction == "RX" && !e.raw.is_empty() {
                            raw.extend_from_slice(&e.raw);
                        }
                    }
                    let p = rfd::FileDialog::new()
                        .add_filter("Raw Binary Stream", &["bin"])
                        .set_file_name(format!("serial_rx_{}.bin", tab_id))
                        .save_file()?;
                    Some((p.clone(), std::fs::write(&p, raw)))
                }
                _ => {
                    let joined: String = entries
                        .iter()
                        .map(|e| {
                            format!(
                                "[#{:04}][{}][{}] {}",
                                e.seq_id,
                                e.direction,
                                format_hms_ms(e.timestamp_ms),
                                crate::views::ansi::strip_ansi(e.text.trim_end())
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let p = rfd::FileDialog::new()
                        .add_filter("Log Text", &["txt", "log"])
                        .set_file_name(format!("serial_session_{}.txt", tab_id))
                        .save_file()?;
                    Some((p.clone(), std::fs::write(&p, joined)))
                }
            })
            .await;
            if let Some((path, res)) = saved {
                match res {
                    Ok(()) => backend.notify_success(format!(
                        "日志已导出 ({}) → {}",
                        fmt.to_uppercase(),
                        path.display()
                    )),
                    Err(e) => backend.notify_error(format!("导出失败: {}", e)),
                }
            }
        })
        .detach();
    }

    pub(crate) fn start_file_transfer(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected.load(Ordering::Acquire) {
            self.backend
                .notify_warn("请先连接串口或网络会话后再发送文件");
            return;
        }
        let mode = self.file_send_mode;
        let transport = self.transport;
        if matches!(mode, FileSendMode::XmodemCrc | FileSendMode::Ymodem1k)
            && transport != SessionTransport::Serial
        {
            self.backend
                .notify_warn("XMODEM/YMODEM 握手传输仅支持串口会话模式");
            return;
        }
        let port_opt = self
            .leased_serial_port
            .lock()
            .unwrap()
            .clone()
            .or_else(|| self.ports.get(self.selected_port_idx).map(|p| p.port_name.clone()));
        let net_sid_opt = *self.net_session_id.lock().unwrap();
        let net_tx = self.net_tx_sender.lock().unwrap().clone();
        let serial = self.backend.serial.clone();
        let network = self.backend.network.clone();
        let backend = self.backend.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress_arc = Arc::clone(&self.file_transfer_progress);
        *progress_arc.lock().unwrap() = Some("选择文件...".into());
        self.file_transfer_cancel = Some(Arc::clone(&cancel));
        self.file_transfer_status = Some("选择文件...".into());
        cx.notify();

        cx.spawn(async move |view, cx| {
            let progress_bg = Arc::clone(&progress_arc);
            let result: Option<Result<(String, usize, usize), String>> =
                crate::file_dialog::run_sta_file_dialog(cx, move || {
                    let p = rfd::FileDialog::new()
                        .add_filter("Script / Binary", &["txt", "bin", "hex", "log", "at"])
                        .pick_file()?;
                    let name = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file")
                        .to_string();
                    let data = match std::fs::read(&p) {
                        Ok(d) => d,
                        Err(e) => return Some(Err(format!("读取文件失败: {}", e))),
                    };
                    match mode {
                        FileSendMode::RawPaced => {
                            let total_pkts = (data.len() + 255) / 256;
                            let mut total_wire = 0usize;
                            let mut packets = 0usize;
                            for chunk in data.chunks(256) {
                                if cancel.load(Ordering::Relaxed) {
                                    return Some(Err("用户已取消发送".into()));
                                }
                                let res = if transport == SessionTransport::Serial {
                                    match port_opt.as_deref() {
                                        Some(port) => serial.send(port, chunk).map(|_| ()),
                                        None => Err("未选择串口".into()),
                                    }
                                } else if let Some(sid) = net_sid_opt {
                                    network.send(sid, chunk.to_vec())
                                } else if let Some(ref tx) = net_tx {
                                    tx.try_send(chunk.to_vec()).map_err(|e| e.to_string())
                                } else {
                                    Err("网络发送通道未就绪".into())
                                };
                                if let Err(e) = res {
                                    return Some(Err(e));
                                }
                                total_wire += chunk.len();
                                packets += 1;
                                if packets % 4 == 0 || packets == total_pkts {
                                    *progress_bg.lock().unwrap() = Some(format!(
                                        "Raw {}/{} ({}B)",
                                        packets, total_pkts, total_wire
                                    ));
                                }
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            Some(Ok((name, total_wire, packets)))
                        }
                        FileSendMode::XmodemCrc | FileSendMode::Ymodem1k => {
                            let Some(port) = port_opt.as_deref() else {
                                return Some(Err("未选择串口".into()));
                            };
                            let use_ymodem = mode == FileSendMode::Ymodem1k;
                            let proto_lbl = if use_ymodem { "YMODEM" } else { "XMODEM" };
                            *progress_bg.lock().unwrap() =
                                Some(format!("{} 等待握手...", proto_lbl));
                            let mut last_blocks = 0usize;
                            match serial.transfer_xmodem_ymodem(
                                port,
                                &name,
                                &data,
                                use_ymodem,
                                Arc::clone(&cancel),
                                Duration::from_secs(15),
                                |done, tot, msg| {
                                    last_blocks = done;
                                    *progress_bg.lock().unwrap() = Some(if tot > 0 {
                                        format!("{} {}/{}", proto_lbl, done, tot)
                                    } else {
                                        format!("{} {}", proto_lbl, msg)
                                    });
                                },
                            ) {
                                Ok(bytes_sent) => Some(Ok((name, bytes_sent, last_blocks))),
                                Err(e) => Some(Err(e)),
                            }
                        }
                    }
                })
                .await;
            *progress_arc.lock().unwrap() = None;
            let _ = view.update(cx, |v, cx| {
                v.file_transfer_cancel = None;
                v.file_transfer_status = None;
                if let Some(res) = result {
                    match res {
                        Ok((name, wire_bytes, pkts)) => {
                            let ts_now = now_ms_u64();
                            v.tx_bytes.fetch_add(wire_bytes, Ordering::Relaxed);
                            let summary = format!(
                                "已通过 {} 模式发送 `{}` ({} 包 / {} B)",
                                mode.label(),
                                name,
                                pkts,
                                wire_bytes
                            );
                            {
                                let mut lg = v.auto_logger.lock().unwrap();
                                if lg.is_active() {
                                    lg.write_entry(&format_hms_ms(ts_now), "TX", &summary);
                                }
                            }
                            v.push_sys_log(summary);
                            backend.notify_success(format!(
                                "{} 发送完成: {} ({} B)",
                                mode.label(),
                                name,
                                wire_bytes
                            ));
                        }
                        Err(e) => {
                            v.push_sys_log(format!("文件发送失败: {}", e));
                            backend.notify_error(e);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
