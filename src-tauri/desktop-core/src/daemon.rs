use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

struct DaemonProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub struct DaemonClient {
    proc: Mutex<Option<DaemonProcess>>,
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
            proc: Mutex::new(None),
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
                let search_dirs = [
                    dir.to_path_buf(),
                    dir.join("bin"),
                    dir.join("binaries"),
                    dir.join("..").join("bin"),
                    dir.join("..").join("binaries"),
                ];
                for sdir in &search_dirs {
                    for n in names {
                        let p = sdir.join(n);
                        if p.exists() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        None
    }

    fn spawn_daemon() -> Result<(DaemonProcess, u32), String> {
        let exe = Self::find_daemon_executable().ok_or_else(|| {
            "未找到 hil-daemon 可执行文件（请确认 bin/ 或 binaries/ 目录中包含 hil-daemon）".to_string()
        })?;
        let mut cmd = Command::new(&exe);
        cmd.arg("--parent-pid")
            .arg(std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "daemon stdin 不可用".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "daemon stdout 不可用".to_string())?;
        Ok((
            DaemonProcess {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            },
            pid,
        ))
    }

    /// Unwrap JSON-RPC 2.0 response, handling both direct results and MCP CallToolResult envelopes.
    fn unwrap_rpc_response(resp: Value) -> Result<Value, String> {
        if let Some(err) = resp.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("daemon RPC 返回错误");
            return Err(msg.to_string());
        }
        let result = resp.get("result").cloned().unwrap_or(resp);
        // Handle MCP CallToolResult envelope: { content: [{ type: "text", text: "..." }], isError: bool }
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
        let mut guard = self.proc.lock().unwrap();

        // Check if existing child already exited; clear so we auto-restart cleanly
        if let Some(dp) = guard.as_mut() {
            if let Ok(Some(_)) = dp.child.try_wait() {
                *guard = None;
                *self.child_pid.lock().unwrap() = None;
            }
        }

        if guard.is_none() {
            let (dp, pid) = Self::spawn_daemon()?;
            *self.child_pid.lock().unwrap() = Some(pid);
            *guard = Some(dp);
        }

        let dp = guard.as_mut().unwrap();
        let id = self.req_id.fetch_add(1, Ordering::SeqCst);
        // Use MCP tools/call (compatible with all tools, unwrapped automatically)
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args
            }
        });
        let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        if let Err(e) = writeln!(dp.stdin, "{}", line).and_then(|_| dp.stdin.flush()) {
            *guard = None;
            *self.child_pid.lock().unwrap() = None;
            return Err(format!("写入 daemon 失败 (已重置连接): {}", e));
        }

        let mut resp_line = String::new();
        match dp.stdout.read_line(&mut resp_line) {
            Ok(0) => {
                *guard = None;
                *self.child_pid.lock().unwrap() = None;
                Err("hil-daemon 连接已意外关闭 (EOF)，下次调用将自动重启".to_string())
            }
            Ok(_) => {
                let parsed: Value = serde_json::from_str(resp_line.trim())
                    .map_err(|e| format!("解析 JSON-RPC 响应失败: {}", e))?;
                Self::unwrap_rpc_response(parsed)
            }
            Err(e) => {
                *guard = None;
                *self.child_pid.lock().unwrap() = None;
                Err(format!("读取 daemon 响应失败 (已重置连接): {}", e))
            }
        }
    }

    pub fn stop(&self) {
        if let Some(mut dp) = self.proc.lock().unwrap().take() {
            // Ask daemon to release USB probe locks cleanly before killing
            let shutdown_req = r#"{"jsonrpc":"2.0","id":0,"method":"shutdown","params":{}}"#;
            let _ = writeln!(dp.stdin, "{}", shutdown_req);
            let _ = dp.stdin.flush();
            let _ = dp.child.kill();
            let _ = dp.child.wait();
        }
        *self.child_pid.lock().unwrap() = None;
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_mcp_envelope_and_errors_cleanly() {
        let ok_mcp = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{"type": "text", "text": "{\"bytes_b64\":\"AQID\"}"}],
                "isError": false
            }
        });
        let val = DaemonClient::unwrap_rpc_response(ok_mcp).unwrap();
        assert_eq!(val["bytes_b64"], "AQID");

        let err_mcp = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "content": [{"type": "text", "text": "read_memory: No probe connected"}],
                "isError": true
            }
        });
        let err = DaemonClient::unwrap_rpc_response(err_mcp).unwrap_err();
        assert!(err.contains("No probe connected"));
    }
}
