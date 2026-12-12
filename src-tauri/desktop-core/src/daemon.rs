use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub struct DaemonClient {
    child: Mutex<Option<Child>>,
    req_id: AtomicU64,
    child_pid: Mutex<Option<u32>>,
}

impl Default for DaemonClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DaemonClient {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            req_id: AtomicU64::new(1),
            child_pid: Mutex::new(None),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        *self.child_pid.lock().unwrap()
    }

    fn find_daemon_executable() -> Option<PathBuf> {
        let names: &[&str] = if cfg!(windows) {
            &["hil-daemon-x86_64-pc-windows-msvc.exe", "hil-daemon.exe"]
        } else {
            &["hil-daemon", "hil-daemon-x86_64-unknown-linux-gnu"]
        };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for n in names {
                    let p = dir.join(n);
                    if p.exists() {
                        return Some(p);
                    }
                    let b = dir.join("binaries").join(n);
                    if b.exists() {
                        return Some(b);
                    }
                }
            }
        }
        None
    }

    pub fn call_tool(&self, tool_name: &str, args: Value) -> Result<Value, String> {
        let mut guard = self.child.lock().unwrap();
        if guard.is_none() {
            let exe = Self::find_daemon_executable().ok_or_else(|| {
                "未找到 hil-daemon 可执行文件（SWD/PyOCD 守护进程未构建，请先运行 build_daemon）".to_string()
            })?;
            let mut cmd = Command::new(&exe);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let child = cmd
                .spawn()
                .map_err(|e| format!("启动 hil-daemon 失败: {}", e))?;
            *self.child_pid.lock().unwrap() = Some(child.id());
            *guard = Some(child);
        }

        let child = guard.as_mut().unwrap();
        let id = self.req_id.fetch_add(1, Ordering::SeqCst);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args
            }
        });
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "daemon stdin 不可用".to_string())?;
        let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        writeln!(stdin, "{}", line).map_err(|e| format!("写入 daemon 失败: {}", e))?;
        let _ = stdin.flush();

        let stdout = child
            .stdout
            .as_mut()
            .ok_or_else(|| "daemon stdout 不可用".to_string())?;
        let mut reader = BufReader::new(stdout);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .map_err(|e| format!("读取 daemon 响应失败: {}", e))?;
        serde_json::from_str(&resp_line).map_err(|e| format!("解析 JSON-RPC 响应失败: {}", e))
    }

    pub fn stop(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        *self.child_pid.lock().unwrap() = None;
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.stop();
    }
}
