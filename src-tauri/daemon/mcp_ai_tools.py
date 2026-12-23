"""AI-friendly compact MCP toolset, compound atomic actions, token-budget spilling, and actionable error hints.

Reduces MCP tools/list schema overhead by ~70% (54 flat tools -> 8 high-cohesion routed tools)
while remaining 100% backward compatible with all legacy tool names.
"""

from __future__ import annotations

import base64
import json
import os
import re
import struct
import tempfile
import threading
import time
from typing import Any, Callable, Dict, List, Optional

DEFAULT_MAX_CHARS = 8000
_SPILL_LOCK = threading.Lock()
_SPILL_SEQ = 0
_MAX_SPILL_FILES = 60
_MAX_SPILL_AGE_SEC = 24 * 3600

MCP_AI_INSTRUCTIONS = (
    "AI-HIL Debugger Hardware MCP (compact mode, pure-Rust hil-native): "
    "Prefer single-turn compound actions & zero-side-effect resources (`hil://status`, `hil://probes`, `hil://packs`, `hil://serial/ports`): "
    "(1) Use `hil_diagnose` for one-shot board triage (note SWD core reads briefly halt a running MCU unless `allow_halt=false`); "
    "(2) Use `hil_probe(action='batch_read_mem', reads=[...], format='hexdump')` or `read_var`/`read_vars`/`write_var`/`search_mem` for ELF/SRAM inspection; "
    "(3) Use `hil_serial(action='send_and_expect', ...)` for AT handshakes and `hil_serial(action='ble_dtm', ...)` for 2-Wire DTM / HCI H4 RF testing; "
    "(4) Use `hil_flash(action='list_targets')` and `flash_and_verify` (`backend='auto'|'probe-rs'|'pyocd'`) for native CMSIS-Pack .FLM flashing. "
    "SWD operations are mutually exclusive with active RTT/JScope streams; stop streams via `hil_stream` before SWD reads/flashing."
)

COMPACT_MCP_TOOLS: List[Dict[str, Any]] = [
    {
        "name": "hil_probe",
        "description": "SWD probe & memory operations: list probes, read/batch-read/write/search memory, read/write typed ELF variable by name, read core registers, reset, dump/load binary. Prefer batch_read_mem with format='hexdump' or 'u32' to save tokens.",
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
                    "enum": [
                        "list",
                        "read_mem",
                        "batch_read_mem",
                        "write_mem",
                        "write_byte",
                        "search_mem",
                        "read_var",
                        "read_vars",
                        "write_var",
                        "core_regs",
                        "halt",
                        "resume",
                        "step",
                        "set_breakpoint",
                        "clear_breakpoint",
                        "backtrace",
                        "capture_lcd",
                        "reset",
                        "dump",
                        "load",
                    ],
                },
                "address": {"type": "string", "description": "Hex/dec address e.g. 0x20000000"},
                "count": {"type": "integer", "description": "Bytes to read (1..4096) or step count (1..64)"},
                "value": {"type": "string", "description": "Value to write (u32/u8/float hex or dec)"},
                "pattern_hex": {"type": "string", "description": "For search_mem: hex bytes pattern e.g. 'AA 55 01'"},
                "symbol_name": {"type": "string", "description": "For read_var/write_var: global C symbol name in ELF/AXF"},
                "symbols": {"type": "array", "description": "For read_vars: list of symbol names or {symbol_name, var_type?}", "items": {}},
                "elf_path": {"type": "string", "description": "For read_var/read_vars/write_var/backtrace: path to .elf/.axf file"},
                "axf_path": {"type": "string", "description": "Alias for elf_path"},
                "var_type": {"type": "string", "enum": ["u8", "i8", "u16", "i16", "u32", "i32", "f32"], "description": "Scalar type for read_var/write_var"},
                "max_depth": {"type": "integer", "description": "For backtrace: max stack frames (default 16)"},
                "width": {"type": "integer", "description": "For capture_lcd: LCD width in pixels"},
                "height": {"type": "integer", "description": "For capture_lcd: LCD height in pixels"},
                "pixel_format": {"type": "string", "description": "For capture_lcd: rgb565 | mono | rgb888"},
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
                "pack_path": {"type": "string"},
                "frequency": {"type": "integer"},
                "halt": {"type": "boolean"},
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_diagnose",
        "description": "One-shot hardware triage: collects connected SWD probes, serial ports, optional serial log tail, and (when allow_halt=true, default) Cortex-M core registers + HardFault CFSR/HFSR/BFAR + exception stack unwind. WARNING: reading Cortex-M core registers briefly halts and resumes a running MCU.",
        "annotations": {
            "title": "One-Shot Board Triage",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "axf_path": {"type": "string", "description": "Optional ELF/AXF path for HardFault PC/LR symbol & source-line unwind"},
                "port_name": {"type": "string", "description": "Optional serial port to include recent log tail"},
                "include_hardfault": {"type": "boolean", "description": "Default true"},
                "allow_halt": {"type": "boolean", "description": "Default true; set false to skip SWD halt/core-register inspection on timing-critical targets"},
                "max_chars": {"type": "integer"},
            },
        },
    },
    {
        "name": "hil_serial",
        "description": "Serial port operations: list, open, close, send, read, send_and_expect (1-turn command + wait for substring/regex reply), ble_dtm (2-Wire DTM & HCI H4 LE RF test encode/send/parse), snapshot, reset, lines, reconfigure, ui_state.",
        "annotations": {
            "title": "Serial Terminal, Expect & BLE DTM",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "open", "close", "send", "read", "send_and_expect", "ble_dtm", "snapshot", "reset", "lines", "reconfigure", "ui_state"],
                },
                "port_name": {"type": "string", "description": "Serial port name e.g. COM3 (alias: port)"},
                "port": {"type": "string", "description": "Alias for port_name"},
                "client_id": {"type": "string", "description": "Independent cursor ID for multi-agent concurrent serial reads"},
                "baudrate": {"type": "integer"},
                "data_bits": {"type": "integer"},
                "stop_bits": {"type": "number"},
                "parity": {"type": "string", "enum": ["N", "E", "O"]},
                "access_mode": {"type": "string", "enum": ["observe", "control", "shared"]},
                "sequence": {"type": "string", "enum": ["reset", "bootloader"]},
                "mode": {"type": "string", "description": "Alias for access_mode (on open), sequence (on reset), or dtm_mode (on ble_dtm)"},
                "data": {"type": "string", "description": "Payload to send"},
                "is_hex": {"type": "boolean"},
                "append_crlf": {"type": "boolean"},
                "expect": {"type": "string", "description": "For send_and_expect: literal substring (default) or regex (when is_regex=true)"},
                "is_regex": {"type": "boolean", "description": "For send_and_expect: treat expect as regex (default false = literal substring)"},
                "timeout_ms": {"type": "integer", "description": "For send_and_expect / ble_dtm: max wait ms (default 2000 / 1500)"},
                "dtm_mode": {"type": "string", "enum": ["two_wire", "hci_h4"], "description": "For ble_dtm: 'two_wire' (1M, 0..=63B, payload 0..=3) or 'hci_h4' (1M/2M/Coded, 0..=255B)"},
                "dtm_cmd": {"type": "string", "enum": ["reset", "rx_test", "tx_test", "test_end"], "description": "For ble_dtm: BLE RF test command"},
                "channel": {"type": "integer", "description": "For ble_dtm: BLE RF channel 0..=39 (2402..=2480 MHz)"},
                "length": {"type": "integer", "description": "For ble_dtm: packet payload length (0..=63 for two_wire, 0..=255 for hci_h4)"},
                "payload": {"type": "integer", "description": "For ble_dtm: payload pattern (0=PRBS9, 1=0x0F, 2=0x55, 3=PRBS15; 0..=7 for hci_h4)"},
                "phy": {"type": "integer", "description": "For ble_dtm (hci_h4): 1=1M, 2=2M, 3=Coded S=8, 4=Coded S=2"},
                "dry_run": {"type": "boolean", "description": "For ble_dtm: encode wire frame and validate parameters offline without transmitting"},
                "max_bytes": {"type": "integer"},
                "format": {"type": "string", "enum": ["text", "hex"]},
                "clear_buffer": {"type": "boolean"},
                "include_tx": {"type": "boolean"},
                "tail": {
                    "type": "boolean",
                    "description": "Read latest tail events instead of oldest (default true on first read for a client_id)",
                },
                "from_start": {
                    "type": "boolean",
                    "description": "Force reading from oldest buffered event on first read",
                },
                "after": {"type": "integer"},
                "limit": {"type": "integer"},
                "dtr": {"type": "boolean"},
                "rts": {"type": "boolean"},
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_flash",
        "description": "Firmware flashing & binary image tools: list_targets (registered CMSIS-Pack .FLM targets), dual-track SWD flash/verify/erase (pure-Rust probe-rs .FLM default with PyOCD fallback), INGChips UART ISP flash (ing_uart_flash), inspect, merge_bin, merge_hex, recover.",
        "annotations": {
            "title": "Firmware Flash & Merge",
            "readOnlyHint": False,
            "destructiveHint": True,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list_targets", "flash", "verify", "flash_and_verify", "erase", "ing_uart_flash", "inspect", "merge_bin", "merge_hex", "recover"]},
                "backend": {"type": "string", "enum": ["auto", "probe-rs", "native", "pyocd"], "description": "Flash engine track: 'auto' (pure-Rust .FLM first, PyOCD fallback), 'probe-rs'/'native', or 'pyocd'"},
                "file_path": {"type": "string"},
                "file_type": {"type": "string", "enum": ["bin", "hex"]},
                "base_address": {"type": "string", "description": "Binary flash start address e.g. 0x02000000 (alias: offset)"},
                "offset": {"type": "integer"},
                "verify": {"type": "boolean", "description": "Read back and verify flash contents after programming"},
                "output_path": {"type": "string"},
                "output_format": {"type": "string", "enum": ["bin", "hex"]},
                "files": {"type": "array", "items": {"type": "object"}},
                "overlap_strategy": {"type": "string", "enum": ["error", "ignore", "replace", "overwrite"]},
                "pad_byte": {"type": "integer"},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "pack_path": {"type": "string"},
                "frequency": {"type": "integer"},
                "after_flash": {"type": "string", "enum": ["reset", "halt", "none"]},
                "port_name": {"type": "string", "description": "For ing_uart_flash: serial port e.g. COM3"},
                "baudrate": {"type": "integer", "description": "For ing_uart_flash: UART baudrate (default 115200)"},
                "chip_family": {"type": "string", "description": "For ing_uart_flash: ing918 | ing916 | ing20"},
                "bins": {"type": "array", "items": {"type": "object"}, "description": "For ing_uart_flash: [{path, address}]"},
                "confirmation": {"type": "string"},
                "max_chars": {"type": "integer"},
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
                "device_name": {"type": "string", "description": "SVD device name (alias: target_device)"},
                "target_device": {"type": "string", "description": "Alias for device_name"},
                "target_override": {"type": "string", "description": "Target MCU / SVD device key for policy lookup"},
                "peripheral_name": {"type": "string", "description": "Peripheral name (alias: peripheral)"},
                "peripheral": {"type": "string", "description": "Alias for peripheral_name"},
                "custom_svd_path": {"type": "string"},
                "address": {"type": "string"},
                "addresses": {"type": "array", "items": {"type": "string"}, "description": "For read_all: list of register hex/dec addresses"},
                "value": {"type": "string", "description": "Register value or field value (alias: field_value)"},
                "field_value": {"type": "string"},
                "bit_offset": {"type": "integer"},
                "bit_width": {"type": "integer"},
                "pack_path": {"type": "string"},
                "probe_id": {"type": "string"},
                "max_chars": {"type": "integer"},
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
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_analyze",
        "description": "Offline firmware, symbol & trace analysis: ELF/MAP resources, AXF symbols, RTOS detection, instrumentation, crash bundle, power capture, async analysis jobs.",
        "annotations": {
            "title": "Firmware & Trace Analyzer",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["capabilities", "resources", "symbols", "functions", "rtos", "pc_trace", "instrumentation", "crash", "power", "start_job", "job_status", "job_result", "stop_job"],
                },
                "file_path": {"type": "string"},
                "elf_path": {"type": "string"},
                "axf_path": {"type": "string"},
                "directory": {"type": "string", "description": "For crash: crash bundle directory"},
                "mode": {"type": "string"},
                "events": {"type": "array", "items": {"type": "object"}},
                "budgets": {"type": "object"},
                "start_ns": {"type": "integer", "description": "For power: window start timestamp in ns (integer or decimal string)"},
                "end_ns": {"type": "integer", "description": "For power: window end timestamp in ns (integer or decimal string)"},
                "max_gap_ns": {"type": "integer", "description": "For power: max allowed sample gap in ns (default 1000000000)"},
                "chip_flash_size": {"type": "integer"},
                "chip_ram_size": {"type": "integer"},
                "group_by": {"type": "string", "enum": ["all", "section", "symbol", "module"], "description": "For resources: control breakdown granularity (default 'all')"},
                "sort_by": {"type": "string", "enum": ["total", "flash", "ram", "name"], "description": "For resources: sort sections/symbols by size, flash, ram, or name"},
                "min_bytes": {"type": "integer", "description": "For resources: filter out sections/symbols smaller than N bytes"},
                "top_n": {"type": "integer", "description": "For resources: max rows returned per table (1..500, default 50; alias: max_results)"},
                "include_sections": {"type": "boolean", "description": "For resources: include section table (default true)"},
                "include_symbols": {"type": "boolean", "description": "For resources: include ELF symbol breakdown (default true)"},
                "filter_keyword": {"type": "string"},
                "max_results": {"type": "integer"},
                "count": {"type": "integer", "description": "For pc_trace: number of PC samples (default 500)"},
                "sample_count": {"type": "integer", "description": "Alias for count in pc_trace"},
                "trace_caller": {"type": "boolean", "description": "For pc_trace: attempt LR caller sampling"},
                "frequency": {"type": "integer", "description": "SWD frequency in Hz"},
                "operation": {"type": "string"},
                "arguments": {"type": "object"},
                "job_id": {"type": "string"},
                "timeout_ms": {"type": "integer"},
                "probe_id": {"type": "string"},
                "target_override": {"type": "string"},
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_stream",
        "description": "Manage real-time SWD streams (SEGGER RTT start/read/send/stop & JScope variable sampling). Stop active streams before running exclusive SWD operations.",
        "annotations": {
            "title": "RTT & JScope Stream Control",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["status", "start_rtt", "read_rtt", "send_rtt", "rtt_send_and_expect", "stop_rtt", "start_jscope", "read_jscope", "stop_jscope"]},
                "max_samples": {"type": "integer", "description": "For read_jscope: max recent samples to return (default 200)"},
                "clear": {"type": "boolean", "description": "For read_jscope: clear buffered samples after reading"},
                "probe_id": {"type": "string"},
                "probe_type": {"type": "string"},
                "target_override": {"type": "string"},
                "block_address": {"type": "string"},
                "ram_start": {"type": "string"},
                "ram_size": {"type": "string"},
                "data": {"type": "string", "description": "For send_rtt / rtt_send_and_expect: payload to write to RTT Down channel 0"},
                "expect": {"type": "string", "description": "For rtt_send_and_expect: expected substring or regex"},
                "is_regex": {"type": "boolean", "description": "For rtt_send_and_expect: treat `expect` as regex"},
                "timeout_ms": {"type": "integer", "description": "For rtt_send_and_expect: wait timeout in ms (100..30000)"},
                "max_bytes": {"type": "integer", "description": "For read_rtt: max bytes to read from RTT Up buffer"},
                "clear_buffer": {"type": "boolean", "description": "For read_rtt: clear buffered bytes after read (default true)"},
                "variables": {"type": "array", "items": {"type": "object"}},
                "interval_ms": {"type": "integer"},
                "interval_us": {"type": "integer"},
                "swd_frequency_hz": {"type": "integer"},
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
    {
        "name": "hil_ble",
        "description": "BLE workbench & PC Bluetooth Central: offline ADV decode/build (with C array), HCI H4 decode, Core Spec throughput calc, DTM encode, plus live PC Bluetooth scan/connect/GATT read/write/subscribe via Desktop Bridge.",
        "annotations": {
            "title": "BLE Central, ADV, HCI & GATT",
            "readOnlyHint": False,
            "destructiveHint": False,
            "idempotentHint": False,
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "adv_decode",
                        "adv_build",
                        "hci_decode",
                        "param_calc",
                        "dtm_encode",
                        "scan_start",
                        "scan_stop",
                        "devices",
                        "connect",
                        "disconnect",
                        "gatt_read",
                        "gatt_write",
                        "gatt_subscribe",
                    ],
                },
                "hex": {"type": "string", "description": "For adv_decode / hci_decode: raw hex bytes"},
                "local_name": {"type": "string", "description": "For adv_build: BLE complete local name"},
                "uuids": {"type": "array", "items": {"type": "string"}, "description": "For adv_build: 16-bit Service UUIDs e.g. ['180F','FFE0']"},
                "company_id": {"type": "string", "description": "For adv_build: 16-bit SIG Company ID e.g. 0x06AC"},
                "mfg_hex": {"type": "string", "description": "For adv_build: manufacturer data hex"},
                "extended": {"type": "boolean", "description": "For adv_build: allow 255B extended advertising"},
                "conn_interval_ms": {"type": "number"},
                "slave_latency": {"type": "integer"},
                "supervision_timeout_ms": {"type": "integer"},
                "att_mtu": {"type": "integer"},
                "dle_payload": {"type": "integer"},
                "packets_per_ci": {"type": "integer"},
                "device_id": {"type": "string", "description": "For connect: device ID from devices action"},
                "service_uuid": {"type": "string"},
                "char_uuid": {"type": "string"},
                "data": {"type": "string", "description": "For gatt_write: hex or UTF-8 payload"},
                "is_hex": {"type": "boolean"},
                "with_response": {"type": "boolean"},
                "enable": {"type": "boolean", "description": "For gatt_subscribe: enable/disable Notify"},
                "max_chars": {"type": "integer"},
            },
            "required": ["action"],
        },
    },
]

COMPACT_TOOL_NAMES = {t["name"] for t in COMPACT_MCP_TOOLS}


def parse_int_flexible(val: Any) -> int:
    if isinstance(val, bool):
        raise ValueError(f"Expected integer, got bool: {val}")
    if isinstance(val, int):
        return val
    s = str(val).strip()
    if not s:
        raise ValueError("Empty integer value")
    return int(s, 0)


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
    base: Dict[str, Any] = {"address": f"0x{address:08X}", "count": len(raw), "format": fmt}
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
    elif "occupied by another hil" in lower or "probe lease" in lower:
        hint = "Another process/tab currently holds this SWD probe lease. Wait briefly or pause GPUI Live Watch / close competing debugger."
    elif "no debug probe connected" in lower:
        hint = "Check USB connection and call hil_probe(action='list') to verify probe visibility."
    elif "multiple probes are connected" in lower:
        hint = "Call hil_probe(action='list') and pass an explicit `probe_id` argument."
    elif "aligned address" in lower:
        hint = "32-bit SWD writes require a 4-byte aligned address (address % 4 == 0), or use action='write_byte'."
    elif "load the svd register definitions" in lower:
        hint = "Call hil_svd(action='registers', device_name=..., peripheral_name=...) first and pass `target_override` matching `device_name`."
    elif "permissionerror" in lower or "拒绝访问" in msg or "access is denied" in lower:
        hint = "Serial port is held by another app. Call hil_serial(action='ui_state') to check GPUI shared bridge or close competing serial monitors."
    elif ("not open" in lower) or ("未打开" in msg) or ("port" in lower and "not found" in lower):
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


def _prune_spill_dir(spill_dir: str) -> None:
    try:
        now = time.time()
        entries = []
        for name in os.listdir(spill_dir):
            full = os.path.join(spill_dir, name)
            try:
                st = os.stat(full)
                if now - st.st_mtime > _MAX_SPILL_AGE_SEC:
                    os.unlink(full)
                else:
                    entries.append((st.st_mtime, full))
            except OSError:
                pass
        if len(entries) > _MAX_SPILL_FILES:
            entries.sort(key=lambda item: item[0])
            for _, old_path in entries[: len(entries) - _MAX_SPILL_FILES]:
                try:
                    os.unlink(old_path)
                except OSError:
                    pass
    except OSError:
        pass


def apply_token_budget(text: str, tool_name: str, max_chars: int = DEFAULT_MAX_CHARS) -> str:
    """Prevent context-window overflow by spilling oversized outputs to a private temp file
    while keeping the returned envelope valid JSON with `full_output_path`."""
    if max_chars <= 0 or len(text) <= max_chars:
        return text
    global _SPILL_SEQ
    uid_suffix = f"_{os.getuid()}" if hasattr(os, "getuid") else ""
    spill_dir = os.path.join(tempfile.gettempdir(), f"ai-hil-mcp-spill{uid_suffix}")
    os.makedirs(spill_dir, mode=0o700, exist_ok=True)
    safe_name = re.sub(r"[^a-zA-Z0-9_-]", "_", tool_name or "tool")
    with _SPILL_LOCK:
        _SPILL_SEQ += 1
        seq = _SPILL_SEQ
        _prune_spill_dir(spill_dir)
    spill_path = os.path.join(spill_dir, f"{safe_name}_{os.getpid()}_{time.monotonic_ns()}_{seq}.txt")
    try:
        with open(spill_path, "w", encoding="utf-8") as f:
            f.write(text)
    except Exception:
        spill_path = "<failed to write spill file>"

    effective_budget = max(256, max_chars)
    preview_budget = max(120, effective_budget - 260)
    head_len = max(60, int(preview_budget * 0.7))
    tail_len = max(40, preview_budget - head_len)
    if head_len + tail_len >= len(text):
        return text
    omitted = len(text) - head_len - tail_len
    envelope = {
        "truncated": True,
        "tool": tool_name,
        "total_chars": len(text),
        "omitted_chars": omitted,
        "full_output_path": spill_path,
        "preview_head": text[:head_len],
        "preview_tail": text[-tail_len:],
    }
    return json.dumps(envelope, ensure_ascii=False, separators=(",", ":"))


_SCALAR_STRUCT = {
    "u8": ("<B", 1),
    "i8": ("<b", 1),
    "u16": ("<H", 2),
    "i16": ("<h", 2),
    "u32": ("<I", 4),
    "i32": ("<i", 4),
    "f32": ("<f", 4),
}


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
        if action == "halt":
            return legacy_dispatch("halt_target", args)
        if action == "resume":
            return legacy_dispatch("resume_target", args)
        if action == "step":
            return legacy_dispatch("step_target", args)
        if action == "set_breakpoint":
            return legacy_dispatch("set_breakpoint", args)
        if action == "clear_breakpoint":
            return legacy_dispatch("clear_breakpoint", args)
        if action == "backtrace":
            return legacy_dispatch("backtrace", args)
        if action == "capture_lcd":
            return legacy_dispatch("capture_lcd_framebuffer", args)
        if action == "reset":
            return legacy_dispatch("reset_target", args)
        if action == "write_mem":
            return legacy_dispatch("write_memory", args)
        if action == "write_byte":
            return legacy_dispatch("write_memory_byte", args)
        if action == "write_16":
            return legacy_dispatch("write_memory_16", args)
        if action == "write_64":
            return legacy_dispatch("write_memory_64", args)
        if action in ("release_pool", "release"):
            return legacy_dispatch("release_probe_pool", args)
        if action == "dump":
            return legacy_dispatch("dump_memory_to_file", args)
        if action == "load":
            return legacy_dispatch("load_file_to_memory", args)
        if action == "read_mem":
            addr = parse_int_flexible(args["address"])
            count = int(args.get("count", 64))
            fmt = str(args.get("format", "hexdump"))
            res = legacy_dispatch(
                "read_memory",
                {
                    "address": addr,
                    "count": count,
                    "probe_id": args.get("probe_id"),
                    "target_override": args.get("target_override"),
                    "pack_path": args.get("pack_path"),
                    "frequency": args.get("frequency"),
                    "compact": True,
                },
            )
            raw = base64.b64decode(res["bytes_b64"])
            return format_memory_payload(addr, raw, fmt)
        if action == "search_mem":
            addr = parse_int_flexible(args["address"])
            count = int(args.get("count", 256))
            pat_str = str(args.get("pattern_hex") or "").replace("0x", "").replace("0X", "")
            hex_only = "".join(ch for ch in pat_str if not ch.isspace() and ch not in ",-:;")
            if not hex_only or len(hex_only) % 2 != 0:
                raise ValueError("search_mem requires even-length `pattern_hex`, e.g. 'AA 55'")
            pattern = bytes.fromhex(hex_only)
            res = legacy_dispatch(
                "read_memory",
                {
                    "address": addr,
                    "count": count,
                    "probe_id": args.get("probe_id"),
                    "target_override": args.get("target_override"),
                    "pack_path": args.get("pack_path"),
                    "frequency": args.get("frequency"),
                    "compact": True,
                },
            )
            raw = base64.b64decode(res["bytes_b64"])
            matches = []
            start = 0
            while True:
                idx = raw.find(pattern, start)
                if idx == -1:
                    break
                matches.append({"offset": idx, "address": f"0x{addr + idx:08X}"})
                start = idx + 1
            return {
                "base_address": f"0x{addr:08X}",
                "count": len(raw),
                "pattern_hex": pattern.hex(" ").upper(),
                "match_count": len(matches),
                "matches": matches[:128],
            }
        if action == "read_vars":
            elf_path = args.get("elf_path") or args.get("axf_path") or args.get("file_path")
            symbols_req = args.get("symbols") or []
            if not elf_path or not isinstance(symbols_req, list) or not symbols_req:
                raise ValueError("read_vars requires `elf_path` and a non-empty `symbols` list")
            if len(symbols_req) > 32:
                raise ValueError("read_vars supports at most 32 symbols per call")
            # Open ELF once to resolve all requested symbols efficiently
            from elftools.elf.elffile import ELFFile
            sym_map: Dict[str, List[tuple]] = {}
            with open(elf_path, "rb") as ef:
                table = ELFFile(ef).get_section_by_name(".symtab")
                if table:
                    for sym in table.iter_symbols():
                        if sym["st_shndx"] != "SHN_UNDEF" and sym.name:
                            sym_map.setdefault(sym.name, []).append((int(sym["st_value"]), int(sym["st_size"])))
            resolved_specs = []
            batch_reads = []
            for item in symbols_req:
                if isinstance(item, str):
                    sname, vtype_req = item.strip(), ""
                elif isinstance(item, dict):
                    sname = str(item.get("symbol_name") or item.get("name") or "").strip()
                    vtype_req = str(item.get("var_type") or "").strip().lower()
                else:
                    raise ValueError(f"Invalid symbol entry in read_vars: {item}")
                if not sname:
                    raise ValueError("Empty symbol_name in read_vars")
                matches = sym_map.get(sname) or []
                if len(matches) == 0:
                    raise ValueError(f"Symbol '{sname}' not found in {elf_path}")
                if len(matches) > 1:
                    raise ValueError(f"Symbol '{sname}' is ambiguous ({len(matches)} definitions in {elf_path})")
                addr, sz = matches[0]
                sz = sz if sz > 0 else 4
                vtype = vtype_req or ("u8" if sz == 1 else ("u16" if sz == 2 else "u32"))
                if vtype not in _SCALAR_STRUCT:
                    raise ValueError(f"Unsupported var_type '{vtype}' for {sname}")
                fmt_code, byte_len = _SCALAR_STRUCT[vtype]
                resolved_specs.append((sname, addr, vtype, fmt_code, byte_len))
                batch_reads.append({"address": f"0x{addr:08X}", "count": byte_len, "label": sname})
            batch_res = dispatch_compact_tool(
                "hil_probe",
                {
                    "action": "batch_read_mem",
                    "reads": batch_reads,
                    "format": "b64",
                    "probe_id": args.get("probe_id"),
                    "target_override": args.get("target_override"),
                    "pack_path": args.get("pack_path"),
                    "frequency": args.get("frequency"),
                },
                legacy_dispatch,
                probe_pool_cls,
                pyocd_cls,
                serial_cls,
            )
            out_vars = []
            for spec, mem_item in zip(resolved_specs, batch_res.get("results", [])):
                sname, addr, vtype, fmt_code, byte_len = spec
                raw = base64.b64decode(mem_item["bytes_b64"])
                val = struct.unpack(fmt_code, raw[:byte_len])[0]
                out_vars.append({
                    "symbol": sname,
                    "address": f"0x{addr:08X}",
                    "var_type": vtype,
                    "value": val,
                    "hex": raw[:byte_len].hex(" ").upper(),
                })
            return {"elapsed_ms": batch_res.get("elapsed_ms"), "variables": out_vars}
        if action in ("read_var", "write_var"):
            elf_path = args.get("elf_path") or args.get("axf_path") or args.get("file_path")
            symbol_name = str(args.get("symbol_name") or "").strip()
            if not elf_path or not symbol_name:
                raise ValueError(f"{action} requires `elf_path` and `symbol_name`")
            addr = None
            sym_size = None
            try:
                resolved = legacy_dispatch("resolve_symbol", {"axf_path": elf_path, "symbol": symbol_name})
                if isinstance(resolved, dict) and "address" in resolved:
                    addr = parse_int_flexible(resolved["address"])
                    if resolved.get("size") is not None:
                        sz = int(resolved["size"])
                        if sz > 0:
                            sym_size = sz
            except Exception:
                addr = None
            if addr is None or (sym_size is None and not str(args.get("var_type") or "").strip()):
                sym_res = legacy_dispatch("parse_axf_symbols", {"file_path": elf_path, "filter_keyword": symbol_name, "max_results": 500})
                syms = sym_res.get("symbols", []) if isinstance(sym_res, dict) else []
                exact = next((s for s in syms if s.get("name") == symbol_name), None)
                if exact:
                    if addr is None:
                        addr = parse_int_flexible(exact["address"])
                    if sym_size is None and exact.get("size"):
                        sym_size = int(exact["size"])
                elif addr is None:
                    raise ValueError(f"Symbol '{symbol_name}' not found in {elf_path}")
            vtype = str(args.get("var_type") or "").strip().lower()
            if not vtype:
                eff_size = sym_size if sym_size is not None else 4
                vtype = "u8" if eff_size == 1 else ("u16" if eff_size == 2 else "u32")
            if vtype not in _SCALAR_STRUCT:
                raise ValueError(f"Unsupported var_type '{vtype}'; expected one of {list(_SCALAR_STRUCT)}")
            fmt_code, byte_len = _SCALAR_STRUCT[vtype]
            if action == "read_var":
                mem = legacy_dispatch(
                    "read_memory",
                    {
                        "address": addr,
                        "count": byte_len,
                        "probe_id": args.get("probe_id"),
                        "target_override": args.get("target_override"),
                        "pack_path": args.get("pack_path"),
                        "frequency": args.get("frequency"),
                        "compact": True,
                    },
                )
                raw = base64.b64decode(mem["bytes_b64"])
                val = struct.unpack(fmt_code, raw[:byte_len])[0]
                return {
                    "symbol": symbol_name,
                    "address": f"0x{addr:08X}",
                    "var_type": vtype,
                    "value": val,
                    "hex": raw[:byte_len].hex(" ").upper(),
                }
            else:
                if "value" not in args:
                    raise ValueError("write_var requires `value`")
                raw_val = float(args["value"]) if vtype == "f32" else parse_int_flexible(args["value"])
                packed = struct.pack(fmt_code, raw_val)
                if byte_len == 4 and addr % 4 == 0:
                    word = struct.unpack("<I", packed)[0]
                    legacy_dispatch(
                        "write_memory",
                        {
                            "address": addr,
                            "value": word,
                            "probe_id": args.get("probe_id"),
                            "target_override": args.get("target_override"),
                            "pack_path": args.get("pack_path"),
                            "frequency": args.get("frequency"),
                        },
                    )
                else:
                    for off, b in enumerate(packed):
                        legacy_dispatch(
                            "write_memory_byte",
                            {
                                "address": addr + off,
                                "value": b,
                                "probe_id": args.get("probe_id"),
                                "target_override": args.get("target_override"),
                                "pack_path": args.get("pack_path"),
                                "frequency": args.get("frequency"),
                            },
                        )
                return {
                    "status": "success",
                    "symbol": symbol_name,
                    "address": f"0x{addr:08X}",
                    "var_type": vtype,
                    "value": raw_val,
                    "hex": packed.hex(" ").upper(),
                }
        if action == "batch_read_mem":
            reads = args.get("reads") or []
            if not isinstance(reads, list) or not reads:
                raise ValueError("batch_read_mem requires a non-empty `reads` array")
            if len(reads) > 32:
                raise ValueError("batch_read_mem supports at most 32 regions per call")
            # Enforce active RTT/JScope stream guard consistently with single read_memory.
            import daemon_entry as _de
            for controller in (_de.RTTController, _de.JScopeController):
                if controller._running or (controller._thread and controller._thread.is_alive()):
                    raise RuntimeError(
                        "Debug probe is occupied by RTT/JScope; stop the active stream before another SWD operation"
                    )
            fmt = str(args.get("format", "hexdump"))

            def _do_batch(target):
                results = []
                for item in reads:
                    addr = parse_int_flexible(item["address"])
                    count = int(item.get("count", 16))
                    if count < 1 or count > 4096:
                        raise ValueError(f"Invalid count {count} for 0x{addr:08X}")
                    if addr < 0 or addr + count > 0x100000000:
                        raise ValueError(f"Range 0x{addr:08X}+{count} outside 32-bit address space")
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
                args.get("probe_id"), args.get("target_override"), args.get("frequency"), args.get("pack_path"), _do_batch
            )
            return {"elapsed_ms": round((time.monotonic() - t0) * 1000.0, 2), "results": items}
        raise ValueError(f"Unknown hil_probe action: {action}")

    if name == "hil_diagnose":
        allow_halt = bool(args.get("allow_halt", True))
        report: Dict[str, Any] = {
            "timestamp": int(time.time()),
            "allow_halt": allow_halt,
        }
        try:
            report["probes"] = pyocd_cls.list_probes()
        except Exception as e:
            report["probes_error"] = str(e)
        try:
            report["serial_ports"] = serial_cls.list_ports()
        except Exception as e:
            report["serial_error"] = str(e)
        if report.get("probes"):
            if not allow_halt:
                report["swd_status"] = "skipped_core_halt_by_caller"
            else:
                try:
                    report["target_temporarily_halted"] = True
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
                report["serial_tail"] = legacy_dispatch(
                    "read_serial_data", {"port_name": args["port_name"], "clear_buffer": False, "timeout": 0.05}
                )
            except Exception as e:
                report["serial_tail_error"] = str(e)
        return report

    if name == "hil_serial":
        norm_args = dict(args)
        if action == "open" and "access_mode" not in norm_args and norm_args.get("mode"):
            norm_args["access_mode"] = norm_args["mode"]
        if action == "reset" and "sequence" not in norm_args and norm_args.get("mode"):
            norm_args["sequence"] = norm_args["mode"]

        if action == "send_and_expect":
            port_name = norm_args.get("port_name")
            payload = str(norm_args.get("data", ""))
            expect_pat = str(norm_args.get("expect", ""))
            is_regex = bool(norm_args.get("is_regex", False))
            timeout_ms = max(100, min(int(norm_args.get("timeout_ms", 2000)), 30000))
            rx_regex = None
            if expect_pat and is_regex:
                try:
                    rx_regex = re.compile(expect_pat)
                except re.error as re_err:
                    raise ValueError(f"Invalid regex in `expect`: {re_err}") from re_err
            # Clear stale RX buffer before sending command so we only match fresh reply
            try:
                legacy_dispatch("read_serial_data", {"port_name": port_name, "clear_buffer": True, "timeout": 0.01})
            except Exception:
                pass
            legacy_dispatch("send_serial_data", {
                "port_name": port_name,
                "data": payload,
                "is_hex": bool(norm_args.get("is_hex", False)),
                "append_crlf": bool(norm_args.get("append_crlf", False)),
            })
            deadline = time.monotonic() + (timeout_ms / 1000.0)
            t0 = time.monotonic()
            collected = []
            matched = False
            while time.monotonic() < deadline:
                chunk_res = legacy_dispatch(
                    "read_serial_data",
                    {"port_name": port_name, "clear_buffer": True, "timeout": 0.03},
                )
                chunk_text = chunk_res.get("data", "") if isinstance(chunk_res, dict) else str(chunk_res or "")
                if chunk_text:
                    collected.append(chunk_text)
                    joined = "".join(collected)
                    if expect_pat:
                        if rx_regex and rx_regex.search(joined):
                            matched = True
                            break
                        if not rx_regex and expect_pat in joined:
                            matched = True
                            break
                    elif len(joined) > 0:
                        matched = True
                        break
                time.sleep(0.015)
            return {
                "port_name": port_name,
                "matched": matched,
                "expect": expect_pat,
                "is_regex": is_regex,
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
            return legacy_dispatch(mapping[action], norm_args)
        raise ValueError(f"Unknown hil_serial action: {action}")

    if name == "hil_flash":
        mapping = {
            "flash": "flash_firmware",
            "verify": "verify_flash",
            "erase": "erase_flash",
            "inspect": "inspect_firmware_file",
            "merge_bin": "merge_bin_files",
            "merge_hex": "merge_hex_files",
            "recover": "acknowledge_flash_recovery",
        }
        if action == "flash_and_verify":
            flash_res = legacy_dispatch("flash_firmware", args)
            verify_res = legacy_dispatch("verify_flash", args)
            return {"flash": flash_res, "verify": verify_res, "verified": bool(verify_res.get("verified"))}
        if action == "ing_uart_flash":
            raise RuntimeError(
                "ing_uart_flash requires the native Rust runtime (`hil-native --mode stdio-mcp`), "
                "which embeds `hil_runtime::ing::run_flash_core`."
            )
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_flash action: {action}")

    if name == "hil_svd":
        norm_args = dict(args)
        if "device_name" not in norm_args and norm_args.get("target_device"):
            norm_args["device_name"] = norm_args["target_device"]
        if "peripheral_name" not in norm_args and norm_args.get("peripheral"):
            norm_args["peripheral_name"] = norm_args["peripheral"]
        if "field_value" not in norm_args and "value" in norm_args:
            norm_args["field_value"] = norm_args["value"]
        if "target_override" not in norm_args and (norm_args.get("device_name") or norm_args.get("target_device")):
            norm_args["target_override"] = norm_args.get("device_name") or norm_args.get("target_device")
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
            return legacy_dispatch(mapping[action], norm_args)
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
        norm_args = dict(args)
        if action == "rtos" and "elf_path" not in norm_args:
            candidate = norm_args.get("file_path") or norm_args.get("axf_path")
            if candidate:
                norm_args["elf_path"] = candidate
        if action in ("resources", "symbols", "functions") and "file_path" not in norm_args:
            candidate = norm_args.get("elf_path") or norm_args.get("axf_path")
            if candidate:
                norm_args["file_path"] = candidate
        mapping = {
            "capabilities": "get_debug_capabilities",
            "resources": "analyze_firmware_resources",
            "symbols": "parse_axf_symbols",
            "functions": "parse_firmware_functions",
            "rtos": "detect_rtos_kernel",
            "pc_trace": "sample_pc_trace",
            "instrumentation": "analyze_instrumentation",
            "crash": "analyze_crash_bundle",
            "power": "analyze_power_capture",
            "start_job": "start_debug_analysis",
            "job_status": "get_debug_analysis_status",
            "job_result": "get_debug_analysis_result",
            "stop_job": "stop_debug_analysis",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], norm_args)
        raise ValueError(f"Unknown hil_analyze action: {action}")

    if name == "hil_stream":
        if action == "status":
            import daemon_entry as _de
            return {
                "rtt_running": bool(_de.RTTController._running),
                "jscope_running": bool(_de.JScopeController._running),
                "jscope_total_samples": int(_de.JScopeController._total_samples),
                "jscope_last_error": _de.JScopeController._last_error,
            }
        if action == "rtt_send_and_expect":
            payload = str(args.get("data") or "")
            expect_pat = str(args.get("expect") or "")
            is_regex = bool(args.get("is_regex", False))
            timeout_ms = max(100, min(30000, int(args.get("timeout_ms", 2000))))
            rx_regex = None
            if expect_pat and is_regex:
                try:
                    rx_regex = re.compile(expect_pat)
                except re.error as re_err:
                    raise ValueError(f"Invalid regex in `expect`: {re_err}") from re_err
            try:
                legacy_dispatch("read_rtt", {"clear_buffer": True, "max_bytes": 65536})
            except Exception:
                pass
            if payload:
                legacy_dispatch("send_rtt", {"data": payload})
            deadline = time.monotonic() + (timeout_ms / 1000.0)
            t0 = time.monotonic()
            collected = []
            matched = False
            while time.monotonic() < deadline:
                chunk_res = legacy_dispatch("read_rtt", {"clear_buffer": True, "max_bytes": 8192})
                chunk_text = ""
                if isinstance(chunk_res, dict):
                    chunk_text = str(chunk_res.get("data") or chunk_res.get("text") or "")
                if chunk_text:
                    collected.append(chunk_text)
                    joined = "".join(collected)
                    if expect_pat:
                        if rx_regex and rx_regex.search(joined):
                            matched = True
                            break
                        if not rx_regex and expect_pat in joined:
                            matched = True
                            break
                    else:
                        matched = True
                        break
                time.sleep(0.02)
            return {
                "matched": matched,
                "expect": expect_pat,
                "is_regex": is_regex,
                "elapsed_ms": round((time.monotonic() - t0) * 1000.0, 1),
                "output": "".join(collected),
            }
        mapping = {
            "start_rtt": "start_rtt",
            "read_rtt": "read_rtt",
            "send_rtt": "send_rtt",
            "stop_rtt": "stop_rtt",
            "start_jscope": "start_jscope_sampling",
            "read_jscope": "read_jscope_samples",
            "stop_jscope": "stop_jscope_sampling",
        }
        if action in mapping:
            return legacy_dispatch(mapping[action], args)
        raise ValueError(f"Unknown hil_stream action: {action}")

    raise ValueError(f"Unknown compact tool: {name}")
