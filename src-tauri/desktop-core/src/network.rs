use crate::event_bus::{BackendEvent, EventBus, WaveformPointsEvent};
use crate::serial::{parse_telemetry_line, JustFloatStreamDecoder, Utf8StreamCarry};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_TX_QUEUE: usize = 256;
const MAX_LINE_ACC_BYTES: usize = 8192;

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkTransportKind {
    TcpClient,
    TcpServer,
    Udp,
}

#[derive(Debug, Clone)]
pub struct NetworkSessionConfig {
    pub kind: NetworkTransportKind,
    /// For TcpClient: remote `host:port`.
    /// For TcpServer: local listen `host:port`.
    /// For Udp: local bind `host:port` (or empty to auto-bind ephemeral port).
    pub endpoint: String,
    /// For Udp: optional remote destination `host:port` (never overwritten by incoming datagrams).
    pub udp_target: Option<String>,
}

#[derive(Debug, Clone)]
pub enum NetworkSessionEvent {
    Status {
        connected: bool,
        peer_count: usize,
        message: String,
    },
    Error(String),
    Rx {
        peer: Option<String>,
        text: String,
        raw: Vec<u8>,
        timestamp_ms: u64,
    },
}

enum NetworkTxCommand {
    Send {
        data: Vec<u8>,
        peer_filter: Option<String>,
    },
    KickPeer(String),
}

struct NetworkSessionHandle {
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    peer_count: Arc<AtomicUsize>,
    peers: Arc<Mutex<Vec<String>>>,
    tx: SyncSender<NetworkTxCommand>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub struct NetworkService {
    events: EventBus,
    next_id: AtomicU64,
    sessions: Arc<Mutex<HashMap<u64, Arc<NetworkSessionHandle>>>>,
}

impl NetworkService {
    pub fn new(events: EventBus) -> Self {
        Self {
            events,
            next_id: AtomicU64::new(1),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn start_session(
        &self,
        cfg: NetworkSessionConfig,
        tag: String,
        on_event: Arc<dyn Fn(NetworkSessionEvent) + Send + Sync>,
    ) -> Result<u64, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(AtomicBool::new(false));
        let peer_count = Arc::new(AtomicUsize::new(0));
        let peers = Arc::new(Mutex::new(Vec::<String>::new()));
        let (tx, rx) = mpsc::sync_channel::<NetworkTxCommand>(MAX_TX_QUEUE);

        let stop_bg = Arc::clone(&stop);
        let conn_bg = Arc::clone(&connected);
        let peers_cnt_bg = Arc::clone(&peer_count);
        let peers_list_bg = Arc::clone(&peers);
        let events_bg = self.events.clone();
        let sessions_bg = Arc::clone(&self.sessions);

        let worker = std::thread::Builder::new()
            .name(format!("hil-net-{}", id))
            .spawn(move || {
                run_network_worker(
                    cfg,
                    tag,
                    stop_bg,
                    conn_bg,
                    peers_cnt_bg,
                    peers_list_bg,
                    rx,
                    events_bg,
                    on_event,
                );
                // Auto-reap finished handle so naturally-ended sessions never leak handles or JoinHandles
                sessions_bg.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            })
            .map_err(|e| format!("无法启动网络会话线程: {}", e))?;

        let handle = Arc::new(NetworkSessionHandle {
            stop,
            connected,
            peer_count,
            peers,
            tx,
            worker: Mutex::new(Some(worker)),
        });
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, handle);
        Ok(id)
    }

    pub fn send(&self, session_id: u64, data: Vec<u8>) -> Result<(), String> {
        self.send_to_peer(session_id, None, data)
    }

    pub fn send_to_peer(
        &self,
        session_id: u64,
        peer_filter: Option<String>,
        data: Vec<u8>,
    ) -> Result<(), String> {
        let handle = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session_id)
            .cloned()
            .ok_or_else(|| format!("网络会话 #{} 不存在或已关闭", session_id))?;
        if handle.stop.load(Ordering::Acquire) {
            return Err("网络会话正在关闭".into());
        }
        handle
            .tx
            .try_send(NetworkTxCommand::Send { data, peer_filter })
            .map_err(|e| match e {
                TrySendError::Full(_) => "网络发送队列已满（对端接收过慢，已背压保护）".into(),
                TrySendError::Disconnected(_) => "网络发送通道已断开".into(),
            })
    }

    pub fn kick_peer(&self, session_id: u64, peer: String) -> Result<(), String> {
        let handle = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session_id)
            .cloned()
            .ok_or_else(|| format!("网络会话 #{} 不存在或已关闭", session_id))?;
        handle
            .tx
            .try_send(NetworkTxCommand::KickPeer(peer))
            .map_err(|_| "网络控制通道已满或已断开".into())
    }

    pub fn list_peers(&self, session_id: u64) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session_id)
            .map(|h| h.peers.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or_default()
    }

    pub fn stop_session(&self, session_id: u64) {
        let handle = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
        if let Some(h) = handle {
            h.stop.store(true, Ordering::Release);
            h.connected.store(false, Ordering::Release);
            h.peer_count.store(0, Ordering::Release);
            h.peers.lock().unwrap_or_else(|e| e.into_inner()).clear();
            if let Some(w) = h.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = std::thread::spawn(move || {
                    let _ = w.join();
                });
            }
        }
    }

    pub fn stop_all(&self) {
        let handles: Vec<Arc<NetworkSessionHandle>> = {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, v)| v).collect()
        };
        for h in &handles {
            h.stop.store(true, Ordering::Release);
            h.connected.store(false, Ordering::Release);
            h.peer_count.store(0, Ordering::Release);
            h.peers.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        for h in handles {
            if let Some(w) = h.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = w.join();
            }
        }
    }

    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|h| h.connected.load(Ordering::Relaxed))
            .count()
    }

    pub fn peer_count(&self, session_id: u64) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session_id)
            .map(|h| h.peer_count.load(Ordering::Relaxed))
            .unwrap_or(0)
    }
}

fn write_all_nonblocking_with_timeout(
    stream: &mut TcpStream,
    data: &[u8],
    timeout: Duration,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut written = 0usize;
    while written < data.len() {
        if stop.load(Ordering::Acquire) {
            return Err(std::io::Error::new(ErrorKind::Interrupted, "session stopping"));
        }
        match stream.write(&data[written..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "remote closed during write",
                ));
            }
            Ok(n) => written += n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(ErrorKind::TimedOut, "TCP write timed out"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn emit_binary_telemetry(
    jf: &mut JustFloatStreamDecoder,
    raw: &[u8],
    source_tag: &str,
    ts: u64,
    events: &EventBus,
) {
    let pts = jf.feed(raw, ts);
    if !pts.is_empty() {
        events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
            port: source_tag.to_string(),
            points: pts,
        }));
    }
}

fn emit_telemetry_lines(
    line_acc: &mut String,
    text: &str,
    source_tag: &str,
    ts: u64,
    events: &EventBus,
) {
    line_acc.push_str(text);
    while let Some(nl) = line_acc.find('\n') {
        let line: String = line_acc.drain(..=nl).collect();
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let pts = parse_telemetry_line(trimmed, ts);
            if !pts.is_empty() {
                events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                    port: source_tag.to_string(),
                    points: pts,
                }));
            }
        }
    }
    if line_acc.len() > MAX_LINE_ACC_BYTES {
        let keep_from = line_acc.len() - 1024;
        let mut idx = keep_from;
        while idx < line_acc.len() && !line_acc.is_char_boundary(idx) {
            idx += 1;
        }
        line_acc.drain(..idx);
    }
}

fn resolve_addr_matching(endpoint: &str, prefer_ipv6: Option<bool>) -> Result<SocketAddr, String> {
    if let Ok(sa) = endpoint.parse::<SocketAddr>() {
        return Ok(sa);
    }
    let addrs: Vec<SocketAddr> = endpoint
        .to_socket_addrs()
        .map_err(|e| format!("无法解析地址 `{}`: {}", endpoint, e))?
        .collect();
    if let Some(want_v6) = prefer_ipv6 {
        if let Some(matched) = addrs.iter().find(|a| a.is_ipv6() == want_v6) {
            return Ok(*matched);
        }
    }
    addrs
        .into_iter()
        .next()
        .ok_or_else(|| format!("地址 `{}` 未解析到有效 IP", endpoint))
}

#[allow(clippy::too_many_arguments)]
fn run_network_worker(
    cfg: NetworkSessionConfig,
    tag: String,
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    peer_count: Arc<AtomicUsize>,
    peers_list: Arc<Mutex<Vec<String>>>,
    rx: mpsc::Receiver<NetworkTxCommand>,
    events: EventBus,
    on_event: Arc<dyn Fn(NetworkSessionEvent) + Send + Sync>,
) {
    match cfg.kind {
        NetworkTransportKind::TcpClient => {
            let target = match resolve_addr_matching(cfg.endpoint.trim(), None) {
                Ok(a) => a,
                Err(e) => {
                    on_event(NetworkSessionEvent::Error(e));
                    on_event(NetworkSessionEvent::Status {
                        connected: false,
                        peer_count: 0,
                        message: "TCP Client 启动失败".into(),
                    });
                    return;
                }
            };
            match TcpStream::connect_timeout(&target, Duration::from_secs(5)) {
                Ok(mut stream) => {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(40)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                    let _ = stream.set_nodelay(true);
                    connected.store(true, Ordering::Release);
                    peer_count.store(1, Ordering::Release);
                    *peers_list.lock().unwrap_or_else(|e| e.into_inner()) = vec![target.to_string()];
                    on_event(NetworkSessionEvent::Status {
                        connected: true,
                        peer_count: 1,
                        message: format!("TCP Client 已连接 {}", target),
                    });
                    let mut buf = [0u8; 4096];
                    let mut utf8 = Utf8StreamCarry::default();
                    let mut line_acc = String::new();
                    let mut jf = JustFloatStreamDecoder::default();
                    while !stop.load(Ordering::Acquire) {
                        while let Ok(cmd) = rx.try_recv() {
                            if let NetworkTxCommand::Send { data, .. } = cmd {
                                if let Err(e) = stream.write_all(&data) {
                                    on_event(NetworkSessionEvent::Error(format!("TCP 发送失败: {}", e)));
                                    stop.store(true, Ordering::Release);
                                    break;
                                }
                            }
                        }
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        match stream.read(&mut buf) {
                            Ok(0) => {
                                on_event(NetworkSessionEvent::Status {
                                    connected: false,
                                    peer_count: 0,
                                    message: format!("TCP 远端 {} 已关闭连接", target),
                                });
                                break;
                            }
                            Ok(n) => {
                                let raw = buf[..n].to_vec();
                                let text = utf8.decode(&raw);
                                let ts = now_ms_u64();
                                emit_telemetry_lines(&mut line_acc, &text, &tag, ts, &events);
                                emit_binary_telemetry(&mut jf, &raw, &tag, ts, &events);
                                on_event(NetworkSessionEvent::Rx {
                                    peer: Some(target.to_string()),
                                    text,
                                    raw,
                                    timestamp_ms: ts,
                                });
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                                ) => {}
                            Err(e) => {
                                on_event(NetworkSessionEvent::Error(format!("TCP 读取错误: {}", e)));
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    on_event(NetworkSessionEvent::Error(format!(
                        "TCP 连接 {} 失败: {}",
                        target, e
                    )));
                }
            }
        }
        NetworkTransportKind::TcpServer => {
            let bind_str = cfg.endpoint.trim();
            match TcpListener::bind(bind_str) {
                Ok(listener) => {
                    let local_str = listener
                        .local_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|_| bind_str.to_string());
                    let _ = listener.set_nonblocking(true);
                    connected.store(true, Ordering::Release);
                    peer_count.store(0, Ordering::Release);
                    on_event(NetworkSessionEvent::Status {
                        connected: true,
                        peer_count: 0,
                        message: format!("TCP Server 正在监听 {} (支持多客户端并发)", local_str),
                    });
                    struct ClientConn {
                        peer_str: String,
                        stream: TcpStream,
                        utf8: Utf8StreamCarry,
                        line_acc: String,
                        jf: JustFloatStreamDecoder,
                    }
                    let mut clients: Vec<ClientConn> = Vec::new();
                    let sync_peers = |clients: &[ClientConn],
                                      peer_count: &Arc<AtomicUsize>,
                                      peers_list: &Arc<Mutex<Vec<String>>>| {
                        peer_count.store(clients.len(), Ordering::Release);
                        *peers_list.lock().unwrap_or_else(|e| e.into_inner()) =
                            clients.iter().map(|c| c.peer_str.clone()).collect();
                    };
                    let mut buf = [0u8; 4096];
                    while !stop.load(Ordering::Acquire) {
                        // Accept all pending incoming clients
                        loop {
                            match listener.accept() {
                                Ok((stream, peer)) => {
                                    let _ = stream.set_nonblocking(true);
                                    let _ = stream.set_nodelay(true);
                                    let peer_str = peer.to_string();
                                    clients.push(ClientConn {
                                        peer_str: peer_str.clone(),
                                        stream,
                                        utf8: Utf8StreamCarry::default(),
                                        line_acc: String::new(),
                                        jf: JustFloatStreamDecoder::default(),
                                    });
                                    sync_peers(&clients, &peer_count, &peers_list);
                                    let cnt = clients.len();
                                    on_event(NetworkSessionEvent::Status {
                                        connected: true,
                                        peer_count: cnt,
                                        message: format!("TCP 客户端已接入: {} (当前 {} 个在线)", peer_str, cnt),
                                    });
                                }
                                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                                Err(e) => {
                                    on_event(NetworkSessionEvent::Error(format!("TCP accept 错误: {}", e)));
                                    break;
                                }
                            }
                        }

                        // Drain outgoing TX / control queue (broadcast, targeted unicast, or kick)
                        while let Ok(cmd) = rx.try_recv() {
                            match cmd {
                                NetworkTxCommand::KickPeer(target_peer) => {
                                    if let Some(pos) = clients.iter().position(|c| c.peer_str == target_peer) {
                                        let removed = clients.remove(pos);
                                        sync_peers(&clients, &peer_count, &peers_list);
                                        on_event(NetworkSessionEvent::Status {
                                            connected: true,
                                            peer_count: clients.len(),
                                            message: format!("已主动断开客户端 {} (剩余 {} 个)", removed.peer_str, clients.len()),
                                        });
                                    }
                                }
                                NetworkTxCommand::Send { data, peer_filter } => {
                                    if clients.is_empty() {
                                        on_event(NetworkSessionEvent::Error(
                                            "TCP Server 当前没有已连接的客户端，无法发送".into(),
                                        ));
                                        continue;
                                    }
                                    let mut matched_any = false;
                                    let mut dead_indices = Vec::new();
                                    for (idx, c) in clients.iter_mut().enumerate() {
                                        if let Some(ref filter) = peer_filter {
                                            if &c.peer_str != filter {
                                                continue;
                                            }
                                        }
                                        matched_any = true;
                                        if let Err(e) = write_all_nonblocking_with_timeout(
                                            &mut c.stream,
                                            &data,
                                            Duration::from_secs(2),
                                            &stop,
                                        ) {
                                            on_event(NetworkSessionEvent::Error(format!(
                                                "向客户端 {} 发送失败: {}",
                                                c.peer_str, e
                                            )));
                                            dead_indices.push(idx);
                                        }
                                    }
                                    if !matched_any {
                                        if let Some(f) = peer_filter {
                                            on_event(NetworkSessionEvent::Error(format!(
                                                "指定目标客户端 {} 已离线，未发送数据",
                                                f
                                            )));
                                        }
                                    }
                                    for idx in dead_indices.into_iter().rev() {
                                        let removed = clients.remove(idx);
                                        sync_peers(&clients, &peer_count, &peers_list);
                                        on_event(NetworkSessionEvent::Status {
                                            connected: true,
                                            peer_count: clients.len(),
                                            message: format!("客户端 {} 已断开 (剩余 {} 个)", removed.peer_str, clients.len()),
                                        });
                                    }
                                }
                            }
                        }

                        // Poll all clients for RX
                        let mut any_rx = false;
                        let mut dead_indices = Vec::new();
                        for (idx, c) in clients.iter_mut().enumerate() {
                            match c.stream.read(&mut buf) {
                                Ok(0) => {
                                    dead_indices.push(idx);
                                }
                                Ok(n) => {
                                    any_rx = true;
                                    let raw = buf[..n].to_vec();
                                    let text = c.utf8.decode(&raw);
                                    let ts = now_ms_u64();
                                    emit_telemetry_lines(&mut c.line_acc, &text, &tag, ts, &events);
                                    emit_binary_telemetry(&mut c.jf, &raw, &tag, ts, &events);
                                    on_event(NetworkSessionEvent::Rx {
                                        peer: Some(c.peer_str.clone()),
                                        text,
                                        raw,
                                        timestamp_ms: ts,
                                    });
                                }
                                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                                Err(e) => {
                                    on_event(NetworkSessionEvent::Error(format!(
                                        "客户端 {} 读取错误: {}",
                                        c.peer_str, e
                                    )));
                                    dead_indices.push(idx);
                                }
                            }
                        }
                        for idx in dead_indices.into_iter().rev() {
                            let removed = clients.remove(idx);
                            sync_peers(&clients, &peer_count, &peers_list);
                            on_event(NetworkSessionEvent::Status {
                                connected: true,
                                peer_count: clients.len(),
                                message: format!("客户端 {} 已断开 (剩余 {} 个)", removed.peer_str, clients.len()),
                            });
                        }
                        if !any_rx {
                            std::thread::sleep(Duration::from_millis(12));
                        }
                    }
                }
                Err(e) => {
                    on_event(NetworkSessionEvent::Error(format!(
                        "TCP Server 绑定 {} 失败: {}",
                        bind_str, e
                    )));
                }
            }
        }
        NetworkTransportKind::Udp => {
            let bind_raw = cfg.endpoint.trim();
            let prefer_v6 = if bind_raw.starts_with('[') { Some(true) } else if !bind_raw.is_empty() { Some(false) } else { None };
            let configured_target: Option<SocketAddr> = match cfg
                .udp_target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(t) => match resolve_addr_matching(t, prefer_v6) {
                    Ok(sa) => Some(sa),
                    Err(e) => {
                        on_event(NetworkSessionEvent::Error(e));
                        on_event(NetworkSessionEvent::Status {
                            connected: false,
                            peer_count: 0,
                            message: "UDP 目标地址解析失败".into(),
                        });
                        return;
                    }
                },
                None => None,
            };

            let bind_str = {
                if bind_raw.is_empty() {
                    if configured_target.map(|a| a.is_ipv6()).unwrap_or(false) {
                        "[::]:0".to_string()
                    } else {
                        "0.0.0.0:0".to_string()
                    }
                } else {
                    bind_raw.to_string()
                }
            };

            match UdpSocket::bind(&bind_str) {
                Ok(sock) => {
                    let local_sa = sock.local_addr().ok();
                    let sock_v6 = local_sa.map(|a| a.is_ipv6());
                    let local_str = local_sa
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| bind_str.clone());
                    let _ = sock.set_read_timeout(Some(Duration::from_millis(40)));
                    let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
                    let _ = sock.set_broadcast(true);
                    connected.store(true, Ordering::Release);
                    peer_count.store(if configured_target.is_some() { 1 } else { 0 }, Ordering::Release);
                    on_event(NetworkSessionEvent::Status {
                        connected: true,
                        peer_count: if configured_target.is_some() { 1 } else { 0 },
                        message: match configured_target {
                            Some(t) => format!("UDP 已绑定 {} → 目标 {}", local_str, t),
                            None => format!("UDP 监听模式已绑定 {} (回复最近对端)", local_str),
                        },
                    });
                    let mut buf = vec![0u8; 65536];
                    let mut last_peer: Option<SocketAddr> = None;
                    let mut jf = JustFloatStreamDecoder::default();
                    while !stop.load(Ordering::Acquire) {
                        while let Ok(cmd) = rx.try_recv() {
                            if let NetworkTxCommand::Send { data, peer_filter } = cmd {
                                let dest = if let Some(ref pf) = peer_filter {
                                    resolve_addr_matching(pf, sock_v6).ok()
                                } else {
                                    configured_target.or(last_peer)
                                };
                                if let Some(d) = dest {
                                    if let Err(e) = sock.send_to(&data, d) {
                                        on_event(NetworkSessionEvent::Error(format!(
                                            "UDP 发送至 {} 失败: {}",
                                            d, e
                                        )));
                                    }
                                } else {
                                    on_event(NetworkSessionEvent::Error(
                                        "UDP 未配置目标地址且尚未收到远端数据报，无法确定发送目标".into(),
                                    ));
                                }
                            }
                        }
                        match sock.recv_from(&mut buf) {
                            Ok((n, peer)) if n > 0 => {
                                if last_peer != Some(peer) {
                                    last_peer = Some(peer);
                                    if configured_target.is_none() {
                                        peer_count.store(1, Ordering::Release);
                                    }
                                }
                                let raw = buf[..n].to_vec();
                                let text = String::from_utf8_lossy(&raw).to_string();
                                let ts = now_ms_u64();
                                // Parse single-datagram UDP telemetry even without trailing '\n'
                                for line in text.lines() {
                                    let trimmed = line.trim();
                                    if !trimmed.is_empty() {
                                        let pts = parse_telemetry_line(trimmed, ts);
                                        if !pts.is_empty() {
                                            events.emit(BackendEvent::WaveformPoints(WaveformPointsEvent {
                                                port: tag.clone(),
                                                points: pts,
                                            }));
                                        }
                                    }
                                }
                                emit_binary_telemetry(&mut jf, &raw, &tag, ts, &events);
                                on_event(NetworkSessionEvent::Rx {
                                    peer: Some(peer.to_string()),
                                    text,
                                    raw,
                                    timestamp_ms: ts,
                                });
                            }
                            Ok(_) => {}
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::WouldBlock
                                        | ErrorKind::TimedOut
                                        | ErrorKind::Interrupted
                                        | ErrorKind::ConnectionReset
                                ) => {}
                            Err(e) => {
                                on_event(NetworkSessionEvent::Error(format!("UDP 读取错误: {}", e)));
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    on_event(NetworkSessionEvent::Error(format!(
                        "UDP 绑定 {} 失败: {}",
                        bind_str, e
                    )));
                }
            }
        }
    }

    connected.store(false, Ordering::Release);
    peer_count.store(0, Ordering::Release);
    on_event(NetworkSessionEvent::Status {
        connected: false,
        peer_count: 0,
        message: "网络会话已停止".into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_server_multi_client_and_client_loopback() {
        let bus = EventBus::new();
        let net = NetworkService::new(bus);

        // Bind ephemeral port first to get a free port
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let addr = format!("127.0.0.1:{}", port);

        let srv_rx = Arc::new(Mutex::new(Vec::<String>::new()));
        let srv_rx_c = Arc::clone(&srv_rx);
        let srv_id = net
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::TcpServer,
                    endpoint: addr.clone(),
                    udp_target: None,
                },
                "SRV".into(),
                Arc::new(move |ev| {
                    if let NetworkSessionEvent::Rx { text, .. } = ev {
                        srv_rx_c.lock().unwrap().push(text);
                    }
                }),
            )
            .unwrap();

        std::thread::sleep(Duration::from_millis(60));

        let c1_rx = Arc::new(Mutex::new(Vec::<String>::new()));
        let c1_rx_c = Arc::clone(&c1_rx);
        let c1_id = net
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::TcpClient,
                    endpoint: addr.clone(),
                    udp_target: None,
                },
                "C1".into(),
                Arc::new(move |ev| {
                    if let NetworkSessionEvent::Rx { text, .. } = ev {
                        c1_rx_c.lock().unwrap().push(text);
                    }
                }),
            )
            .unwrap();

        let c2_rx = Arc::new(Mutex::new(Vec::<String>::new()));
        let c2_rx_c = Arc::clone(&c2_rx);
        let c2_id = net
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::TcpClient,
                    endpoint: addr,
                    udp_target: None,
                },
                "C2".into(),
                Arc::new(move |ev| {
                    if let NetworkSessionEvent::Rx { text, .. } = ev {
                        c2_rx_c.lock().unwrap().push(text);
                    }
                }),
            )
            .unwrap();

        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(net.peer_count(srv_id), 2);
        net.send(c1_id, b"hello_from_c1\n".to_vec()).unwrap();
        net.send(srv_id, b"broadcast_all\n".to_vec()).unwrap();
        std::thread::sleep(Duration::from_millis(120));

        assert!(srv_rx.lock().unwrap().join("").contains("hello_from_c1"));
        assert!(c1_rx.lock().unwrap().join("").contains("broadcast_all"));
        assert!(c2_rx.lock().unwrap().join("").contains("broadcast_all"));

        net.stop_session(c1_id);
        net.stop_session(c2_id);
        net.stop_session(srv_id);
    }

    #[test]
    fn udp_dual_field_preserves_target_and_receives_datagrams() {
        let bus = EventBus::new();
        let net = NetworkService::new(bus);

        let p1 = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let p2 = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let a1 = format!("127.0.0.1:{}", p1);
        let a2 = format!("127.0.0.1:{}", p2);

        let rx_b = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
        let rx_b_c = Arc::clone(&rx_b);
        let id_b = net
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::Udp,
                    endpoint: a2.clone(),
                    udp_target: Some(a1.clone()),
                },
                "UDP_B".into(),
                Arc::new(move |ev| {
                    if let NetworkSessionEvent::Rx { peer, text, .. } = ev {
                        rx_b_c.lock().unwrap().push((peer, text));
                    }
                }),
            )
            .unwrap();

        let id_a = net
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::Udp,
                    endpoint: a1,
                    udp_target: Some(a2),
                },
                "UDP_A".into(),
                Arc::new(|_| {}),
            )
            .unwrap();

        std::thread::sleep(Duration::from_millis(60));
        net.send(id_a, b"ping_udp\n".to_vec()).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        let got = rx_b.lock().unwrap();
        assert!(!got.is_empty());
        assert_eq!(got[0].1, "ping_udp\n");
        assert!(got[0].0.is_some());

        net.stop_session(id_a);
        net.stop_session(id_b);
    }
}
