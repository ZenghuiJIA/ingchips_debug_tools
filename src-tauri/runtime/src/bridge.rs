use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{sync_channel, Receiver},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
#[allow(unused_variables)]
pub fn hide(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
}
pub fn terminate(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill");
        command.args(["/F", "/T", "/PID", &child.id().to_string()]);
        hide(&mut command);
        let _ = command.stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}
pub struct Bridge {
    child: Child,
    input: Arc<Mutex<ChildStdin>>,
    output: Receiver<Result<Value, String>>,
    seq: u64,
}
impl Bridge {
    pub fn start() -> Result<Self, String> {
        let here = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .parent()
            .unwrap()
            .to_path_buf();
        let worker_name = if cfg!(windows) {
            "hil-python-worker.exe"
        } else {
            "hil-python-worker"
        };
        let worker_candidates = [
            here.join(worker_name),
            here.join("bin").join(worker_name),
            here.join("binaries").join(worker_name),
            here.join("../lib/ai-hil-debugger-gpui").join(worker_name),
            here.join("../share/ai-hil-debugger-gpui").join(worker_name),
            here.join("../lib/ai-hil-debugger").join(worker_name),
            here.join("../share/ai-hil-debugger").join(worker_name),
        ];
        let mut command = if let Some(worker) = worker_candidates.into_iter().find(|p| p.is_file()) {
            Command::new(worker)
        } else {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("daemon/daemon_entry.py");
            if !script.is_file() {
                return Err("Python probe worker is not installed".into());
            }
            let default_py = if cfg!(windows) { "python" } else { "python3" };
            let mut command = Command::new(std::env::var("HIL_PYTHON").unwrap_or_else(|_| default_py.into()));
            command.arg(script);
            command
        };
        command
            .env("HIL_NATIVE_WORKER", "1")
            .env("PYINSTALLER_RESET_ENVIRONMENT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide(&mut command);
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let input = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let output = child.stdout.take().unwrap();
        let (tx, rx) = sync_channel(4);
        std::thread::spawn(move || {
            const MAX_WORKER_LINE: usize = 32 * 1024 * 1024;
            let mut reader = BufReader::new(output);
            loop {
                let mut raw = Vec::new();
                match std::io::Read::take(&mut reader, (MAX_WORKER_LINE + 1) as u64)
                    .read_until(b'\n', &mut raw)
                {
                    Ok(0) => {
                        let _ = tx.send(Err("Python worker exited".into()));
                        break;
                    }
                    Ok(_) => {
                        if raw.len() > MAX_WORKER_LINE {
                            let _ = tx.send(Err("Worker response limit exceeded".into()));
                            break;
                        }
                        let line = String::from_utf8_lossy(&raw);
                        if line.trim().is_empty() {
                            continue;
                        }
                        if tx
                            .send(serde_json::from_str(&line).map_err(|e| e.to_string()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            input,
            output: rx,
            seq: 0,
        })
    }
    pub fn call(&mut self, method: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.seq += 1;
        let request = format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":args})
        );
        let input = self.input.clone();
        let (tx, rx) = sync_channel(1);
        let start = Instant::now();
        std::thread::spawn(move || {
            let result = input
                .lock()
                .unwrap()
                .write_all(request.as_bytes())
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        if let Err(error) = rx
            .recv_timeout(timeout.min(Duration::from_secs(5)))
            .map_err(|e| e.to_string())
            .and_then(|x| x)
        {
            terminate(&mut self.child);
            return Err(format!("Python worker write failed: {error}"));
        }
        let response = loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            match self.output.recv_timeout(remaining) {
                Ok(Ok(value)) => {
                    // Skip unsolicited JSON-RPC notifications (no id / null id)
                    if value.get("id").map(|v| v.is_null()).unwrap_or(true)
                        && value.get("method").is_some()
                    {
                        continue;
                    }
                    break value;
                }
                other => {
                    terminate(&mut self.child);
                    return Err(format!(
                        "Python worker timeout/disconnect; hardware outcome unknown: {other:?}"
                    ));
                }
            }
        };
        let validated = validate_response(&response, self.seq);
        if let Err(ref e) = validated {
            if e.contains("ID mismatch") || e.contains("invalid JSON-RPC") || e.contains("malformed") {
                terminate(&mut self.child);
            }
        }
        validated
    }
}
fn validate_response(response: &Value, expected_id: u64) -> Result<Value, String> {
    if response["jsonrpc"] != "2.0" { return Err("Python worker returned invalid JSON-RPC version".into()); }
    if response["id"] != expected_id { return Err("Python response ID mismatch".into()); }
    let has_result = response.get("result").is_some();
    let has_error = response.get("error").is_some();
    if has_result == has_error { return Err("Python worker returned invalid JSON-RPC result/error envelope".into()); }
    if has_error {
        if !response["error"].is_object() { return Err("Python worker returned malformed error".into()); }
        return Err(response["error"]["message"].as_str().unwrap_or("Python worker failed").into());
    }
    if response["result"].is_null() { return Err("Python worker returned null result".into()); }
    Ok(response["result"].clone())
}
#[cfg(test)]
mod response_tests {
    use super::*;
    #[test]
    fn rejects_malformed_worker_envelopes() {
        assert!(validate_response(&json!({"id":1,"result":{}}),1).is_err());
        assert!(validate_response(&json!({"jsonrpc":"2.0","id":1}),1).is_err());
        assert!(validate_response(&json!({"jsonrpc":"2.0","id":1,"result":{},"error":{}}),1).is_err());
        assert!(validate_response(&json!({"jsonrpc":"2.0","id":1,"result":null}),1).is_err());
        assert!(validate_response(&json!({"jsonrpc":"2.0","id":1,"error":null}),1).is_err());
    }

    #[test]
    fn idle_reaping_bridge_stays_cold_until_needed() {
        let b = IdleReapingBridge::new(Duration::from_secs(60));
        assert!(!b.is_running());
        assert_eq!(b.idle_ttl(), Duration::from_secs(60));
        assert!(!b.reap_if_idle());
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        terminate(&mut self.child);
    }
}

/// Self-reaping wrapper around the fallback Python `Bridge`.
/// Keeps Python completely unspawned during daily Rust-native MCP usage, and automatically
/// terminates the worker after `idle_ttl` (default 60s, configurable via `AI_HIL_PYTHON_IDLE_SECS`)
/// to reclaim 65–130 MB RAM after SWD flash calls finish.
pub struct IdleReapingBridge {
    inner: Arc<Mutex<Option<Bridge>>>,
    last_activity: Arc<Mutex<Instant>>,
    in_flight: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    idle_ttl: Duration,
}

impl IdleReapingBridge {
    pub fn new(idle_ttl: Duration) -> Self {
        let inner: Arc<Mutex<Option<Bridge>>> = Arc::new(Mutex::new(None));
        let last_activity = Arc::new(Mutex::new(Instant::now()));
        let in_flight = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let inner_bg = Arc::clone(&inner);
        let last_bg = Arc::clone(&last_activity);
        let flight_bg = Arc::clone(&in_flight);
        let stop_bg = Arc::clone(&stop_flag);
        let check_interval = idle_ttl.min(Duration::from_secs(5)).max(Duration::from_millis(50));
        let _ = std::thread::Builder::new()
            .name("hil-py-idle-reaper".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    std::thread::sleep(check_interval);
                    if stop_bg.load(Ordering::Acquire) || flight_bg.load(Ordering::Acquire) {
                        continue;
                    }
                    let elapsed = last_bg.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
                    if elapsed >= idle_ttl {
                        if let Ok(mut guard) = inner_bg.try_lock() {
                            if guard.is_some() && !flight_bg.load(Ordering::Acquire) {
                                *guard = None;
                            }
                        }
                    }
                }
            });

        Self {
            inner,
            last_activity,
            in_flight,
            stop_flag,
            idle_ttl,
        }
    }

    pub fn from_env() -> Self {
        let secs = std::env::var("AI_HIL_PYTHON_IDLE_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(60)
            .clamp(5, 3600);
        Self::new(Duration::from_secs(secs))
    }

    pub fn is_running(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).is_some()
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
        if elapsed >= self.idle_ttl {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                *guard = None;
                return true;
            }
        }
        false
    }

    pub fn call(&self, method: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.in_flight.store(true, Ordering::Release);
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let res = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(Bridge::start()?);
            }
            let r = guard.as_mut().unwrap().call(method, args, timeout);
            if let Err(ref err) = r {
                if err.contains("timeout/disconnect")
                    || err.contains("write failed")
                    || err.contains("exited")
                    || err.contains("ID mismatch")
                    || err.contains("limit exceeded")
                {
                    *guard = None;
                }
            }
            r
        };
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.in_flight.store(false, Ordering::Release);
        res
    }
}

impl Drop for IdleReapingBridge {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
