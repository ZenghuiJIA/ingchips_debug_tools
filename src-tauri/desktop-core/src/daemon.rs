use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_RPC_LINE_BYTES: usize = 32 * 1024 * 1024;
const MAX_STDERR_RING_LINES: usize = 120;
const MAX_STDERR_LINE_CHARS: usize = 512;
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const LONG_RPC_TIMEOUT: Duration = Duration::from_secs(300);

#[cfg(windows)]
struct WinJobGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WinJobGuard {}
#[cfg(windows)]
unsafe impl Sync for WinJobGuard {}

#[cfg(windows)]
impl WinJobGuard {
    fn create_and_assign(child_pid: u32) -> Option<Self> {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, child_pid);
            if proc_handle.is_null() {
                CloseHandle(job);
                return None;
            }
            let assigned = AssignProcessToJobObject(job, proc_handle);
            CloseHandle(proc_handle);
            if assigned == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for WinJobGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

fn terminate_process_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

type StdinWriteReq = (String, SyncSender<Result<(), String>>);

struct DaemonProcess {
    child: Child,
    stdin_tx: SyncSender<StdinWriteReq>,
    stdout_rx: Receiver<Result<Value, String>>,
    #[cfg(windows)]
    _job: Option<WinJobGuard>,
}

/// Thread-safe, timeout-bounded JSON-RPC 2.0 client for `hil-daemon` / `hil-python-worker`.
/// Uses dedicated persistent stdin-writer, stdout-reader, and stderr-ring threads so high-rate
/// RPCs never churn OS threads and `stop()` never deadlocks behind a wedged USB/SWD call.
pub struct DaemonClient {
    /// Serializes RPC request-response turns so concurrent callers don't interleave stdout lines.
    rpc_gate: Mutex<()>,
    /// Holds the live child process; only locked briefly to spawn/inspect/terminate.
    proc: Arc<Mutex<Option<DaemonProcess>>>,
    req_id: AtomicU64,
    child_pid: Arc<Mutex<Option<u32>>>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    restart_generation: AtomicU64,
    last_activity: Arc<Mutex<Instant>>,
    in_flight: Arc<AtomicBool>,
    stop_reaper: Arc<AtomicBool>,
    idle_ttl: Duration,
}

impl Default for DaemonClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DaemonClient {
    pub fn new() -> Self {
        let idle_secs = std::env::var("AI_HIL_PYTHON_IDLE_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(60)
            .clamp(5, 3600);
        Self::with_idle_ttl(Duration::from_secs(idle_secs))
    }

    pub fn with_idle_ttl(idle_ttl: Duration) -> Self {
        let proc: Arc<Mutex<Option<DaemonProcess>>> = Arc::new(Mutex::new(None));
        let child_pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let last_activity = Arc::new(Mutex::new(Instant::now()));
        let in_flight = Arc::new(AtomicBool::new(false));
        let stop_reaper = Arc::new(AtomicBool::new(false));

        if !cfg!(test) {
            let proc_bg = Arc::clone(&proc);
            let pid_bg = Arc::clone(&child_pid);
            let last_bg = Arc::clone(&last_activity);
            let flight_bg = Arc::clone(&in_flight);
            let stop_bg = Arc::clone(&stop_reaper);
            let tick = idle_ttl.min(Duration::from_secs(10)).max(Duration::from_millis(50));
            let _ = std::thread::Builder::new()
                .name("hil-daemon-idle-reaper".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Acquire) {
                        std::thread::sleep(tick);
                        if stop_bg.load(Ordering::Acquire) || flight_bg.load(Ordering::Acquire) {
                            continue;
                        }
                        let elapsed = last_bg.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
                        if elapsed >= idle_ttl {
                            let taken = {
                                let mut g = proc_bg.lock().unwrap_or_else(|e| e.into_inner());
                                if !flight_bg.load(Ordering::Acquire) {
                                    g.take()
                                } else {
                                    None
                                }
                            };
                            if let Some(mut dp) = taken {
                                terminate_process_tree(&mut dp.child);
                                *pid_bg.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            }
                        }
                    }
                });
        }

        Self {
            rpc_gate: Mutex::new(()),
            proc,
            req_id: AtomicU64::new(1),
            child_pid,
            stderr_ring: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_RING_LINES))),
            restart_generation: AtomicU64::new(0),
            last_activity,
            in_flight,
            stop_reaper,
            idle_ttl,
        }
    }

    pub fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }

    pub fn reap_if_idle(&self) -> bool {
        if self.in_flight.load(Ordering::Acquire) {
            return false;
        }
        let elapsed = self
            .last_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed();
        if elapsed >= self.idle_ttl && self.is_running() {
            self.stop();
            return true;
        }
        false
    }

    pub fn pid(&self) -> Option<u32> {
        *self.child_pid.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_running(&self) -> bool {
        let mut guard = self.proc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dp) = guard.as_mut() {
            match dp.child.try_wait() {
                Ok(None) => return true,
                _ => {
                    *guard = None;
                    *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
            }
        }
        false
    }

    pub fn restart_generation(&self) -> u64 {
        self.restart_generation.load(Ordering::Acquire)
    }

    /// Return recent daemon stderr diagnostic lines (preserved in a bounded ring buffer).
    pub fn recent_stderr(&self) -> Vec<String> {
        self.stderr_ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn tail_stderr_summary(&self, max_lines: usize) -> String {
        let ring = self.stderr_ring.lock().unwrap_or_else(|e| e.into_inner());
        if ring.is_empty() {
            return String::new();
        }
        let skip = ring.len().saturating_sub(max_lines);
        let joined: Vec<String> = ring.iter().skip(skip).cloned().collect();
        format!(" [stderr: {}]", joined.join(" | "))
    }

    fn find_daemon_command() -> Option<Command> {
        let names: &[&str] = if cfg!(windows) {
            &[
                "hil-python-worker.exe",
                "hil-daemon-x86_64-pc-windows-msvc.exe",
                "hil-daemon.exe",
                "hil-native.exe",
            ]
        } else {
            &[
                "hil-python-worker",
                "hil-daemon-x86_64-unknown-linux-gnu",
                "hil-daemon",
                "hil-native",
            ]
        };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let search_dirs = [
                    dir.to_path_buf(),
                    dir.join("bin"),
                    dir.join("binaries"),
                    dir.join("..").join("bin"),
                    dir.join("..").join("binaries"),
                    dir.join("..").join("lib").join("ai-hil-debugger-gpui"),
                    dir.join("..").join("share").join("ai-hil-debugger-gpui"),
                    dir.join("..").join("..").join("binaries"),
                ];
                for sdir in &search_dirs {
                    for n in names {
                        let p = sdir.join(n);
                        if p.is_file() {
                            let mut cmd = Command::new(&p);
                            if !n.starts_with("hil-native") {
                                cmd.arg("--parent-pid").arg(std::process::id().to_string());
                            } else {
                                cmd.args(["--mode", "stdio-mcp"]);
                            }
                            return Some(cmd);
                        }
                    }
                }
            }
        }
        // Development fallback: run Python daemon_entry.py directly from workspace tree
        let dev_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|p| p.join("daemon").join("daemon_entry.py"));
        if let Some(script) = dev_script.filter(|p| p.is_file()) {
            let py = std::env::var("HIL_PYTHON").unwrap_or_else(|_| {
                if cfg!(windows) {
                    "python".into()
                } else {
                    "python3".into()
                }
            });
            let mut cmd = Command::new(py);
            cmd.arg(script)
                .arg("--parent-pid")
                .arg(std::process::id().to_string());
            return Some(cmd);
        }
        None
    }

    fn spawn_daemon(stderr_ring: Arc<Mutex<VecDeque<String>>>) -> Result<(DaemonProcess, u32), String> {
        let mut cmd = Self::find_daemon_command().ok_or_else(|| {
            "未找到 hil-daemon / hil-python-worker 可执行文件（请确认 bin/ 或 binaries/ 目录完整）"
                .to_string()
        })?;
        cmd.env("PYINSTALLER_RESET_ENVIRONMENT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 hil-daemon 失败: {}", e))?;
        let pid = child.id();
        #[cfg(windows)]
        let _job = WinJobGuard::create_and_assign(pid);
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "daemon stdin 不可用".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "daemon stdout 不可用".to_string())?;
        let stderr_opt = child.stderr.take();

        // 1. Persistent stdin writer thread (eliminates per-RPC OS thread creation churn)
        let (stdin_tx, stdin_rx) = sync_channel::<StdinWriteReq>(8);
        std::thread::Builder::new()
            .name("hil-daemon-stdin".into())
            .spawn(move || {
                while let Ok((line, ack)) = stdin_rx.recv() {
                    let res = stdin
                        .write_all(line.as_bytes())
                        .and_then(|_| stdin.flush())
                        .map_err(|e| e.to_string());
                    let is_err = res.is_err();
                    let _ = ack.try_send(res);
                    if is_err {
                        break;
                    }
                }
            })
            .ok();

        // 2. Bounded stderr diagnostic ring collector
        if let Some(stderr) = stderr_opt {
            std::thread::Builder::new()
                .name("hil-daemon-stderr".into())
                .spawn(move || {
                    let mut reader = BufReader::new(stderr);
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let capped: String =
                                    trimmed.chars().take(MAX_STDERR_LINE_CHARS).collect();
                                let mut ring =
                                    stderr_ring.lock().unwrap_or_else(|e| e.into_inner());
                                if ring.len() >= MAX_STDERR_RING_LINES {
                                    ring.pop_front();
                                }
                                ring.push_back(capped);
                            }
                        }
                    }
                })
                .ok();
        }

        // 3. Persistent stdout JSON-RPC reader thread
        let (tx, rx) = sync_channel(16);
        std::thread::Builder::new()
            .name("hil-daemon-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut raw = Vec::new();
                    let res = std::io::Read::take(&mut reader, (MAX_RPC_LINE_BYTES + 1) as u64)
                        .read_until(b'\n', &mut raw);
                    match res {
                        Ok(0) => {
                            let _ = tx.send(Err(
                                "hil-daemon 连接已意外关闭 (EOF)，下次调用将自动重启".into(),
                            ));
                            break;
                        }
                        Ok(_) => {
                            if raw.len() > MAX_RPC_LINE_BYTES {
                                let _ = tx.send(Err("daemon 响应超过 32 MiB 上限".into()));
                                break;
                            }
                            let line = String::from_utf8_lossy(&raw);
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let parsed = serde_json::from_str::<Value>(trimmed)
                                .map_err(|e| format!("解析 JSON-RPC 响应失败: {}", e));
                            if tx.send(parsed).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(format!("读取 daemon 响应失败: {}", e)));
                            break;
                        }
                    }
                }
            })
            .ok();

        Ok((
            DaemonProcess {
                child,
                stdin_tx,
                stdout_rx: rx,
                #[cfg(windows)]
                _job,
            },
            pid,
        ))
    }

    /// Validate JSON-RPC 2.0 envelope (version + request ID) and unwrap MCP CallToolResult.
    fn unwrap_rpc_response(resp: Value, expected_id: Option<u64>) -> Result<Value, String> {
        if resp.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
            return Err("daemon 返回非法 JSON-RPC 协议版本".into());
        }
        if let Some(exp) = expected_id {
            if resp.get("id").and_then(|v| v.as_u64()) != Some(exp) {
                return Err(format!(
                    "daemon 响应 ID 不匹配（期望 {}，实际 {}）",
                    exp,
                    resp.get("id").unwrap_or(&Value::Null)
                ));
            }
        }
        if let Some(err) = resp.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("daemon RPC 返回错误");
            return Err(msg.to_string());
        }
        let result = resp
            .get("result")
            .cloned()
            .ok_or_else(|| "daemon JSON-RPC 响应缺少 result 字段".to_string())?;
        if let Some(content) = result.get("content").and_then(|v| v.as_array()) {
            let is_err = result
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let text = content
                .first()
                .and_then(|item| item.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if is_err {
                return Err(if text.is_empty() {
                    "MCP 工具执行失败".to_string()
                } else {
                    text.to_string()
                });
            }
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                return Ok(parsed);
            }
            return Ok(Value::String(text.to_string()));
        }
        Ok(result)
    }

    pub fn call_tool(&self, tool_name: &str, args: Value) -> Result<Value, String> {
        let timeout = if tool_name.contains("flash")
            || tool_name.contains("erase")
            || tool_name.contains("dump")
        {
            LONG_RPC_TIMEOUT
        } else {
            DEFAULT_RPC_TIMEOUT
        };
        self.call_tool_with_timeout(tool_name, args, timeout)
    }

    pub fn call_tool_with_timeout(
        &self,
        tool_name: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let _rpc_guard = self.rpc_gate.lock().unwrap_or_else(|e| e.into_inner());
        struct FlightGuard<'a> {
            in_flight: &'a AtomicBool,
            last_activity: &'a Mutex<Instant>,
        }
        impl Drop for FlightGuard<'_> {
            fn drop(&mut self) {
                *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                self.in_flight.store(false, Ordering::Release);
            }
        }
        self.in_flight.store(true, Ordering::Release);
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let _flight = FlightGuard {
            in_flight: &self.in_flight,
            last_activity: &self.last_activity,
        };
        let (stdin_tx, id) = {
            let mut guard = self.proc.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(dp) = guard.as_mut() {
                if let Ok(Some(_)) = dp.child.try_wait() {
                    *guard = None;
                    *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
            }
            if guard.is_none() {
                let (dp, pid) = Self::spawn_daemon(Arc::clone(&self.stderr_ring))?;
                *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);
                self.restart_generation.fetch_add(1, Ordering::AcqRel);
                *guard = Some(dp);
            }
            let dp = guard.as_ref().unwrap();
            (
                dp.stdin_tx.clone(),
                self.req_id.fetch_add(1, Ordering::SeqCst),
            )
        };

        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args
            }
        });
        let line = serde_json::to_string(&req).map_err(|e| e.to_string())? + "\n";

        let (ack_tx, ack_rx) = sync_channel(1);
        let write_timeout = timeout.min(Duration::from_secs(5));
        let write_res = stdin_tx
            .send((line, ack_tx))
            .map_err(|_| "daemon stdin 队列已断开".to_string())
            .and_then(|_| {
                ack_rx
                    .recv_timeout(write_timeout)
                    .map_err(|_| "写入 daemon 管道超时".to_string())?
            });
        if let Err(e) = write_res {
            let diag = self.tail_stderr_summary(3);
            self.kill_current_process();
            return Err(format!("写入 daemon 失败 (已重置连接): {}{}", e, diag));
        }

        // Wait for matching response ID with strict deadline, releasing `self.proc` lock while waiting!
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let diag = self.tail_stderr_summary(3);
                self.kill_current_process();
                return Err(format!(
                    "调用 {} 超时（{}s），已重置后台进程；硬件状态可能未知{}",
                    tool_name,
                    timeout.as_secs(),
                    diag
                ));
            }
            let slice_wait = remaining.min(Duration::from_millis(200));
            let recv_outcome = {
                let guard = self.proc.lock().unwrap_or_else(|e| e.into_inner());
                let Some(dp) = guard.as_ref() else {
                    return Err("hil-daemon 已停止".into());
                };
                dp.stdout_rx.recv_timeout(slice_wait)
            };
            match recv_outcome {
                Ok(Ok(parsed)) => {
                    if parsed.get("id").map_or(true, |v| v.is_null())
                        && parsed.get("method").is_some()
                    {
                        continue;
                    }
                    let res = Self::unwrap_rpc_response(parsed, Some(id));
                    if let Err(ref msg) = res {
                        if msg.contains("响应 ID 不匹配") || msg.contains("非法 JSON-RPC") {
                            self.kill_current_process();
                        }
                    }
                    return res;
                }
                Ok(Err(e)) => {
                    let diag = self.tail_stderr_summary(3);
                    self.kill_current_process();
                    return Err(format!("{}{}", e, diag));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    let diag = self.tail_stderr_summary(3);
                    self.kill_current_process();
                    return Err(format!(
                        "hil-daemon 通道断开，下次调用将自动重启{}",
                        diag
                    ));
                }
            }
        }
    }

    fn kill_current_process(&self) {
        let dp_opt = self.proc.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut dp) = dp_opt {
            terminate_process_tree(&mut dp.child);
        }
        *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn stop(&self) {
        let dp_opt = self.proc.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut dp) = dp_opt {
            // Ask daemon to release USB probe locks cleanly before forced tree termination
            let (ack_tx, ack_rx) = sync_channel(1);
            let shutdown_req =
                "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"shutdown\",\"params\":{}}\n"
                    .to_string();
            if dp.stdin_tx.try_send((shutdown_req, ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_millis(120));
            }
            let wait_deadline = Instant::now() + Duration::from_millis(350);
            while Instant::now() < wait_deadline {
                if let Ok(Some(_)) = dp.child.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            terminate_process_tree(&mut dp.child);
        }
        *self.child_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.stop_reaper.store(true, Ordering::Release);
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_mcp_envelope_validates_id_and_errors_cleanly() {
        let ok_mcp = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{"type": "text", "text": "{\"bytes_b64\":\"AQID\"}"}],
                "isError": false
            }
        });
        let val = DaemonClient::unwrap_rpc_response(ok_mcp, Some(1)).unwrap();
        assert_eq!(val["bytes_b64"], "AQID");

        let wrong_id = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "result": {}
        });
        assert!(DaemonClient::unwrap_rpc_response(wrong_id, Some(1)).is_err());

        let err_mcp = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "content": [{"type": "text", "text": "read_memory: No probe connected"}],
                "isError": true
            }
        });
        let err = DaemonClient::unwrap_rpc_response(err_mcp, Some(2)).unwrap_err();
        assert!(err.contains("No probe connected"));

        let dc = DaemonClient::with_idle_ttl(Duration::from_secs(60));
        assert!(!dc.is_running());
        assert_eq!(dc.idle_ttl(), Duration::from_secs(60));
        assert!(!dc.reap_if_idle());
    }
}
