//! Unified multi-source telemetry parser router for Serial, SEGGER RTT, TCP, and UDP.
//!
//! Decouples streaming protocol parsing (`Auto`, `FireWater`, `JustFloat`, `CustomBinary`)
//! from individual transport implementations so switching a source's protocol in the
//! Waveform Plotter immediately takes effect across Serial, RTT, TCP, and UDP — while
//! zero-protocol SWD/ELF Live Watch bypasses this layer completely.

use crate::event_bus::{BackendEvent, EventBus, TelemetrySourceKind, WaveformPointsEvent};
use crate::serial::{
    normalize_port_key, parse_telemetry_line, CustomProtocolRxSchema, CustomProtocolStreamDecoder,
    JustFloatStreamDecoder, PortTelemetryOverride, TelemetryParserMode, Utf8StreamCarry,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone)]
pub struct EffectiveTelemetryConfig {
    pub enabled: bool,
    pub mode: TelemetryParserMode,
    pub custom_rx_schema: Option<CustomProtocolRxSchema>,
    pub include_header_crc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTelemetrySource {
    pub source_id: String,
    pub kind: TelemetrySourceKind,
    pub mode: TelemetryParserMode,
    pub enabled: bool,
}

/// Shared per-source telemetry configuration & active stream registry.
pub struct TelemetryRouter {
    global_enabled: AtomicBool,
    global_mode: AtomicU8,
    global_custom_schema: Mutex<Option<CustomProtocolRxSchema>>,
    global_include_header_crc: AtomicBool,
    overrides: Mutex<HashMap<String, PortTelemetryOverride>>,
    active_sources: Mutex<HashMap<String, (String, TelemetrySourceKind)>>,
}

impl Default for TelemetryRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryRouter {
    pub fn new() -> Self {
        Self {
            global_enabled: AtomicBool::new(true),
            global_mode: AtomicU8::new(TelemetryParserMode::Auto as u8),
            global_custom_schema: Mutex::new(None),
            global_include_header_crc: AtomicBool::new(false),
            overrides: Mutex::new(HashMap::new()),
            active_sources: Mutex::new(HashMap::new()),
        }
    }

    pub fn normalize_source_key(source_id: &str) -> String {
        normalize_port_key(source_id)
    }

    pub fn set_global_mode(&self, mode: TelemetryParserMode) {
        self.global_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn global_mode(&self) -> TelemetryParserMode {
        TelemetryParserMode::from_u8(self.global_mode.load(Ordering::Relaxed))
    }

    pub fn set_global_enabled(&self, enabled: bool) {
        self.global_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_global_custom_schema(&self, schema: Option<CustomProtocolRxSchema>) {
        *self
            .global_custom_schema
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = schema;
    }

    pub fn set_global_include_header_crc(&self, include: bool) {
        self.global_include_header_crc
            .store(include, Ordering::Relaxed);
    }

    pub fn set_source_enabled(&self, source_id: &str, enabled: bool) {
        let key = Self::normalize_source_key(source_id);
        self.overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .enabled = Some(enabled);
    }

    pub fn set_source_mode(&self, source_id: &str, mode: TelemetryParserMode) {
        let key = Self::normalize_source_key(source_id);
        self.overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .mode = Some(mode);
    }

    pub fn set_source_custom_schema(
        &self,
        source_id: &str,
        schema: Option<CustomProtocolRxSchema>,
        include_header_crc: bool,
    ) {
        let key = Self::normalize_source_key(source_id);
        let mut guard = self.overrides.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key).or_default();
        entry.custom_rx_schema = Some(schema);
        entry.include_header_crc = Some(include_header_crc);
    }

    pub fn clear_source_override(&self, source_id: &str) {
        let key = Self::normalize_source_key(source_id);
        self.overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    pub fn effective_config(&self, source_id: &str) -> EffectiveTelemetryConfig {
        let key = Self::normalize_source_key(source_id);
        let ov = self
            .overrides
            .lock()
            .ok()
            .and_then(|g| g.get(&key).cloned())
            .unwrap_or_default();
        let enabled = ov
            .enabled
            .unwrap_or_else(|| self.global_enabled.load(Ordering::Relaxed));
        let mode = ov
            .mode
            .unwrap_or_else(|| TelemetryParserMode::from_u8(self.global_mode.load(Ordering::Relaxed)));
        let custom_rx_schema = match ov.custom_rx_schema {
            Some(s) => s,
            None => self
                .global_custom_schema
                .lock()
                .ok()
                .and_then(|g| g.clone()),
        };
        let include_header_crc = ov
            .include_header_crc
            .unwrap_or_else(|| self.global_include_header_crc.load(Ordering::Relaxed));
        EffectiveTelemetryConfig {
            enabled,
            mode,
            custom_rx_schema,
            include_header_crc,
        }
    }

    pub fn register_source(&self, source_id: impl Into<String>, kind: TelemetrySourceKind) {
        let display = source_id.into();
        let key = Self::normalize_source_key(&display);
        self.active_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (display, kind));
    }

    pub fn unregister_source(&self, source_id: &str) {
        let key = Self::normalize_source_key(source_id);
        self.active_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    pub fn active_sources(&self) -> Vec<ActiveTelemetrySource> {
        let snap: Vec<(String, TelemetrySourceKind)> = self
            .active_sources
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        let mut out: Vec<ActiveTelemetrySource> = snap
            .into_iter()
            .map(|(source_id, kind)| {
                let eff = self.effective_config(&source_id);
                ActiveTelemetrySource {
                    source_id,
                    kind,
                    mode: eff.mode,
                    enabled: eff.enabled,
                }
            })
            .collect();
        out.sort_by(|a, b| a.source_id.cmp(&b.source_id));
        out
    }
}

/// Stateful per-connection stream decoder shared across Serial, RTT, TCP, and UDP workers.
#[derive(Default)]
pub struct StreamTelemetryDecoder {
    proto_dec: CustomProtocolStreamDecoder,
    jf_dec: JustFloatStreamDecoder,
    utf8: Utf8StreamCarry,
    line_acc: String,
}

impl StreamTelemetryDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes from any byte-stream or datagram transport and emit `WaveformPoints`.
    ///
    /// Set `flush_datagram_lines = true` for UDP datagrams (which often omit trailing `\n`).
    pub fn feed(
        &mut self,
        source_tag: &str,
        raw_bytes: &[u8],
        fallback_decoded_text: Option<&str>,
        ts: u64,
        cfg: &EffectiveTelemetryConfig,
        events: &EventBus,
        flush_datagram_lines: bool,
    ) {
        if !cfg.enabled || raw_bytes.is_empty() {
            return;
        }

        let mut passthrough_bytes: Option<Vec<u8>> = None;
        if matches!(
            cfg.mode,
            TelemetryParserMode::Auto | TelemetryParserMode::CustomBinary
        ) {
            if let Some(ref schema) = cfg.custom_rx_schema {
                let force = cfg.mode == TelemetryParserMode::CustomBinary;
                if schema.enabled || force {
                    let (cpts, unmatched) = self.proto_dec.feed_extracting_unmatched(
                        raw_bytes,
                        schema,
                        ts,
                        force,
                        cfg.include_header_crc,
                    );
                    if !cpts.is_empty() {
                        events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                            port: source_tag.to_string(),
                            points: cpts,
                        }));
                    }
                    passthrough_bytes = Some(unmatched);
                }
            }
            if cfg.mode == TelemetryParserMode::CustomBinary {
                return;
            }
        }

        let rem_bytes: &[u8] = passthrough_bytes.as_deref().unwrap_or(raw_bytes);
        if rem_bytes.is_empty() {
            return;
        }

        let jf_pts = if matches!(
            cfg.mode,
            TelemetryParserMode::Auto | TelemetryParserMode::JustFloat
        ) {
            self.jf_dec.feed(rem_bytes, ts)
        } else {
            Vec::new()
        };

        if !jf_pts.is_empty() {
            events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                port: source_tag.to_string(),
                points: jf_pts,
            }));
            return;
        }

        if !matches!(
            cfg.mode,
            TelemetryParserMode::Auto | TelemetryParserMode::FireWater
        ) {
            return;
        }

        let owned_text;
        let text_for_lines = if passthrough_bytes.is_some() || fallback_decoded_text.is_none() {
            owned_text = self.utf8.decode(rem_bytes);
            owned_text.as_str()
        } else {
            fallback_decoded_text.unwrap_or("")
        };

        if flush_datagram_lines {
            let mut pts = Vec::new();
            for line in text_for_lines.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    pts.extend(parse_telemetry_line(trimmed, ts));
                }
            }
            if !pts.is_empty() {
                events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                    port: source_tag.to_string(),
                    points: pts,
                }));
            }
            return;
        }

        self.line_acc.push_str(text_for_lines);
        if let Some(last_nl) = self.line_acc.rfind('\n') {
            let mut pts = Vec::new();
            for line in self.line_acc[..last_nl].split('\n') {
                pts.extend(parse_telemetry_line(line, ts));
            }
            let rem_start = last_nl + 1;
            if rem_start < self.line_acc.len() {
                let tail = self.line_acc[rem_start..].to_string();
                self.line_acc.clear();
                self.line_acc.push_str(&tail);
            } else {
                self.line_acc.clear();
            }
            if !pts.is_empty() {
                events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                    port: source_tag.to_string(),
                    points: pts,
                }));
            }
        }
        if self.line_acc.len() > 8192 {
            self.line_acc.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    #[test]
    fn router_enforces_per_source_modes_across_rtt_udp_tcp_and_serial() {
        let router = TelemetryRouter::new();
        let bus = EventBus::new();
        let captured = Arc::new(StdMutex::new(Vec::<WaveformPointsEvent>::new()));
        let cap_ref = Arc::clone(&captured);
        bus.subscribe(move |ev| {
            if let BackendEvent::WaveformPoints(wp) = ev {
                cap_ref.lock().unwrap().push(wp.clone());
            }
        });

        // Set RTT#1 to JustFloat-only and UDP#2 to FireWater-only
        router.set_source_mode("RTT#1", TelemetryParserMode::JustFloat);
        router.set_source_mode("UDP#2", TelemetryParserMode::FireWater);

        let mut rtt_dec = StreamTelemetryDecoder::new();
        let rtt_cfg = router.effective_config("RTT#1");
        // Text line on JustFloat-only RTT must NOT produce ghost channels
        rtt_dec.feed("RTT#1", b"temp:25.5\n", None, 100, &rtt_cfg, &bus, false);
        // Binary JustFloat frames (2 floats + tail 00 00 80 7F):
        // First frame resyncs past the 10-byte text banner; second frame MUST decode cleanly.
        let mut jf = Vec::new();
        jf.extend_from_slice(&12.5f32.to_le_bytes());
        jf.extend_from_slice(&(-3.25f32).to_le_bytes());
        jf.extend_from_slice(&[0x00, 0x00, 0x80, 0x7F]);
        rtt_dec.feed("RTT#1", &jf, None, 110, &rtt_cfg, &bus, false);
        rtt_dec.feed("RTT#1", &jf, None, 115, &rtt_cfg, &bus, false);

        // UDP single datagram without trailing '\n'
        let mut udp_dec = StreamTelemetryDecoder::new();
        let udp_cfg = router.effective_config("UDP#2");
        udp_dec.feed("UDP#2", b"vbus:3.31, ibus:0.42", None, 120, &udp_cfg, &bus, true);

        bus.flush();
        let got = captured.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].port, "RTT#1");
        assert_eq!(got[0].points.len(), 2);
        assert!((got[0].points[0].value - 12.5).abs() < 1e-4);

        assert_eq!(got[1].port, "UDP#2");
        assert_eq!(got[1].points.len(), 2);
        assert_eq!(got[1].points[0].channel, "vbus");
    }
}
