#!/usr/bin/env python3
"""
Integration test for MCP capabilities, tools dispatch, and Desktop Bridge resource sharing.
Verifies:
1. MCP stdio lifecycle (initialize, initialized notification, tools/list).
2. All SWD and serial tools are discoverable and callable.
3. Desktop Bridge IPC inter-process sharing between Vue/Tauri and MCP agent.
4. Clean fallback and error handling without dropping the MCP session.
"""

import os
import sys
import json
import socket
import tempfile
import threading
import subprocess
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
DAEMON_PY = REPO_ROOT / "src-tauri" / "daemon" / "daemon_entry.py"


class MockDesktopBridgeServer:
    """Mock DesktopBridgeServer enforcing the real GPUI v2 desktop_bridge.rs contract + token auth."""

    def __init__(self, collaborative: bool = False):
        self.collaborative = collaborative
        self.token = "test-bridge-token-v2"
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(5)
        self.port = self.sock.getsockname()[1]
        self.running = True
        self.received_requests = []
        self.bridge_info_path = Path(tempfile.gettempdir()) / "ai-hil-serial-bridge.json"
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()
        self._write_info()

    def _write_info(self):
        data = {
            "protocol_version": 2,
            "owner": "desktop-ui",
            "port": self.port,
            "pid": os.getpid(),
            "token": self.token,
            "started_at": 1700000000,
        }
        with open(self.bridge_info_path, "w", encoding="utf-8") as f:
            json.dump(data, f)

    def _run(self):
        self.sock.settimeout(0.5)
        while self.running:
            try:
                conn, _ = self.sock.accept()
            except socket.timeout:
                continue
            except Exception:
                break
            threading.Thread(target=self._handle_client, args=(conn,), daemon=True).start()

    def _handle_client(self, conn: socket.socket):
        conn.settimeout(2.0)
        buffer = b""
        try:
            while self.running:
                data = conn.recv(4096)
                if not data:
                    break
                buffer += data
                while b"\n" in buffer:
                    line, buffer = buffer.split(b"\n", 1)
                    line_str = line.decode("utf-8").strip()
                    if not line_str:
                        continue
                    req = json.loads(line_str)
                    self.received_requests.append(req)
                    resp = self._dispatch(req)
                    conn.sendall(json.dumps(resp).encode("utf-8") + b"\n")
        except Exception:
            pass
        finally:
            conn.close()

    def _dispatch(self, req: dict) -> dict:
        req_id = req.get("id", 1)
        if req.get("token") != self.token:
            return {"status": "error", "message": "Desktop bridge authentication token mismatch"}
        action = req.get("action", "")
        params = req.get("params") if isinstance(req.get("params"), dict) else req

        if action == "ping":
            return {"status": "ok", "protocol_version": 2}
        elif action == "list_serial_ports":
            return {
                "status": "ok",
                "ports": [
                    {"port": "COM3", "is_daplink": True, "description": "CMSIS-DAP V2", "is_open_in_ui": True}
                ],
            }
        elif action == "open_serial_port":
            if params.get("access_mode") in ("control", "shared"):
                if not self.collaborative:
                    return {"status": "resource_busy", "resource": "serial:COM3", "owner": "desktop-ui", "retryable": True, "message": "owned by UI"}
                return {"status": "shared_control", "port": params.get("port_name"), "baudrate": params.get("baudrate", 115200), "ui_attached": True, "owner": "desktop-ui", "read_only": False, "control_mode": "shared"}
            return {"port": params.get("port_name"), "status": "attached_observe", "ui_attached": True, "owner": "desktop-ui", "read_only": True}
        elif action == "send_serial_data":
            if not self.collaborative:
                return {"status": "resource_busy", "resource": "serial:COM3", "owner": "desktop-ui", "retryable": True, "message": "owned by UI"}
            return {"status": "ok", "port": params.get("port_name") or "COM3", "bytes_sent": 4, "owner": "desktop-ui", "control_mode": "shared"}
        elif action == "set_serial_lines":
            if not self.collaborative:
                return {"status": "resource_busy", "resource": "serial:COM3", "owner": "desktop-ui", "retryable": True, "message": "owned by UI"}
            return {"status": "ok", "port": params.get("port_name") or "COM3", "dtr": bool(params.get("dtr")), "rts": bool(params.get("rts"))}
        elif action == "reconfigure_serial":
            if not self.collaborative:
                return {"status": "resource_busy", "resource": "serial:COM3", "owner": "desktop-ui", "retryable": True, "message": "owned by UI"}
            return {"status": "ok", "port": params.get("port_name") or "COM3", "baudrate": params.get("baudrate", 921600), "data_bits": params.get("data_bits", 8), "stop_bits": params.get("stop_bits", 1), "parity": params.get("parity", "N")}
        elif action == "read_serial_data":
            out_res = {
                "status": "ok",
                "port": params.get("port_name") or "COM3",
                "text": "AT+OK\r\n",
                "hex": "41 54 2B 4F 4B 0D 0A",
                "bytes_count": 7,
            }
            if params.get("include_tx"):
                out_res["text"] = "[TX] AT\r\n\n[RX] AT+OK\r\n"
                out_res["include_tx"] = True
                out_res["events"] = [
                    {"seq": 1, "direction": "TX", "text": "AT\r\n"},
                    {"seq": 2, "direction": "RX", "text": "AT+OK\r\n"},
                ]
            return out_res
        elif action == "close_serial_port":
            if not self.collaborative:
                return {"status": "resource_busy", "resource": "serial:COM3", "owner": "desktop-ui", "retryable": True, "message": "owned by UI"}
            return {"status": "detached", "closed_physical": False, "port": params.get("port_name") or "COM3", "owner": "desktop-ui"}
        elif action == "get_ui_state":
            return {"status": "ok", "owner": "desktop-ui", "serial_sessions": [{"port": "COM3", "owner": "desktop-ui"}]}
        elif action == "get_serial_snapshot":
            return {"status": "ok", "owner": "desktop-ui", "port": "COM3", "latest_seq": params.get("after", 0), "gap": False, "events": []}
        else:
            return {"status": "error", "message": f"Unknown desktop bridge action: {action}"}

    def close(self):
        self.running = False
        try:
            self.sock.close()
        except Exception:
            pass
        if self.bridge_info_path.exists():
            try:
                self.bridge_info_path.unlink()
            except Exception:
                pass


class McpIntegratedCapabilitiesTests(unittest.TestCase):
    def setUp(self):
        self.proc = subprocess.Popen(
            [sys.executable, str(DAEMON_PY)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self.req_id = 0

    def tearDown(self):
        if self.proc:
            if self.proc.stdin and not self.proc.stdin.closed:
                try:
                    self.proc.stdin.close()
                except Exception:
                    pass
            if self.proc.stdout and not self.proc.stdout.closed:
                try:
                    self.proc.stdout.close()
                except Exception:
                    pass
            if self.proc.stderr and not self.proc.stderr.closed:
                try:
                    self.proc.stderr.close()
                except Exception:
                    pass
            if self.proc.poll() is None:
                try:
                    self.proc.wait(timeout=3.0)
                except Exception:
                    self.proc.kill()

    def _rpc(self, method: str, params: dict = None, is_notification: bool = False):
        if not is_notification:
            self.req_id += 1
            payload = {"jsonrpc": "2.0", "id": self.req_id, "method": method}
        else:
            payload = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params

        line = json.dumps(payload) + "\n"
        self.proc.stdin.write(line)
        self.proc.stdin.flush()

        if is_notification:
            return None

        # Read response line
        resp_line = self.proc.stdout.readline()
        self.assertTrue(resp_line, "MCP daemon closed stdout unexpectedly")
        return json.loads(resp_line)

    def test_mcp_lifecycle_and_tools_list(self):
        # 1. Initialize
        init_resp = self._rpc(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "test-client", "version": "1.3.3"},
            },
        )
        self.assertIn("result", init_resp)
        self.assertEqual(init_resp["result"].get("protocolVersion"), "2024-11-05")
        self.assertIn("serverInfo", init_resp["result"])

        # 2. Initialized notification
        self._rpc("notifications/initialized", is_notification=True)

        # 3. tools/list (default compact mode exposes 8 routed AI-friendly tools)
        tools_resp = self._rpc("tools/list")
        self.assertIn("result", tools_resp)
        tools = tools_resp["result"].get("tools", [])
        tool_names = {t["name"] for t in tools}

        expected_compact_tools = {
            "hil_probe",
            "hil_diagnose",
            "hil_serial",
            "hil_flash",
            "hil_svd",
            "hil_test",
            "hil_analyze",
            "hil_stream",
            "hil_ble",
        }
        self.assertEqual(tool_names, expected_compact_tools)

        # 4. Standard MCP resources/list, resources/read, prompts/list, and prompts/get must succeed
        res_resp = self._rpc("resources/list")
        res_uris = {r["uri"] for r in res_resp.get("result", {}).get("resources", [])}
        self.assertTrue({"hil://status", "hil://capabilities", "hil://serial/ports"}.issubset(res_uris), res_resp)

        read_resp = self._rpc("resources/read", {"uri": "hil://serial/ports"})
        self.assertIn("result", read_resp)
        self.assertEqual(read_resp["result"]["contents"][0]["uri"], "hil://serial/ports")

        bad_res = self._rpc("resources/read", {"uri": "hil://does-not-exist"})
        self.assertIn("error", bad_res)

        prompts_resp = self._rpc("prompts/list")
        prompt_names = {p["name"] for p in prompts_resp.get("result", {}).get("prompts", [])}
        self.assertTrue({"triage_hardfault", "flash_and_verify", "serial_command_test"}.issubset(prompt_names), prompts_resp)

        get_prompt = self._rpc("prompts/get", {"name": "flash_and_verify", "arguments": {"file_path": "app.bin"}})
        self.assertIn("result", get_prompt)
        self.assertTrue(get_prompt["result"]["messages"])

        bad_prompt = self._rpc("prompts/get", {"name": "unknown_prompt"})
        self.assertIn("error", bad_prompt)

        # 5. Compact hil_svd devices action & hil_serial list action work cleanly
        svd_resp = self._rpc("tools/call", {"name": "hil_svd", "arguments": {"action": "devices"}})
        self.assertIn("result", svd_resp)
        self.assertFalse(svd_resp["result"].get("isError"), svd_resp)
        ser_resp = self._rpc("tools/call", {"name": "hil_serial", "arguments": {"action": "list"}})
        self.assertIn("result", ser_resp)
        self.assertFalse(ser_resp["result"].get("isError"), ser_resp)

    def test_mcp_full_profile_exposes_legacy_tools(self):
        proc = subprocess.Popen(
            [sys.executable, str(DAEMON_PY), "--mcp-profile=full"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        try:
            reqs = [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
                {"jsonrpc": "2.0", "id": 3, "method": "shutdown"},
            ]
            out, err = proc.communicate("\n".join(json.dumps(r) for r in reqs) + "\n", timeout=15)
            self.assertEqual(proc.returncode, 0, err)
            resps = [json.loads(line) for line in out.splitlines() if line.strip().startswith("{")]
            tool_names = {t["name"] for t in resps[1]["result"]["tools"]}
            for expected in ("list_probes", "read_memory", "write_memory", "read_core_registers", "reset_target", "diagnose_hardfault", "list_serial_ports", "get_ui_state"):
                self.assertIn(expected, tool_names)
        finally:
            if proc.poll() is None:
                proc.kill()

    def test_mcp_probe_and_serial_queries(self):
        # Initialize
        self._rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.3.3"}})
        self._rpc("notifications/initialized", is_notification=True)

        # tools/call list_probes
        resp = self._rpc("tools/call", {"name": "list_probes", "arguments": {}})
        self.assertIn("result", resp)
        self.assertFalse(resp["result"].get("isError", False))

        # tools/call list_serial_ports
        resp = self._rpc("tools/call", {"name": "list_serial_ports", "arguments": {}})
        self.assertIn("result", resp)
        self.assertFalse(resp["result"].get("isError", False))

    def test_mcp_desktop_bridge_resource_sharing(self):
        """Verify that when Desktop Bridge is active, MCP serial calls transparently route through it without conflict."""
        bridge = MockDesktopBridgeServer()
        try:
            # Initialize MCP
            self._rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.3.3"}})
            self._rpc("notifications/initialized", is_notification=True)

            # Call open_serial_port
            resp = self._rpc("tools/call", {"name": "open_serial_port", "arguments": {"port_name": "COM3", "baud_rate": 115200}})
            self.assertIn("result", resp)
            content_text = resp["result"]["content"][0]["text"]
            self.assertIn("attached_observe", content_text.lower())

            # A UI-owned session is observable but remains read-only to MCP.

            state = self._rpc("tools/call", {"name": "get_ui_state", "arguments": {}})
            self.assertFalse(state["result"].get("isError", False))
            snapshot = self._rpc("tools/call", {"name": "get_serial_snapshot", "arguments": {"port_name": "COM3", "after": 0}})
            self.assertFalse(snapshot["result"].get("isError", False))

            # Call send_serial_data
            resp = self._rpc("tools/call", {"name": "send_serial_data", "arguments": {"port_name": "COM3", "data": "41 54 0D 0A", "is_hex": True}})
            self.assertIn("result", resp)
            self.assertTrue(resp["result"].get("isError", False))
            self.assertIn("resource_busy", resp["result"]["content"][0]["text"])

            # Call read_serial_data
            resp = self._rpc("tools/call", {"name": "read_serial_data", "arguments": {"port_name": "COM3", "max_bytes": 100}})
            self.assertIn("result", resp)
            content_text = resp["result"]["content"][0]["text"]
            self.assertIn("AT+OK", content_text)

            # Check that bridge received the requests
            actions = [r.get("action") for r in bridge.received_requests]
            self.assertIn("open_serial_port", actions)
            self.assertIn("send_serial_data", actions)
            self.assertIn("read_serial_data", actions)
        finally:
            bridge.close()

    def test_mcp_desktop_bridge_collaborative_control(self):
        """Verify shared serial read(TX+RX), write, DTR/RTS lines, reconfigure, and non-destructive detach."""
        bridge = MockDesktopBridgeServer(collaborative=True)
        try:
            self._rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.3.12"}})
            self._rpc("notifications/initialized", is_notification=True)

            attach = self._rpc("tools/call", {"name": "open_serial_port", "arguments": {"port_name": "COM3", "baudrate": 115200, "access_mode": "control"}})
            self.assertFalse(attach["result"].get("isError", False))
            self.assertIn("shared_control", attach["result"]["content"][0]["text"])

            send = self._rpc("tools/call", {"name": "send_serial_data", "arguments": {"port_name": "COM3", "data": "AT", "append_crlf": True}})
            self.assertFalse(send["result"].get("isError", False))

            read_tx = self._rpc("tools/call", {"name": "read_serial_data", "arguments": {"port_name": "COM3", "include_tx": True}})
            self.assertFalse(read_tx["result"].get("isError", False))
            self.assertIn("[TX]", read_tx["result"]["content"][0]["text"])

            lines = self._rpc("tools/call", {"name": "set_serial_lines", "arguments": {"port_name": "COM3", "dtr": True, "rts": False}})
            self.assertFalse(lines["result"].get("isError", False))
            lines_payload = json.loads(lines["result"]["content"][0]["text"])
            self.assertTrue(lines_payload.get("dtr"))
            self.assertFalse(lines_payload.get("rts"))

            # Verify compact hil_serial routes cleanly through collaborative bridge
            ui_compact = self._rpc("tools/call", {"name": "hil_serial", "arguments": {"action": "ui_state"}})
            self.assertFalse(ui_compact["result"].get("isError", False))
            self.assertEqual(json.loads(ui_compact["result"]["content"][0]["text"]).get("owner"), "desktop-ui")

            reconf = self._rpc("tools/call", {"name": "reconfigure_serial", "arguments": {"port_name": "COM3", "baudrate": 921600, "parity": "N"}})
            self.assertFalse(reconf["result"].get("isError", False))
            self.assertIn("921600", reconf["result"]["content"][0]["text"])

            detach = self._rpc("tools/call", {"name": "close_serial_port", "arguments": {"port_name": "COM3"}})
            self.assertFalse(detach["result"].get("isError", False))
            self.assertIn("detached", detach["result"]["content"][0]["text"])
        finally:
            bridge.close()


if __name__ == "__main__":
    unittest.main()
