"""AI-friendly compact MCP toolset, compound atomic actions, token-budget spilling, and actionable error hints.

Reduces MCP tools/list schema overhead by ~80% (54 flat tools -> 8 high-cohesion routed tools)
while remaining 100% backward compatible with all 54 legacy tool names.
"""

from __future__ import annotations

import base64
import json
import os
import re
import struct
import tempfile
import time
from typing import Any, Callable, Dict, List, Optional

DEFAULT_MAX_CHARS = 8000

MCP_AI_INSTRUCTIONS = (
    "AI-HIL Debugger Hardware MCP (compact mode): "
    "Prefer single-turn compound actions to minimize round-trips: "
    "(1) Use `hil_diagnose` for one-shot board triage (probes + core regs + HardFault + serial tail); "
    "(2) Use `hil_probe(action='batch_read_mem', reads=[...], format='hexdump')` to read multiple memory regions in 1 call; "
    "(3) Use `hil_serial(action='send_and_expect', data='...', expect='OK', timeout_ms=2000)` instead of send+poll loops. "
    "SWD operations are mutually exclusive with active RTT/JScope streams; stop streams via `hil_stream` before SWD reads/flashing."
)

COMPACT_MCP_TOOLS: List[Dict[str, Any]] = [
    {
        "name": "hil_probe",
        "description": "SWD probe & memory operations: list probes, read/batch-read/write memory, read core registers, reset, dump/load binary. Prefer batch_read_mem with format='hexdump' or 'u32' to save tokens.",
        "annotations": {
            "title": "SWD Probe & Memory",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "read_mem", "batch_read_mem", "write_mem", "write_byte", "core_regs", "reset", "dump", "load"],
                },
                "address": {"type": "string", "description": "Hex/dec address e.g. 0x20000000"},
                "count": {"type": "integer", "description": "Bytes to read (1..4096)"},
                "value": {"type": "string", "description": "Value to write (u32 or u8 hex/dec)"},
                "reads": {
                    "type": "array",
                    "description": "For batch_read_mem: list of {address, count, label?}",
                    "items": {
                        "type": "object",
                        "properties": {
                            "address": {"type": "string"},
                            "count": {"type": "integer"},
                            "label": {"type": "string"},
                        },
                        "required": ["address", "count"],
                    },
                },
                "format": {"type": "string", "enum": ["hexdump", "u32", "b64", "raw"], "description": "Output format (default: hexdump)"},
                "file_path": {"type": "string"},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "frequency": {"type": "integer"},
                "halt": {"type": "boolean"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_diagnose",
        "description": "One-shot read-only hardware triage: collects connected SWD probes, serial ports, Cortex-M core registers, HardFault CFSR/HFSR/BFAR decode, and recent serial log tail in a single call.",
        "annotations": {
            "title": "One-Shot Board Triage",
            "readOnlyHint": True,
            "destructiveHint": False,
            "idempotentHint": True,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "port_name": {"type": "string", "description": "Optional serial port to include recent log tail"},
                "include_hardfault": {"type": "boolean", "description": "Default true"},
            },
        },
    },
    {
        "name": "hil_serial",
        "description": "Serial port operations: list, open, close, send, read, send_and_expect (1-turn command + wait for regex/keyword reply), snapshot, reset, lines, reconfigure.",
        "annotations": {
            "title": "Serial Terminal & Expect",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "open", "close", "send", "read", "send_and_expect", "snapshot", "reset", "lines", "reconfigure", "ui_state"],
                },
                "port_name": {"type": "string"},
                "baudrate": {"type": "integer"},
                "data": {"type": "string", "description": "Payload to send"},
                "is_hex": {"type": "boolean"},
                "expect": {"type": "string", "description": "For send_and_expect: regex or substring to wait for"},
                "timeout_ms": {"type": "integer", "description": "For send_and_expect: max wait ms (default 2000)"},
                "clear_buffer": {"type": "boolean"},
                "mode": {"type": "string"},
                "dtr": {"type": "boolean"},
                "rts": {"type": "boolean"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_flash",
        "description": "Firmware flashing & binary image tools: flash_firmware (SWD), inspect image, merge_bin, merge_hex, acknowledge_recovery.",
        "annotations": {
            "title": "Firmware Flash & Merge",
            "readOnlyHint": False,
            "destructiveHint": True,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["flash", "inspect", "merge_bin", "merge_hex", "recover"]},
                "file_path": {"type": "string"},
                "output_path": {"type": "string"},
                "files": {"type": "array", "items": {"type": "object"}},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "pack_path": {"type": "string"},
                "frequency": {"type": "integer"},
                "base_address": {"type": "string"},
                "confirmation": {"type": "string"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_svd",
        "description": "CMSIS-SVD peripheral register explorer: list devices/peripherals/registers, read single/all registers, write register/bitfield, import .pack/.svd.",
        "annotations": {
            "title": "SVD Register Inspector",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["devices", "peripherals", "registers", "read", "read_all", "write", "write_field", "import_pack"]},
                "target_device": {"type": "string"},
                "peripheral": {"type": "string"},
                "address": {"type": "string"},
                "value": {"type": "string"},
                "bit_offset": {"type": "integer"},
                "bit_width": {"type": "integer"},
                "pack_path": {"type": "string"},
                "probe_id": {"type": "string"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_test",
        "description": "Automated HIL test sequencer: validate YAML/JSON plan, run, get status/events/report, or stop an active run.",
        "annotations": {
            "title": "HIL Test Sequencer",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["validate", "run", "status", "events", "report", "stop"]},
                "file": {"type": "string"},
                "document": {"type": "object"},
                "parameters": {"type": "object"},
                "run_id": {"type": "string"},
                "after": {"type": "integer"},
                "limit": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_analyze",
        "description": "Read-only offline firmware & trace analysis: ELF/MAP resources, AXF symbols, RTOS detection, instrumentation, crash bundle, power capture, async analysis jobs.",
        "annotations": {
            "title": "Firmware & Trace Analyzer",
            "readOnlyHint": True,
            "destructiveHint": False,
            "idempotentHint": True,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["capabilities", "resources", "symbols", "rtos", "instrumentation", "crash", "power", "start_job", "job_status", "job_result", "stop_job"],
                },
                "file_path": {"type": "string"},
                "axf_path": {"type": "string"},
                "operation": {"type": "string"},
                "arguments": {"type": "object"},
                "job_id": {"type": "string"},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_stream",
        "description": "Manage real-time SWD streams (SEGGER RTT / JScope variable sampling). Stop active streams before running exclusive SWD operations.",
        "annotations": {
            "title": "RTT & JScope Stream Control",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["start_rtt", "stop_rtt", "start_jscope", "stop_jscope"]},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "variables": {"type": "array", "items": {"type": "object"}},
                "interval_ms": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
]

COMPACT_TOOL_NAMES = {t["name"] for t in COMPACT_MCP_TOOLS}


def format_compact_hexdump(address: int, raw: bytes) -> str:
    """Compact 16-byte aligned hexdump that uses ~70% fewer tokens than JSON int arrays."""
    lines: List[str] = []
    for off in range(0, len(raw), 16):
        chunk = raw[off : off + 16]
        hex_part = " ".join(f"{b:02X}" for b in chunk)
        ascii_part = "".join(chr(b) if 32 <= b <= 126 else "." for b in chunk)
        lines.append(f"0x{address + off:08X}: {hex_part:<47} |{ascii_part}|")
    return "\n".join(lines)


def format_memory_payload(address: int, raw: bytes, fmt: str = "hexdump") -> Dict[str, Any]:
    fmt = (fmt or "hexdump").lower()
    base = {"address": f"0x{address:08X}", "count": len(raw), "format": fmt}
    if fmt == "b64":
        base["bytes_b64"] = base64.b64encode(raw).decode("ascii")
    elif fmt == "u32":
        n_words = len(raw) // 4
        words = struct.unpack(f"<{n_words}I", raw[: n_words * 4]) if n_words else ()
        base["words_u32"] = [f"0x{w:08X}" for w in words]
    elif fmt == "raw":
        base["bytes"] = list(raw)
    else:
        base["hexdump"] = format_compact_hexdump(address, raw)
    return base


def build_actionable_error(error: Any, tool_name: str = "tool") -> Dict[str, Any]:
    """Attach an actionable recovery hint so AI agents can self-heal on the very next turn."""
    msg = str(error)
    lower = msg.lower()
    hint: Optional[str] = None
    if "occupied by rtt/jscope" in lower:
        hint = "Call hil_stream(action='stop_rtt') or hil_stream(action='stop_jscope') first, then retry."
    elif "no debug probe connected" in lower:
        hint = "Check USB connection and call hil_probe(action='list') to verify probe visibility."
    elif "multiple probes are connected" in lower:
        hint = "Call hil_probe(action='list') and pass an explicit `probe_id` argument."
    elif "aligned address" in lower:
        hint = "32-bit SWD writes require a 4-byte aligned address (address % 4 == 0), or use action='write_byte'."
    elif "not open" in lower or "port" in lower and "not found" in lower:
        hint = "Call hil_serial(action='list') to see available ports and open one with hil_serial(action='open')."
    elif "recovery" in lower and "flash" in lower:
        hint = "Verify board power/reset state, then call hil_flash(action='recover', probe_id=..., confirmation='board_recovery_verified')."

    payload: Dict[str, Any] = {"error": f"{tool_name}: {msg}"}
    if hint:
        payload["hint"] = hint
    return {
        "content": [{"type": "text", "text": json.dumps(payload, ensure_ascii=False, separators=(",", ":"))}],
        "isError": True,
    }


def apply_token_budget(text: str, tool_name: str, max_chars: int = DEFAULT_MAX_CHARS) -> str:
    """Prevent context-window overflow by spilling oversized outputs to a temp file."""
    if max_chars <= 0 or len(text) <= max_chars:
        return text
    spill_dir = os.path.join(tempfile.gettempdir(), "ai-hil-mcp-spill")
    os.makedirs(spill_dir, exist_ok=True)
    safe_name = re.sub(r"[^a-zA-Z0-9_-]", "_", tool_name or "tool")
    spill_path = os.path.join(spill_dir, f"{safe_name}_{int(time.time() * 1000)}.txt")
    try:
        with open(spill_path, "w", encoding="utf-8") as f:
            f.write(text)
    except Exception:
        spill_path = "<failed to write spill file>"

    head_len = int(max_chars * 0.7)
    tail_len = max(200, max_chars - head_len - 240)
    omitted = len(text) - head_len - tail_len
    return (
        f"{text[:head_len]}\n"
        f"... [TRUNCATED {omitted} chars to protect AI context window; full output saved to: {spill_path}] ...\n"
        f"{text[-tail_len:]}"
    )


def dispatch_compact_tool(
    name: str,
    args: Dict[str, Any],
    legacy_dispatch: Callable[[str, Dict[str, Any]], Any],
    probe_pool_cls: Any,
    pyocd_cls: Any,
    serial_cls: Any,
) -> Any:
    """Route the 8 compact AI-friendly tools to compound or legacy handlers."""
    action = str(args.get("action") or "").strip().lower()

    if name == "hil_probe":
        if action == "list":
            return legacy_dispatch("list_probes", args)
        if action == "core_regs":
            return legacy_dispatch("read_core_registers", args)
        if action == "reset":
            return legacy_dispatch("reset_target", args)
        if action == "write_mem":
            return legacy_dispatch("write_memory", args)
        if action == "write_byte":
            return legacy_dispatch("write_memory_byte", args)
        if action == "dump":
            return legacy_dispatch("dump_memory_to_file", args)
        if action == "load":
            return legacy_dispatch("load_file_to_memory", args)
        if action == "read_mem":
            addr = int(str(args["address"]).strip(), 0)
            count = int(args.get("count", 64))
            fmt = str(args.get("format", "hexdump"))
            res = pyocd_cls.read_memory(
                addr, count, args.get("probe_id"), args.get("target_override"),
                frequency=args.get("frequency"), compact=True,
            )
            raw = base64.b64decode(res["bytes_b64"])
            return format_memory_payload(addr, raw, fmt)
        if action == "batch_read_mem":
            reads = args.get("reads") or []
            if not isinstance(reads, list) or not reads:
                raise ValueError("batch_read_mem requires a non-empty `reads` array")
            if len(reads) > 32:
                raise ValueError("batch_read_mem supports at most 32 regions per call")
            fmt = str(args.get("format", "hexdump"))

            def _do_batch(target):
                results = []
                for item in reads:
                    addr = int(str(item["address"]).strip(), 0)
                    count = int(item.get("count", 16))
                    if count < 1 or count > 4096:
                        raise ValueError(f"Invalid count {count} for 0x{addr:08X}")
                    if (addr % 4 == 0) and (count % 4 == 0):
                        words = target.read_memory_block32(addr, count // 4)
                        raw = struct.pack(f"<{len(words)}I", *words)
                    else:
                        raw = bytes(target.read_memory_block8(addr, count))
                    entry = format_memory_payload(addr, raw, fmt)
                    if item.get("label"):
                        entry["label"] = item["label"]
                    results.append(entry)
                return results

            t0 = time.monotonic()
            items = probe_pool_cls.execute_with_session(
                args.get("probe_id"), args.get("target_override"), args.get("frequency"), None, _do_batch
            )
            return {"elapsed_ms": round((time.monotonic() - t0) * 1000.0, 2), "results": items}
        raise ValueError(f"Unknown hil_probe action: {action}")

    if name == "hil_diagnose":
        report: Dict[str, Any] = {"timestamp": int(time.time())}
        try:
            report["probes"] = pyocd_cls.list_probes()
        except Exception as e:
            report["probes_error"] = str(e)
        try:
            report["serial_ports"] = serial_cls.list_ports()
        except Exception as e:
            report["serial_error"] = str(e)
        if report.get("probes"):
            try:
                if args.get("include_hardfault", True):
                    report["hardfault"] = legacy_dispatch("diagnose_hardfault", args)
                else:
                    report["core_registers"] = legacy_dispatch("read_core_registers", args)
            except Exception as e:
                report["swd_error"] = str(e)
        else:
            report["swd_status"] = "no_probe_connected"
        if args.get("port_name"):
            try:
                report["serial_tail"] = legacy_dispatch("read_serial_data", {"port_name": args["port_name"], "clear_buffer": False})
            except Exception as e:
                report["serial_tail_error"] = str(e)
        return report

    if name == "hil_serial":
        if action == "send_and_expect":
            port_name = args.get("port_name")
            if not port_name:
                raise ValueError("send_and_expect requires `port_name`")
            payload = str(args.get("data", ""))
            expect_pat = str(args.get("expect", ""))
            timeout_ms = max(100, min(int(args.get("timeout_ms", 2000)), 30000))
            # Clear stale RX buffer before sending command so we only match fresh reply
            try:
                legacy_dispatch("read_serial_data", {"port_name": port_name, "clear_buffer": True})
            except Exception:
                pass
            legacy_dispatch("send_serial_data", {
                "port_name": port_name,
                "data": payload,
                "is_hex": bool(args.get("is_hex", False)),
            })
            deadline = time.monotonic() + (timeout_ms / 1000.0)
            t0 = time.monotonic()
            collected = []
            matched = False
            rx_regex = re.compile(expect_pat) if expect_pat else None
            while time.monotonic() < deadline:
                chunk_res = legacy_dispatch("read_serial_data", {"port_name": port_name, "clear_buffer": True})
                chunk_text = chunk_res.get("data", "") if isinstance(chunk_res, dict) else str(chunk_res or "")
                if chunk_text:
                    collected.append(chunk_text)
                    joined = "".join(collected)
                    if rx_regex and rx_regex.search(joined):
                        matched = True
                        break
                    if not rx_regex and len(joined) > 0:
                        matched = True
                        break
                time.sleep(0.025)
            return {
                "port_name": port_name,
                "matched": matched,
                "expect": expect_pat,
                "elapsed_ms": round((time.monotonic() - t0) * 1000.0, 1),
                "output": "".join(collected),
            }
        mapping = {
            "list": "list_serial_ports",
            "open": "open_serial_port",
            "close": "close_serial_port",
            "send": "send_serial_data",
            "read": "read_serial_data",
            "snapshot": "get_serial_snapshot",
            "reset": "reset_serial",
            "lines": "set_serial_lines",
            "reconfigure": "reconfigure_serial",
            "ui_state": "get_ui_state",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_serial action: {action}")

    if name == "hil_flash":
        mapping = {
            "flash": "flash_firmware",
            "inspect": "inspect_firmware_file",
            "merge_bin": "merge_bin_files",
            "merge_hex": "merge_hex_files",
            "recover": "acknowledge_flash_recovery",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_flash action: {action}")

    if name == "hil_svd":
        mapping = {
            "devices": "svd_get_devices",
            "peripherals": "svd_get_peripherals",
            "registers": "svd_get_registers",
            "read": "svd_read_register",
            "read_all": "svd_read_all_registers",
            "write": "svd_write_register",
            "write_field": "svd_write_field",
            "import_pack": "svd_import_pack",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_svd action: {action}")

    if name == "hil_test":
        mapping = {
            "validate": "validate_hiltest",
            "run": "run_hiltest",
            "status": "get_hiltest_status",
            "events": "get_hiltest_events",
            "report": "get_hiltest_report",
            "stop": "stop_hiltest",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_test action: {action}")

    if name == "hil_analyze":
        mapping = {
            "capabilities": "get_debug_capabilities",
            "resources": "analyze_firmware_resources",
            "symbols": "parse_axf_symbols",
            "rtos": "detect_rtos_kernel",
            "instrumentation": "analyze_instrumentation",
            "crash": "analyze_crash_bundle",
            "power": "analyze_power_capture",
            "start_job": "start_debug_analysis",
            "job_status": "get_debug_analysis_status",
            "job_result": "get_debug_analysis_result",
            "stop_job": "stop_debug_analysis",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_analyze action: {action}")

    if name == "hil_stream":
        mapping = {
            "start_rtt": "start_rtt",
            "stop_rtt": "stop_rtt",
            "start_jscope": "start_jscope_sampling",
            "stop_jscope": "stop_jscope_sampling",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_stream action: {action}")

    raise ValueError(f"Unknown compact tool: {name}")
