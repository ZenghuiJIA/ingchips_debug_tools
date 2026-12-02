//! Network Stream Manager: TCP Client, TCP Server, and UDP Socket Stream Support.
//! Bridges network streams directly into the unified hardware event pipeline (`serial-rx` & `waveform-points`).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NETWORK_GENERATION: AtomicU64 = AtomicU64::new(1);
fn new_session_id() -> String {
    format!("network-{}-{}-{}", std::process::id(), hil_debug_core::capture::wall_time_ms(), NETWORK_GENERATION.fetch_add(1, Ordering::Relaxed))
}
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

use super::protocol_engine::ProtocolEngine;
use super::serial_manager::{SerialDisconnectPayload, SerialRxPayload, UiBackpressureLimiter, WaveformPointsPayload};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    TcpClient,
    TcpServer,
    UdpSocket,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(name: &str) -> Arc<NetworkSession> {
        Arc::new(NetworkSession {
            session_id: new_session_id(), name: name.into(), mode: NetworkMode::TcpClient,
            host: "127.0.0.1".into(), port: 0, backend: Arc::new(Mutex::new(None)),
            is_running: Arc::new(AtomicBool::new(true)),
        })
    }
    #[test]
    fn stale_network_worker_cannot_notify_replacement() {
        let manager = NetworkManager::new(Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        let old = session("TCP:test");
        let next = session("TCP:test");
        assert_ne!(old.session_id, next.session_id);
        manager.sessions.lock().unwrap().insert(next.name.clone(), next.clone());
        assert!(!NetworkManager::finish_session(&manager.sessions, &old.name, &old.is_running, "old".into(), |_| panic!("stale notification")));
        assert_eq!(manager.list_sessions()[0].session_id, next.session_id);
        let mut called = false;
        assert!(NetworkManager::finish_session(&manager.sessions, &next.name, &next.is_running, "current".into(), |event| {
            assert!(manager.sessions.try_lock().is_err());
            assert_eq!(event.session_id.as_deref(), Some(next.session_id.as_str()));
            called = true;
        }));
        assert!(called);
    }
    #[test]
    fn explicit_network_stop_notifies_once_with_identity() {
        let manager = NetworkManager::new(Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        let current = session("TCP:test");
        manager.sessions.lock().unwrap().insert(current.name.clone(), current.clone());
        let mut events = vec![];
        manager.stop_stream_with_notify(&current.name, |event| events.push(event));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].session_id.as_deref(), Some(current.session_id.as_str()));
        assert!(!NetworkManager::finish_session(&manager.sessions, &current.name, &current.is_running, "late".into(), |_| panic!("duplicate notification")));
    }

    #[test]
    fn udp_reply_requires_peer_and_close_releases_session() {
        let manager = NetworkManager::new(Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let name = "UDP:127.0.0.1:0";
        let backend = Arc::new(Mutex::new(Some(ConnectionBackend::Udp(socket, None))));
        let running = Arc::new(AtomicBool::new(true));
        manager.sessions.lock().unwrap().insert(name.into(), Arc::new(NetworkSession {
            session_id: new_session_id(), name: name.into(), mode: NetworkMode::UdpSocket, host: "127.0.0.1".into(), port: 0,
            backend: Arc::clone(&backend), is_running: Arc::clone(&running),
        }));
        assert!(manager.write_data(name, b"reply").is_err());
        if let Some(ConnectionBackend::Udp(_, remote)) = backend.lock().unwrap().as_mut() {
            *remote = Some(peer.local_addr().unwrap());
        }
        assert_eq!(manager.write_data(name, b"reply").unwrap(), 5);
        let mut bytes = [0; 16];
        let (count, _) = peer.recv_from(&mut bytes).unwrap();
        assert_eq!(&bytes[..count], b"reply");
        manager.stop_stream(name);
        assert!(!running.load(Ordering::SeqCst));
        assert!(manager.list_sessions().is_empty());
        assert!(manager.write_data(name, b"reply").is_err());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkStreamInfo {
    #[serde(default)]
    pub session_id: String,
    pub name: String,
    pub mode: NetworkMode,
    pub host: String,
    pub port: u16,
    pub is_connected: bool,
    pub remote_addr: Option<String>,
}

enum ConnectionBackend {
    Tcp(TcpStream),
    Udp(UdpSocket, Option<std::net::SocketAddr>),
}

pub struct NetworkSession {
    pub session_id: String,
    pub name: String,
    pub mode: NetworkMode,
    pub host: String,
    pub port: u16,
    backend: Arc<Mutex<Option<ConnectionBackend>>>,
    pub is_running: Arc<AtomicBool>,
}

pub struct NetworkManager {
    lifecycle: Mutex<()>,
    sessions: Arc<Mutex<HashMap<String, Arc<NetworkSession>>>>,
    protocol_engine: Arc<Mutex<Option<ProtocolEngine>>>,
    waveform_source: Arc<Mutex<Option<String>>>,
}

impl NetworkManager {
    pub fn new(
        protocol_engine: Arc<Mutex<Option<ProtocolEngine>>>,
        waveform_source: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            lifecycle: Mutex::new(()),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            protocol_engine,
            waveform_source,
        }
    }

    /// List active network sessions
    pub fn list_sessions(&self) -> Vec<NetworkStreamInfo> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .values()
            .map(|s| {
                let is_connected = s.is_running.load(Ordering::Relaxed) && s.backend.lock().unwrap().is_some();
                let remote_addr = if let Ok(guard) = s.backend.lock() {
                    match guard.as_ref() {
                        Some(ConnectionBackend::Tcp(stream)) => stream.peer_addr().ok().map(|a| a.to_string()),
                        Some(ConnectionBackend::Udp(_, addr)) => addr.map(|a| a.to_string()),
                        None => None,
                    }
                } else {
                    None
                };

                NetworkStreamInfo {
                    session_id: s.session_id.clone(),
                    name: s.name.clone(),
                    mode: s.mode.clone(),
                    host: s.host.clone(),
                    port: s.port,
                    is_connected,
                    remote_addr,
                }
            })
            .collect()
    }

    /// Connect or listen to a network stream
    pub fn start_stream(
        &self, app: AppHandle, name: String, mode: NetworkMode, host: String, port: u16,
    ) -> Result<(), String> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        use std::net::ToSocketAddrs;
        if self.sessions.lock().unwrap().contains_key(&name) {
            return Err("网络会话已存在，请先关闭".into());
        }
        let addr = format!("{}:{}", host, port);
        // Establish/bind first. A successful invoke never hides a connection failure.
        let mut listener = None;
        let initial = match mode {
            NetworkMode::TcpClient => {
                let peer = addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("无效网络地址")?;
                let stream = TcpStream::connect_timeout(&peer, Duration::from_secs(3)).map_err(|e| e.to_string())?;
                stream.set_read_timeout(Some(Duration::from_millis(50))).map_err(|e| e.to_string())?;
                stream.set_write_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                Some(ConnectionBackend::Tcp(stream))
            }
            NetworkMode::TcpServer => {
                let tcp = TcpListener::bind(&addr).map_err(|e| e.to_string())?;
                tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
                listener = Some(tcp);
                None
            }
            NetworkMode::UdpSocket => {
                let socket = UdpSocket::bind(&addr).map_err(|e| e.to_string())?;
                socket.set_read_timeout(Some(Duration::from_millis(50))).map_err(|e| e.to_string())?;
                socket.set_write_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                Some(ConnectionBackend::Udp(socket, None))
            }
        };
        let is_running = Arc::new(AtomicBool::new(true));
        let backend = Arc::new(Mutex::new(initial));
        let session_id = new_session_id();
        let session = Arc::new(NetworkSession {
            session_id: session_id.clone(), name: name.clone(), mode: mode.clone(), host, port,
            backend: Arc::clone(&backend), is_running: Arc::clone(&is_running),
        });
        self.sessions.lock().unwrap().insert(name.clone(), session);
        {
            let mut source = self.waveform_source.lock().unwrap();
            if source.is_none() { *source = Some(name.clone()); }
        }
        let engine = Arc::clone(&self.protocol_engine);
        let source = Arc::clone(&self.waveform_source);
        let sessions = Arc::clone(&self.sessions);
        std::thread::spawn(move || {
            let result: Result<(), String> = (|| {
                if let Some(listener) = listener {
                    while is_running.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                stream.set_read_timeout(Some(Duration::from_millis(50))).map_err(|e| e.to_string())?;
                                stream.set_write_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                                let reader = stream.try_clone().map_err(|e| e.to_string())?;
                                *backend.lock().unwrap() = Some(ConnectionBackend::Tcp(stream));
                                let _ = app.emit("network-state", &name);
                                Self::run_tcp_read_loop(app.clone(), reader, name.clone(), session_id.clone(), Arc::clone(&is_running), Arc::clone(&engine), Arc::clone(&source), true);
                                *backend.lock().unwrap() = None;
                                let _ = app.emit("network-state", &name);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                            Err(e) => return Err(e.to_string()),
                        }
                    }
                } else {
                    let cloned = {
                        let guard = backend.lock().unwrap();
                        match guard.as_ref() {
                            Some(ConnectionBackend::Tcp(stream)) => Some((Some(stream.try_clone().map_err(|e| e.to_string())?), None)),
                            Some(ConnectionBackend::Udp(socket, _)) => Some((None, Some(socket.try_clone().map_err(|e| e.to_string())?))),
                            None => None,
                        }
                    };
                    if let Some((tcp, udp)) = cloned {
                        if let Some(stream) = tcp {
                            Self::run_tcp_read_loop(app.clone(), stream, name.clone(), session_id.clone(), Arc::clone(&is_running), engine, source, false);
                        } else if let Some(socket) = udp {
                            Self::run_udp_read_loop(app.clone(), socket, name.clone(), session_id.clone(), Arc::clone(&is_running), engine, source, Arc::clone(&backend));
                        }
                    }
                }
                Ok(())
            })();
            is_running.store(false, Ordering::SeqCst);
            *backend.lock().unwrap() = None;
            Self::finish_session(&sessions, &name, &is_running, result.err().unwrap_or_else(|| "网络连接已关闭".into()), |payload| {
                let _ = app.emit("serial-disconnected", payload);
                let _ = app.emit("network-state", &name);
            });
        });
        Ok(())
    }

    /// Read loop for TCP connection
    fn run_tcp_read_loop(
        app: AppHandle,
        mut stream: TcpStream,
        stream_name: String,
        session_id: String,
        is_running: Arc<AtomicBool>,
        engine_arc: Arc<Mutex<Option<ProtocolEngine>>>,
        waveform_source_arc: Arc<Mutex<Option<String>>>,
        keep_listening: bool,
    ) {
        let mut read_buf = [0u8; 4096];
        let mut batch_buffer: Vec<u8> = Vec::with_capacity(8192);
        let mut ui_limiter = UiBackpressureLimiter::new(64 * 1024, 512 * 1024);
        let mut last_flush = Instant::now();

        while is_running.load(Ordering::Relaxed) {
            match stream.read(&mut read_buf) {
                Ok(n) if n > 0 => {
                    let incoming = &read_buf[..n];

                    // Check if current network stream is selected as waveform data source
                    let is_active_wf_source = {
                        let wf_guard = waveform_source_arc.lock().unwrap();
                        wf_guard.as_ref().map(|s| s == &stream_name).unwrap_or(true)
                    };

                    if is_active_wf_source {
                        let mut parsed_points = Vec::new();
                        {
                            if let Ok(mut engine_opt) = engine_arc.lock() {
                                if let Some(engine) = engine_opt.as_mut() {
                                    parsed_points = engine.parse_chunk(incoming);
                                }
                            }
                        }
                        if !parsed_points.is_empty() {
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64;
                            let points_payload = WaveformPointsPayload {
                                session_id: Some(session_id.clone()),
                                port: stream_name.clone(),
                                points: parsed_points,
                                timestamp_ms: now_ms,
                            };
                            let _ = app.emit("waveform-points", points_payload);
                        }
                    }

                    if batch_buffer.len() < 64 * 1024 {
                        let room = (64usize * 1024).saturating_sub(batch_buffer.len());
                        batch_buffer.extend_from_slice(&incoming[..incoming.len().min(room)]);
                    }
                }
                Ok(_) => {
                    // Connection closed by remote peer
                    println!("[NetworkManager] Remote closed stream {}", stream_name);
                    break;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    break;
                }
            }

            let should_flush = !batch_buffer.is_empty()
                && (batch_buffer.len() >= 8192 || last_flush.elapsed() >= Duration::from_millis(25));

            if should_flush {
                let raw = std::mem::take(&mut batch_buffer);
                let ui_len = ui_limiter.admit(raw.len());
                if ui_len > 0 {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let payload = SerialRxPayload {
                        session_id: Some(session_id.clone()),
                        port: stream_name.clone(),
                        data: raw[..ui_len].into(),
                        timestamp_ms: now_ms,
                    };
                    let _ = app.emit("serial-rx", payload);
                }
                last_flush = Instant::now();
            }

            std::thread::sleep(Duration::from_millis(2));
        }

        if !batch_buffer.is_empty() {
            let ui_len = ui_limiter.admit(batch_buffer.len());
            if ui_len > 0 {
                let _ = app.emit("serial-rx", SerialRxPayload {
                    session_id: Some(session_id.clone()),
                    port: stream_name, data: batch_buffer[..ui_len].into(),
                    timestamp_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
                });
            }
        }
        if !keep_listening { is_running.store(false, Ordering::SeqCst); }
    }

    /// Read loop for UDP socket
    fn run_udp_read_loop(
        app: AppHandle,
        socket: UdpSocket,
        stream_name: String,
        session_id: String,
        is_running: Arc<AtomicBool>,
        engine_arc: Arc<Mutex<Option<ProtocolEngine>>>,
        waveform_source_arc: Arc<Mutex<Option<String>>>,
        backend: Arc<Mutex<Option<ConnectionBackend>>>,
    ) {
        let mut read_buf = [0u8; 4096];
        let mut batch_buffer: Vec<u8> = Vec::with_capacity(8192);
        let mut ui_limiter = UiBackpressureLimiter::new(64 * 1024, 512 * 1024);
        let mut last_flush = Instant::now();

        while is_running.load(Ordering::Relaxed) {
            match socket.recv_from(&mut read_buf) {
                Ok((n, src)) if n > 0 => {
                    if let Some(ConnectionBackend::Udp(_, peer)) = backend.lock().unwrap().as_mut() { *peer = Some(src); }
                    let incoming = &read_buf[..n];

                    let is_active_wf_source = {
                        let wf_guard = waveform_source_arc.lock().unwrap();
                        wf_guard.as_ref().map(|s| s == &stream_name).unwrap_or(true)
                    };

                    if is_active_wf_source {
                        let mut parsed_points = Vec::new();
                        {
                            if let Ok(mut engine_opt) = engine_arc.lock() {
                                if let Some(engine) = engine_opt.as_mut() {
                                    parsed_points = engine.parse_chunk(incoming);
                                }
                            }
                        }
                        if !parsed_points.is_empty() {
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64;
                            let points_payload = WaveformPointsPayload {
                                session_id: Some(session_id.clone()),
                                port: stream_name.clone(),
                                points: parsed_points,
                                timestamp_ms: now_ms,
                            };
                            let _ = app.emit("waveform-points", points_payload);
                        }
                    }

                    if batch_buffer.len() < 64 * 1024 {
                        let room = (64usize * 1024).saturating_sub(batch_buffer.len());
                        batch_buffer.extend_from_slice(&incoming[..incoming.len().min(room)]);
                    }
                }
                Ok(_) => {}
                Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    break;
                }
            }

            let should_flush = !batch_buffer.is_empty()
                && (batch_buffer.len() >= 8192 || last_flush.elapsed() >= Duration::from_millis(25));

            if should_flush {
                let raw = std::mem::take(&mut batch_buffer);
                let ui_len = ui_limiter.admit(raw.len());
                if ui_len > 0 {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let payload = SerialRxPayload {
                        session_id: Some(session_id.clone()),
                        port: stream_name.clone(),
                        data: raw[..ui_len].into(),
                        timestamp_ms: now_ms,
                    };
                    let _ = app.emit("serial-rx", payload);
                }
                last_flush = Instant::now();
            }

            std::thread::sleep(Duration::from_millis(2));
        }

        is_running.store(false, Ordering::SeqCst);
    }

    /// Write data to an active network stream without holding map/backend locks across blocking I/O.
    pub fn write_data(&self, name: &str, data: &[u8]) -> Result<usize, String> {
        let session = {
            let sessions = self.sessions.lock().unwrap();
            sessions.get(name).cloned().ok_or_else(|| format!("网络数据流 {} 未找到", name))?
        };

        enum WriteTarget {
            Tcp(TcpStream),
            Udp(UdpSocket, std::net::SocketAddr),
        }

        let target = {
            let b_guard = session.backend.lock().unwrap();
            match b_guard.as_ref() {
                Some(ConnectionBackend::Tcp(stream)) => {
                    WriteTarget::Tcp(stream.try_clone().map_err(|e| format!("TCP clone failed: {}", e))?)
                }
                Some(ConnectionBackend::Udp(socket, remote_opt)) => {
                    let remote = remote_opt.ok_or_else(|| {
                        "UDP 尚未收到对端数据；请先让对端向本地监听地址发送一个数据报，再回复该对端".to_string()
                    })?;
                    WriteTarget::Udp(socket.try_clone().map_err(|e| format!("UDP clone failed: {}", e))?, remote)
                }
                None => return Err(format!("网络连接 {} 未建立", name)),
            }
        };

        match target {
            WriteTarget::Tcp(mut stream) => {
                for chunk in data.chunks(16 * 1024) {
                    if !session.is_running.load(Ordering::Relaxed) {
                        return Err("TCP 连接已关闭，发送中止".into());
                    }
                    stream.write_all(chunk).map_err(|e| format!("TCP Write failed: {}", e))?;
                }
                stream.flush().map_err(|e| format!("TCP Flush failed: {}", e))?;
                Ok(data.len())
            }
            WriteTarget::Udp(socket, target_addr) => {
                socket.send_to(data, target_addr).map_err(|e| format!("UDP Send failed: {}", e))
            }
        }
    }

    fn finish_session(sessions: &Mutex<HashMap<String, Arc<NetworkSession>>>, name: &str, running: &Arc<AtomicBool>, reason: String, notify: impl FnOnce(SerialDisconnectPayload)) -> bool {
        let mut sessions = sessions.lock().unwrap();
        let Some(session) = sessions.get(name) else { return false; };
        if !Arc::ptr_eq(&session.is_running, running) { return false; }
        let session_id = session.session_id.clone();
        sessions.remove(name);
        // Keep the map locked until the event is enqueued, before a new open.
        notify(SerialDisconnectPayload { session_id: Some(session_id), port: name.into(), reason });
        true
    }

    /// Stop and close all active network streams without GUI notifications.
    pub fn stop_all(&self) {
        let names: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for name in names {
            self.stop_stream(&name);
        }
    }

    /// Stop and close a network stream without a GUI notification.
    pub fn stop_stream(&self, name: &str) {
        self.stop_stream_with_notify(name, |_| {});
    }

    pub fn stop_stream_and_notify(&self, app: &AppHandle, name: &str) {
        self.stop_stream_with_notify(name, |payload| {
            let _ = app.emit("serial-disconnected", payload);
            let _ = app.emit("network-state", name);
        });
    }

    fn stop_stream_with_notify(&self, name: &str, notify: impl FnOnce(SerialDisconnectPayload)) {
        let _lifecycle = self.lifecycle.lock().unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(s) = sessions.remove(name) {
            s.is_running.store(false, Ordering::SeqCst);
            *s.backend.lock().unwrap() = None;
            notify(SerialDisconnectPayload { session_id: Some(s.session_id.clone()), port: name.into(), reason: "连接已关闭".into() });
        }
        let mut source = self.waveform_source.lock().unwrap();
        if source.as_deref() == Some(name) { *source = None; }
    }
}
