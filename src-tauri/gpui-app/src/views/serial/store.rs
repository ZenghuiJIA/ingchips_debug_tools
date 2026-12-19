use super::types::{
    CustomTriggerRule, RxFramingMode, MAX_LOG_LINES, MAX_SINGLE_LINE_BYTES, RX_TIMEOUT_FRAME_MS,
};
use crate::views::ansi::TextEncoding;
use gpui::SharedString;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct LogEntry {
    /// Monotonically increasing immutable entry sequence ID (`1..=u64::MAX`),
    /// immune to 20,000-line ring eviction and filter changes.
    pub seq_id: u64,
    pub direction: &'static str, // "RX", "TX", "SYS", "ERR"
    pub text: SharedString,
    pub raw: Arc<[u8]>,
    pub timestamp_ms: u64,
    pub delta_ms: Option<u64>,
    pub closed: bool,
}

pub(crate) struct RxStreamState {
    pub open_raw: Vec<u8>,
    pub last_rx_ts_ms: u64,
    pub next_seq_id: u64,
    pub open_peer: Option<String>,
}

impl Default for RxStreamState {
    fn default() -> Self {
        Self {
            open_raw: Vec::new(),
            last_rx_ts_ms: 0,
            next_seq_id: 1,
            open_peer: None,
        }
    }
}

impl RxStreamState {
    pub(crate) fn alloc_seq_id(&mut self) -> u64 {
        let id = self.next_seq_id;
        self.next_seq_id = self.next_seq_id.saturating_add(1);
        id
    }

    pub(crate) fn clear_open_buffer(&mut self) {
        self.open_raw.clear();
        self.last_rx_ts_ms = 0;
        self.open_peer = None;
    }
}

pub(crate) fn decode_rx_line_text(
    raw: &[u8],
    enc: TextEncoding,
    strip_eol: bool,
    peer_tag: Option<&str>,
) -> String {
    let slice = if strip_eol {
        let mut end = raw.len();
        if end > 0 && raw[end - 1] == b'\n' {
            end -= 1;
        }
        if end > 0 && raw[end - 1] == b'\r' {
            end -= 1;
        }
        &raw[..end]
    } else if raw.ends_with(b"\r") {
        // Hide trailing lone `\r` while open in case `\n` arrives in the very next chunk
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    let body = enc.decode_bytes(slice);
    match peer_tag {
        Some(p) if !p.is_empty() => format!("[{}] {}", p, body),
        _ => body,
    }
}

pub(crate) fn close_open_rx_line(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    enc: TextEncoding,
) -> Option<(String, u64)> {
    if let Some(last) = logs.back_mut() {
        if last.direction == "RX" && !last.closed {
            let text = decode_rx_line_text(
                &state.open_raw,
                enc,
                true,
                state.open_peer.as_deref(),
            );
            let ts = last.timestamp_ms;
            let delta_ms = last.delta_ms;
            let seq_id = last.seq_id;
            let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
            *last = Arc::new(LogEntry {
                seq_id,
                direction: "RX",
                text: text.clone().into(),
                raw,
                timestamp_ms: ts,
                delta_ms,
                closed: true,
            });
            state.open_raw.clear();
            state.open_peer = None;
            return Some((text, ts));
        }
    }
    state.open_raw.clear();
    state.open_peer = None;
    None
}

/// Periodically invoked by the pane timer so `ByTimeout30ms` frames automatically seal after
/// `>= 30ms` of bus silence (ensuring triggers & `AutoLogger` fire promptly on the final packet!).
pub(crate) fn flush_expired_rx_line(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    mode: RxFramingMode,
    enc: TextEncoding,
    now_ms: u64,
) -> Option<(String, u64)> {
    if mode != RxFramingMode::ByTimeout30ms || state.open_raw.is_empty() || state.last_rx_ts_ms == 0 {
        return None;
    }
    if now_ms.saturating_sub(state.last_rx_ts_ms) >= RX_TIMEOUT_FRAME_MS {
        close_open_rx_line(logs, state, enc)
    } else {
        None
    }
}

pub(crate) fn push_discrete_log_entry(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    direction: &'static str,
    text: impl Into<SharedString>,
    raw: Arc<[u8]>,
    timestamp_ms: u64,
    delta_ms: Option<u64>,
) -> u64 {
    let seq_id = state.alloc_seq_id();
    if logs.len() >= MAX_LOG_LINES {
        logs.pop_front();
    }
    logs.push_back(Arc::new(LogEntry {
        seq_id,
        direction,
        text: text.into(),
        raw,
        timestamp_ms,
        delta_ms,
        closed: true,
    }));
    seq_id
}

/// Stream-assemble arbitrary byte chunks (Serial / TCP / UDP / Native SWD RTT) into logical `LogEntry` rows.
/// Returns newly completed `(text, timestamp_ms)` frames for trigger matching & `AutoLogger` persistence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ingest_rx_bytes(
    logs: &mut VecDeque<Arc<LogEntry>>,
    state: &mut RxStreamState,
    mode: RxFramingMode,
    enc: TextEncoding,
    data: &[u8],
    ts_ms: u64,
    last_line_ts: &AtomicU64,
    peer_tag: Option<&str>,
) -> Vec<(String, u64)> {
    let mut completed = Vec::new();
    if data.is_empty() {
        return completed;
    }

    // If peer changed (e.g. multi-client TCP Server or multi-peer UDP), close previous peer's open line first
    if state.open_peer.as_deref() != peer_tag {
        if let Some(done) = close_open_rx_line(logs, state, enc) {
            completed.push(done);
        }
    }

    let append_to_open_or_new =
        |logs: &mut VecDeque<Arc<LogEntry>>,
         state: &mut RxStreamState,
         chunk: &[u8],
         close_after: bool,
         ts: u64,
         completed: &mut Vec<(String, u64)>| {
            let has_open_rx = logs
                .back()
                .map(|e| e.direction == "RX" && !e.closed)
                .unwrap_or(false);

            if has_open_rx && state.open_raw.len() + chunk.len() > MAX_SINGLE_LINE_BYTES {
                if let Some(done) = close_open_rx_line(logs, state, enc) {
                    completed.push(done);
                }
            }

            let still_open = logs
                .back()
                .map(|e| e.direction == "RX" && !e.closed)
                .unwrap_or(false);

            if still_open {
                state.open_raw.extend_from_slice(chunk);
                let text = decode_rx_line_text(&state.open_raw, enc, close_after, peer_tag);
                let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
                if let Some(last) = logs.back_mut() {
                    let first_ts = last.timestamp_ms;
                    let first_delta = last.delta_ms;
                    let seq_id = last.seq_id;
                    *last = Arc::new(LogEntry {
                        seq_id,
                        direction: "RX",
                        text: text.clone().into(),
                        raw,
                        timestamp_ms: first_ts,
                        delta_ms: first_delta,
                        closed: close_after,
                    });
                    if close_after {
                        completed.push((text, first_ts));
                        state.open_raw.clear();
                        state.open_peer = None;
                    }
                }
            } else {
                state.open_raw.clear();
                state.open_raw.extend_from_slice(chunk);
                state.open_peer = peer_tag.map(|s| s.to_string());
                let prev_ts = last_line_ts.swap(ts, Ordering::Relaxed);
                let delta_ms = if prev_ts > 0 && ts >= prev_ts {
                    Some(ts - prev_ts)
                } else {
                    None
                };
                let seq_id = state.alloc_seq_id();
                let text = decode_rx_line_text(&state.open_raw, enc, close_after, peer_tag);
                let raw: Arc<[u8]> = Arc::from(state.open_raw.as_slice());
                if logs.len() >= MAX_LOG_LINES {
                    logs.pop_front();
                }
                logs.push_back(Arc::new(LogEntry {
                    seq_id,
                    direction: "RX",
                    text: text.clone().into(),
                    raw,
                    timestamp_ms: ts,
                    delta_ms,
                    closed: close_after,
                }));
                if close_after {
                    completed.push((text, ts));
                    state.open_raw.clear();
                    state.open_peer = None;
                }
            }
        };

    match mode {
        RxFramingMode::ByNewline => {
            let mut cursor = 0usize;
            while cursor < data.len() {
                if let Some(rel_nl) = data[cursor..].iter().position(|&b| b == b'\n') {
                    let seg_end = cursor + rel_nl + 1;
                    append_to_open_or_new(
                        logs,
                        state,
                        &data[cursor..seg_end],
                        true,
                        ts_ms,
                        &mut completed,
                    );
                    cursor = seg_end;
                } else {
                    let mut rem = &data[cursor..];
                    while rem.len() > MAX_SINGLE_LINE_BYTES {
                        append_to_open_or_new(
                            logs,
                            state,
                            &rem[..MAX_SINGLE_LINE_BYTES],
                            true,
                            ts_ms,
                            &mut completed,
                        );
                        rem = &rem[MAX_SINGLE_LINE_BYTES..];
                    }
                    if !rem.is_empty() {
                        append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
                    }
                    break;
                }
            }
        }
        RxFramingMode::ByTimeout30ms => {
            if state.last_rx_ts_ms > 0
                && ts_ms.saturating_sub(state.last_rx_ts_ms) >= RX_TIMEOUT_FRAME_MS
            {
                if let Some(done) = close_open_rx_line(logs, state, enc) {
                    completed.push(done);
                }
            }
            let mut rem = data;
            while rem.len() > MAX_SINGLE_LINE_BYTES {
                append_to_open_or_new(
                    logs,
                    state,
                    &rem[..MAX_SINGLE_LINE_BYTES],
                    true,
                    ts_ms,
                    &mut completed,
                );
                rem = &rem[MAX_SINGLE_LINE_BYTES..];
            }
            if !rem.is_empty() {
                append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
            }
        }
        RxFramingMode::Continuous => {
            let mut rem = data;
            while rem.len() > MAX_SINGLE_LINE_BYTES {
                append_to_open_or_new(
                    logs,
                    state,
                    &rem[..MAX_SINGLE_LINE_BYTES],
                    true,
                    ts_ms,
                    &mut completed,
                );
                rem = &rem[MAX_SINGLE_LINE_BYTES..];
            }
            if !rem.is_empty() {
                append_to_open_or_new(logs, state, rem, false, ts_ms, &mut completed);
            }
        }
    }

    state.last_rx_ts_ms = ts_ms;
    completed
}

/// Evaluate built-in and user custom triggers on completed RX lines across ANY transport
/// (Serial, TCP Client, TCP Server, UDP, or Native SWD RTT).
/// Returns `(alert_log_items, auto_reply_payloads_with_label)`.
pub(crate) fn evaluate_triggers_on_lines(
    completed_lines: &[(String, u64)],
    trig1_enabled: bool,
    trig2_enabled: bool,
    custom_rules: &[CustomTriggerRule],
) -> (Vec<(&'static str, String, u64)>, Vec<(String, Vec<u8>)>) {
    let mut alerts = Vec::new();
    let mut replies = Vec::new();

    for (line_text, line_ts) in completed_lines {
        if trig1_enabled && line_text.contains("READY") {
            alerts.push((
                "SYS",
                "[Trigger #1] 命中 READY → 自动回复 AT+START".to_string(),
                *line_ts,
            ));
            replies.push(("AT+START".to_string(), b"AT+START\r\n".to_vec()));
        }
        if trig2_enabled && line_text.contains("ERR:") {
            alerts.push((
                "ERR",
                format!("[Trigger #2] 捕获异常帧: {}", line_text.trim()),
                *line_ts,
            ));
        }
        for rule in custom_rules {
            if rule.enabled && !rule.keyword.is_empty() && line_text.contains(&rule.keyword) {
                let msg = if rule.reply.is_empty() {
                    format!("[自定义触发] 命中关键词 \"{}\"", rule.keyword)
                } else {
                    format!(
                        "[自定义触发] 命中 \"{}\" → 自动回复: {}",
                        rule.keyword, rule.reply
                    )
                };
                alerts.push(("SYS", msg, *line_ts));
                if !rule.reply.is_empty() {
                    let mut bytes = rule.reply.as_bytes().to_vec();
                    bytes.extend_from_slice(b"\r\n");
                    replies.push((rule.reply.clone(), bytes));
                }
            }
        }
    }
    (alerts, replies)
}

pub(crate) fn is_seq_in_range(seq_id: u64, range: Option<(u64, u64)>) -> bool {
    range
        .map(|(a, b)| seq_id >= a.min(b) && seq_id <= a.max(b))
        .unwrap_or(false)
}

pub(crate) fn collect_selected_entries<'a>(
    rows: &'a [Arc<LogEntry>],
    range: Option<(u64, u64)>,
) -> Vec<&'a Arc<LogEntry>> {
    let Some((a, b)) = range else {
        return Vec::new();
    };
    let lo = a.min(b);
    let hi = a.max(b);
    rows.iter()
        .filter(|e| e.seq_id >= lo && e.seq_id <= hi)
        .collect()
}
