#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
HIL Python Daemon - PyOCD & MCP Server Bridge
Communicates with Tauri Rust backend over JSON-RPC 2.0 via stdin/stdout.
"""

import sys
import os
import json
import tempfile
import logging
import gc
import traceback
import collections
from pathlib import Path
from collections import defaultdict
from typing import Dict, Any, List, Optional

import threading
import socket
import time
import struct
import subprocess
import shutil
from probe_lease import LeasedSession, ProbeLease
sys.modules.setdefault('daemon_entry', sys.modules[__name__])

# Windows redirected stdio otherwise inherits the ANSI code page. CLI and MCP
# have a fixed UTF-8 wire format, including Unicode paths and report labels.
for _stream in (sys.stdin, sys.stdout, sys.stderr):
    if hasattr(_stream, 'reconfigure'):
        _stream.reconfigure(encoding='utf-8', errors='strict')

# Configure stderr logging (stdout is reserved strictly for JSON-RPC)
logging.basicConfig(
    stream=sys.stderr,
    level=logging.INFO,
    format="[HIL-Daemon] %(asctime)s [%(levelname)s] %(message)s"
)
logger = logging.getLogger("hil_daemon")

# Optional integrations are intentionally imported on first use.  The MCP
# compatibility process can serve UI/serial bridge calls without importing
# PyOCD, PyLink, CMSIS-Pack, pyserial, IntelHex or the HIL runner.
pyocd = None
ConnectHelper = Session = Target = FileProgrammer = None
pylink = None
CmsisPack = PackTargets = TARGET = None
serial = None
HilRunner = None
IntelHex = None
PYOCD_AVAILABLE = None
PYLINK_AVAILABLE = None
CMSIS_PACK_AVAILABLE = None
SERIAL_AVAILABLE = None
HIL_RUNNER_AVAILABLE = None
INTELHEX_AVAILABLE = None


def ensure_pyocd() -> bool:
    """Load PyOCD only when a probe operation is requested."""
    global pyocd, ConnectHelper, Session, Target, FileProgrammer, PYOCD_AVAILABLE
    if PYOCD_AVAILABLE is not None:
        return PYOCD_AVAILABLE
    try:
        import pyocd as pyocd_module
        from pyocd.core.helpers import ConnectHelper as connect_helper
        from pyocd.core.session import Session as session
        from pyocd.core.target import Target as target
        from pyocd.flash.file_programmer import FileProgrammer as file_programmer
        pyocd = pyocd_module
        ConnectHelper, Session, Target, FileProgrammer = connect_helper, session, target, file_programmer
        PYOCD_AVAILABLE = True
    except Exception as error:
        logger.warning(f"PyOCD import warning: {error}")
        PYOCD_AVAILABLE = False
    return PYOCD_AVAILABLE


def ensure_pylink() -> bool:
    """Load the optional J-Link binding only for J-Link operations."""
    global pylink, PYLINK_AVAILABLE
    if PYLINK_AVAILABLE is not None:
        return PYLINK_AVAILABLE
    try:
        import pylink as pylink_module
        pylink = pylink_module
        PYLINK_AVAILABLE = True
    except Exception as error:
        logger.warning(f"PyLink import warning: {error}")
        PYLINK_AVAILABLE = False
    return PYLINK_AVAILABLE


def ensure_cmsis_pack() -> bool:
    """Load CMSIS-Pack support only for pack discovery or SVD operations."""
    global CmsisPack, PackTargets, TARGET, CMSIS_PACK_AVAILABLE
    if CMSIS_PACK_AVAILABLE is not None:
        return CMSIS_PACK_AVAILABLE
    if not ensure_pyocd():
        CMSIS_PACK_AVAILABLE = False
        return False
    try:
        from pyocd.target.pack.cmsis_pack import CmsisPack as cmsis_pack
        from pyocd.target.pack.pack_target import PackTargets as pack_targets
        from pyocd.target import TARGET as target_registry
        CmsisPack, PackTargets, TARGET = cmsis_pack, pack_targets, target_registry
        CMSIS_PACK_AVAILABLE = True
    except Exception as error:
        logger.warning(f"CMSIS Pack import warning: {error}")
        CMSIS_PACK_AVAILABLE = False
    return CMSIS_PACK_AVAILABLE


def ensure_serial() -> bool:
    """Load pyserial only when the native UI bridge cannot serve the request."""
    global serial, SERIAL_AVAILABLE
    if SERIAL_AVAILABLE is not None:
        return SERIAL_AVAILABLE
    try:
        import serial as serial_module
        import serial.tools.list_ports
        serial = serial_module
        SERIAL_AVAILABLE = True
    except Exception as error:
        logger.warning(f"pyserial import warning: {error}")
        SERIAL_AVAILABLE = False
    return SERIAL_AVAILABLE


def ensure_hil_runner() -> bool:
    """Load the HIL document runner only when a HIL job is requested."""
    global HilRunner, HIL_RUNNER_AVAILABLE
    if HIL_RUNNER_AVAILABLE is not None:
        return HIL_RUNNER_AVAILABLE
    try:
        from hil.runner import HilRunner as hil_runner
        HilRunner = hil_runner
        HIL_RUNNER_AVAILABLE = True
    except Exception as error:
        logger.warning(f"HIL runner import warning: {error}")
        HIL_RUNNER_AVAILABLE = False
    return HIL_RUNNER_AVAILABLE


def ensure_intelhex() -> bool:
    """Load IntelHex only for HEX inspection or merge operations."""
    global IntelHex, INTELHEX_AVAILABLE
    if INTELHEX_AVAILABLE is not None:
        return INTELHEX_AVAILABLE
    try:
        from intelhex import IntelHex as intel_hex
        IntelHex = intel_hex
        INTELHEX_AVAILABLE = True
    except Exception as error:
        logger.warning(f"intelhex import warning: {error}")
        INTELHEX_AVAILABLE = False
    return INTELHEX_AVAILABLE

_DISCOVERED_PACKS = []
_PACKS_LOCK = threading.Lock()

def get_primary_packs_dir() -> str:
    """Returns a writable primary packs directory (falling back to user data dir on read-only installs)."""
    if getattr(sys, "frozen", False):
        exe_dir = os.path.dirname(os.path.abspath(sys.executable))
        primary = os.path.join(exe_dir, "packs")
    else:
        # Development mode
        script_dir = os.path.dirname(os.path.abspath(__file__))
        primary = os.path.join(script_dir, "..", "..", "packs")
    primary = os.path.abspath(primary)
    try:
        os.makedirs(primary, exist_ok=True)
        if os.access(primary, os.W_OK):
            return primary
    except Exception:
        pass
    if os.name == "nt":
        user_base = os.environ.get("LOCALAPPDATA") or os.path.expanduser("~")
    else:
        user_base = os.environ.get("XDG_DATA_HOME") or os.path.join(os.path.expanduser("~"), ".local", "share")
    fallback = os.path.abspath(os.path.join(user_base, "AI-HIL-Debugger", "packs"))
    try:
        os.makedirs(fallback, exist_ok=True)
    except Exception:
        pass
    return fallback

_PACKS_LAST_SCAN: float = 0.0
_PACKS_SCAN_TTL_SEC: float = 30.0


def discover_and_load_packs(force: bool = False) -> List[str]:
    """Find and dynamically populate targets & algorithms from .pack files in packs/ directories."""
    global _DISCOVERED_PACKS, _PACKS_LAST_SCAN
    if not ensure_cmsis_pack():
        return []

    with _PACKS_LOCK:
        now = time.monotonic()
        if not force and _PACKS_LAST_SCAN > 0.0 and (now - _PACKS_LAST_SCAN) < _PACKS_SCAN_TTL_SEC:
            return list(_DISCOVERED_PACKS)
        _PACKS_LAST_SCAN = now
        candidates = []
        candidates.append(get_primary_packs_dir())
        if getattr(sys, "frozen", False):
            exe_dir = os.path.dirname(os.path.abspath(sys.executable))
            candidates.append(os.path.join(exe_dir, "packs"))
            candidates.append(os.path.join(exe_dir, "..", "packs"))
            candidates.append(os.path.join(exe_dir, "..", "lib", "ai-hil-debugger-gpui", "packs"))
            candidates.append(os.path.join(exe_dir, "..", "share", "ai-hil-debugger-gpui", "packs"))
            meipass = getattr(sys, "_MEIPASS", None)
            if meipass:
                candidates.append(os.path.join(meipass, "packs"))
        script_dir = os.path.dirname(os.path.abspath(__file__))
        candidates.append(os.path.join(script_dir, "packs"))
        candidates.append(os.path.join(script_dir, "..", "packs"))
        candidates.append(os.path.join(script_dir, "..", "..", "packs"))
        cwd = os.getcwd()
        candidates.append(os.path.join(cwd, "packs"))
        release_parent = os.path.join(cwd, "release")
        if os.path.isdir(release_parent):
            for rel_sub in os.listdir(release_parent):
                if rel_sub.startswith("AI-HIL-Debugger-"):
                    candidates.append(os.path.join(release_parent, rel_sub, "packs"))

        for d in candidates:
            if not os.path.isdir(d):
                continue
            for fname in os.listdir(d):
                if fname.lower().endswith(".pack"):
                    p = os.path.abspath(os.path.join(d, fname))
                    if p not in _DISCOVERED_PACKS and os.path.isfile(p):
                        try:
                            PackTargets.populate_targets_from_pack(p)
                            _DISCOVERED_PACKS.append(p)
                            logger.info(f"Loaded CMSIS-Pack: {p}")
                        except Exception as e:
                            logger.error(f"Failed to populate targets from pack {p}: {e}")

        return list(_DISCOVERED_PACKS)


def normalize_target(target_name: Optional[str]) -> Optional[str]:
    """
    Normalize target MCU string to match PyOCD or J-Link supported targets.
    Fixes cases like:
    - 'cortex-m4', 'cortex_m4', 'cortex_m3', 'cortex-m0+' -> 'cortex_m'
    - 'ing200' -> 'ing2000'
    - Case-insensitive / hyphen-insensitive matching against registered PyOCD TARGETs
    """
    if not target_name:
        return None
    raw = target_name.strip().lower().replace("-", "_")

    # Common chip alias mapping
    alias_map = {
        "ing200": "ing2000",
        "ing_200": "ing2000",
        "ing_2000": "ing2000",
        "ing918": "ing91800",
        "ing_918": "ing91800",
        "ing_91800": "ing91800",
        "ing916": "ing91600",
        "ing_916": "ing91600",
        "ing_91600": "ing91600",
    }
    if raw in alias_map:
        raw = alias_map[raw]

    # Universal ARM Cortex-M targets
    if raw.startswith("cortex_m") or raw == "cortex_m" or raw in ("cortexm", "cortexm0", "cortexm3", "cortexm4", "cortexm7"):
        return "cortex_m"

    # Match against PyOCD registered targets if available
    try:
        from pyocd.target import TARGET
        # Direct match
        if raw in TARGET:
            return raw
        # Try raw without underscores
        no_under = raw.replace("_", "")
        if no_under in TARGET:
            return no_under
        # Fuzzy match registered targets
        for key in TARGET.keys():
            if key.lower().replace("-", "").replace("_", "") == no_under:
                return key
    except Exception:
        pass

    return raw


def trim_process_memory():
    """Trim memory footprint to stay well under memory budget."""
    gc.collect()
    try:
        import ctypes
        if sys.platform == "win32":
            ctypes.windll.psapi.EmptyWorkingSet(ctypes.windll.kernel32.GetCurrentProcess())
    except Exception:
        pass


def decode_shcsr(shcsr: int) -> Dict[str, Any]:
    """Decode Cortex-M SHCSR (System Handler Control and State Register 0xE000ED24)."""
    flags = []
    explanations = []

    if shcsr & (1 << 0):
        flags.append("MEMFAULTACT")
        explanations.append("MemFault 内存管理异常中断当前正处于活动触发状态 (Active)。")
    if shcsr & (1 << 1):
        flags.append("BUSFAULTACT")
        explanations.append("BusFault 总线异常中断当前正处于活动触发状态 (Active)。")
    if shcsr & (1 << 3):
        flags.append("USGFAULTACT")
        explanations.append("UsageFault 用法异常中断当前正处于活动触发状态 (Active)。")
    if shcsr & (1 << 7):
        flags.append("SVCALLACT")
        explanations.append("SVC 异常中断当前处于活动状态。")
    if shcsr & (1 << 8):
        flags.append("MONITORACT")
        explanations.append("Debug Monitor 调试监视异常当前处于活动状态。")
    if shcsr & (1 << 10):
        flags.append("PENDSVACT")
        explanations.append("PendSV 异常当前处于活动状态 (通常为 RTOS 上下文切换)。")
    if shcsr & (1 << 11):
        flags.append("SYSTICKACT")
        explanations.append("SysTick 滴答定时器异常当前处于活动状态。")

    # Pending bits
    if shcsr & (1 << 12):
        flags.append("USGFAULTPENDED")
        explanations.append("UsageFault 异常已被挂起 (Pending)。")
    if shcsr & (1 << 13):
        flags.append("MEMFAULTPENDED")
        explanations.append("MemFault 异常已被挂起 (Pending)。")
    if shcsr & (1 << 14):
        flags.append("BUSFAULTPENDED")
        explanations.append("BusFault 异常已被挂起 (Pending)。")

    # Enable bits
    mem_ena = bool(shcsr & (1 << 16))
    bus_ena = bool(shcsr & (1 << 17))
    usg_ena = bool(shcsr & (1 << 18))

    return {
        "raw_shcsr": f"0x{shcsr:08X}",
        "memfault_enabled": mem_ena,
        "busfault_enabled": bus_ena,
        "usgfault_enabled": usg_ena,
        "flags": flags,
        "explanations": explanations
    }


def decode_cfsr(cfsr: int, mmfar: int, bfar: int) -> Dict[str, Any]:
    """Decode Cortex-M CFSR (Configurable Fault Status Register 0xE000ED28)."""
    mmfsr = cfsr & 0xFF
    bfsr = (cfsr >> 8) & 0xFF
    ufsr = (cfsr >> 16) & 0xFFFF

    flags = []
    explanations = []

    # MemManage Faults
    if mmfsr & (1 << 0):
        flags.append("IACCVIOL")
        explanations.append("IACCVIOL: 指令访问违规。处理器试图从 MPU 未授权区域或不可执行 (XN) 内存区预取指令。")
    if mmfsr & (1 << 1):
        flags.append("DACCVIOL")
        explanations.append("DACCVIOL: 数据访问违规。处理器试图读写 MPU 限制区域或非法受保护内存。")
    if mmfsr & (1 << 3):
        flags.append("MUNSTKERR")
        explanations.append("MUNSTKERR: 异常返回出栈时发生 MemManage 内存违规。堆栈指针 SP 已损坏。")
    if mmfsr & (1 << 4):
        flags.append("MSTKERR")
        explanations.append("MSTKERR: 异常入栈操作时发生 MemManage 内存违规。堆栈溢出 (Stack Overflow) 触碰到 MPU 保护警戒线。")
    if mmfsr & (1 << 5):
        flags.append("MLSPERR")
        explanations.append("MLSPERR: 浮点 FPU 懒惰压栈 (Lazy Stacking) 期间发生 MemManage 内存违规。")
    if mmfsr & (1 << 7):
        flags.append(f"MMARVALID (Address: 0x{mmfar:08X})")
        explanations.append(f"MMARVALID: MMFAR 记录了发生内存访问违规的确切物理地址: 0x{mmfar:08X}。")

    # Bus Faults
    if bfsr & (1 << 0):
        flags.append("IBUSERR")
        explanations.append("IBUSERR: 指令总线错误。在指令预取时总线返回错误。常见原因：错误的函数指针调用、跳转至无效未映射地址。")
    if bfsr & (1 << 1):
        flags.append("PRECISERR")
        explanations.append(f"PRECISERR: 精确数据总线访问错误！堆栈 PC 正好指向引发崩溃的代码指令。常见原因：未使能外设时钟 (RCC) 即访问外设寄存器、解引用野指针。")
    if bfsr & (1 << 2):
        flags.append("IMPRECISERR")
        explanations.append("IMPRECISERR: 不精确数据总线访问错误 (异步写入总线缓冲导致)。建议：临时开启 CPU 禁用写缓冲 (DISDEFWBUF=1) 将其定位为精确错误。")
    if bfsr & (1 << 3):
        flags.append("UNSTKERR")
        explanations.append("UNSTKERR: 异常返回出栈操作时发生总线错误。通常由于堆栈溢出破坏了栈帧。")
    if bfsr & (1 << 4):
        flags.append("STKERR")
        explanations.append("STKERR: 中断入栈操作时发生总线错误。通常为堆栈指针 SP 跑飞越界访问非法 RAM 区域。")
    if bfsr & (1 << 5):
        flags.append("LSPERR")
        explanations.append("LSPERR: 浮点 FPU 懒惰压栈期间发生总线错误。")
    if bfsr & (1 << 7):
        flags.append(f"BFARVALID (Address: 0x{bfar:08X})")
        explanations.append(f"BFARVALID: BFAR 记录了发生总线错误的确切崩溃物理地址: 0x{bfar:08X}。排查重点：该外设的时钟是否开启？指针是否越界？")

    # Usage Faults
    if ufsr & (1 << 0):
        flags.append("UNDEFINSTR")
        explanations.append("UNDEFINSTR: 执行了未定义机器指令。常见原因：函数指针未置位 Thumb 位 (bit0 必须为1)、Flash 数据损坏或固件未对齐。")
    if ufsr & (1 << 1):
        flags.append("INVSTATE")
        explanations.append("INVSTATE: 非法执行状态。Cortex-M 只支持 Thumb 状态 (EPSR.T=1)，程序试图切换至 ARM 32位状态或向量表地址最低位为0。")
    if ufsr & (1 << 2):
        flags.append("INVPC")
        explanations.append("INVPC: 非法 EXC_RETURN 加载。异常返回时装载了非法的 LR 值，或中断返回模式与当前硬件状态冲突。")
    if ufsr & (1 << 3):
        flags.append("NOCP")
        explanations.append("NOCP: 尝试访问未开启的协处理器 (通常是硬件 FPU)。排查：编译开启了硬件浮点，但启动代码未在 SCB->CPACR 使能 CP10/CP11！")
    if ufsr & (1 << 8):
        flags.append("UNALIGNED")
        explanations.append("UNALIGNED: 非对齐内存访问引发异常 (CCR.UNALIGN_TRP 开启)。检查多字节指针强制转换是否 2/4 字节对齐。")
    if ufsr & (1 << 9):
        flags.append("DIVBYZERO")
        explanations.append("DIVBYZERO: 除以零异常 (CCR.DIV_0_TRP 开启)。程序执行了 SDIV 或 UDIV 指令且除数为 0。")

    return {
        "raw_cfsr": f"0x{cfsr:08X}",
        "mmfsr": f"0x{mmfsr:02X}",
        "bfsr": f"0x{bfsr:02X}",
        "ufsr": f"0x{ufsr:04X}",
        "flags": flags,
        "explanations": explanations
    }


def decode_hfsr(hfsr: int) -> Dict[str, Any]:
    """Decode Cortex-M HFSR (HardFault Status Register 0xE000ED2C)."""
    flags = []
    explanations = []

    if hfsr & (1 << 1):
        flags.append("VECTTBL")
        explanations.append("VECTTBL: 在异常向量表读取期间发生总线错误。向量表起始基地址 (VTOR) 配置错误或指向了无效 Flash/RAM。")
    if hfsr & (1 << 30):
        flags.append("FORCED")
        explanations.append("FORCED: 强制升级为 HardFault！原本由可配置异常 (MemManage, BusFault, UsageFault) 引发，但因未开启相应中断使能或中断优先级不足而被强制升级。请重点检查 CFSR 中的根本原因。")
    if hfsr & (1 << 31):
        flags.append("DEBUGEVT")
        explanations.append("DEBUGEVT: 调试事件引发的硬故障 (断点或观察点触发)。")

    return {
        "raw_hfsr": f"0x{hfsr:08X}",
        "flags": flags,
        "explanations": explanations
    }


class _PersistentProbePool:
    """Keeps an open PyOCD SWD session warm across consecutive memory reads (~2-5ms vs 500ms+)."""

    _lock = threading.Lock()
    _key: Optional[tuple] = None
    _session: Any = None
    _last_used: float = 0.0
    _idle_ttl_sec: float = 15.0
    _active_breakpoints: set = set()

    @classmethod
    def active_probe_id(cls) -> Optional[str]:
        with cls._lock:
            if cls._session is not None:
                try:
                    return getattr(cls._session, "probe_id", None) or (
                        cls._key[0] if cls._key else None
                    )
                except Exception:
                    return None
            return None

    @classmethod
    def release_all(cls) -> None:
        with cls._lock:
            if cls._session is not None:
                try:
                    cls._session.close()
                except Exception:
                    pass
                cls._session = None
                cls._key = None

    @classmethod
    def execute_with_session(
        cls,
        probe_id: Optional[str],
        target_override: Optional[str],
        frequency: Optional[int],
        pack_path: Optional[str],
        fn,
        retryable: bool = True,
    ):
        key = (probe_id, target_override, frequency, pack_path)
        with cls._lock:
            now = time.monotonic()
            eff_ttl = 300.0 if cls._active_breakpoints else cls._idle_ttl_sec
            if cls._session is not None and (
                cls._key != key or (now - cls._last_used) > eff_ttl
            ):
                try:
                    cls._session.close()
                except Exception:
                    pass
                cls._session = None
                cls._key = None

            max_attempts = 2 if retryable else 1
            for attempt in range(max_attempts):
                try:
                    if cls._session is None:
                        sess = PyOCDController._create_session_raw(
                            probe_id, target_override, frequency=frequency, pack=pack_path
                        )
                        sess.open()
                        cls._session = sess
                        cls._key = key
                        if cls._active_breakpoints:
                            for bp_addr in list(cls._active_breakpoints):
                                try:
                                    cls._session.board.target.set_breakpoint(bp_addr)
                                except Exception:
                                    pass
                    cls._last_used = time.monotonic()
                    return fn(cls._session.board.target)
                except ValueError:
                    raise
                except Exception:
                    if cls._session is not None:
                        try:
                            cls._session.close()
                        except Exception:
                            pass
                        cls._session = None
                        cls._key = None
                    if attempt == max_attempts - 1:
                        raise


class PyOCDController:
    """Controller for PyOCD hardware operations."""

    @classmethod
    def _create_session_raw(cls, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                            auto_open: bool = False, pack: Optional[str] = None, frequency: Optional[int] = None):
        if not ensure_pyocd():
            raise RuntimeError("PyOCD is not available.")
        discover_and_load_packs()
        if pack and os.path.isfile(pack):
            try:
                from pyocd.target.pack.pack_target import PackTargets
                PackTargets.populate_targets_from_pack(pack)
                logger.info(f"Session populating targets from pack: {pack}")
            except Exception as e:
                logger.warning(f"Could not populate targets from pack {pack}: {e}")
        probes = ConnectHelper.get_all_connected_probes(blocking=False, unique_id=probe_id)
        if not probes:
            target_msg = f" matching ID '{probe_id}'" if probe_id else ""
            raise RuntimeError(f"No debug probe connected{target_msg}.")
        if len(probes) != 1:
            raise RuntimeError('Multiple probes are connected; select a unique probe_id explicitly')
        probe = probes[0]
        options = {'connect_mode': 'attach', 'resume_on_disconnect': False}
        if target_override:
            options["target_override"] = normalize_target(target_override)
        if pack:
            options["pack"] = pack
        if frequency:
            options["frequency"] = int(frequency)
        # Always pass auto_open=False so LeasedSession.open() acquires ProbeLease BEFORE opening USB
        return LeasedSession(Session(probe, auto_open=False, options=options), probe.unique_id)

    @classmethod
    def _create_session(cls, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                        auto_open: bool = False, pack: Optional[str] = None, frequency: Optional[int] = None):
        # Release any cached read-only persistent session before exclusive probe ops (flash/reset/etc.)
        _PersistentProbePool.release_all()
        return cls._create_session_raw(
            probe_id, target_override, auto_open=False, pack=pack, frequency=frequency
        )

    @staticmethod
    def list_probes() -> List[Dict[str, Any]]:
        if not ensure_pyocd():
            return []
        try:
            probes = ConnectHelper.get_all_connected_probes(blocking=False)
            result = []
            for p in probes:
                cls_name = type(p).__name__.lower()
                desc = getattr(p, "description", "").lower()
                vendor = getattr(p, "vendor_name", "").lower()
                product = getattr(p, "product_name", "").lower()

                if "jlink" in cls_name or "jlink" in desc or "segger" in vendor or "segger" in desc:
                    probe_type = "jlink"
                    type_label = "J-Link"
                elif "cmsis" in cls_name or "dap" in cls_name or "cmsis" in desc or "dap" in desc:
                    probe_type = "daplink"
                    type_label = "CMSIS-DAP"
                elif "stlink" in cls_name or "stlink" in desc:
                    probe_type = "stlink"
                    type_label = "ST-Link"
                else:
                    probe_type = "generic"
                    type_label = "SWD/JTAG Probe"

                result.append({
                    "unique_id": p.unique_id,
                    "description": p.description,
                    "vendor_name": getattr(p, "vendor_name", ""),
                    "product_name": getattr(p, "product_name", ""),
                    "probe_type": probe_type,
                    "type_label": type_label,
                })
            return result
        except Exception as e:
            logger.error(f"Error listing probes: {e}")
            return []

    @staticmethod
    def read_core_registers(probe_id: Optional[str] = None, target_override: Optional[str] = None,
                            frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency, pack=pack_path)
        with session:
            target = session.board.target
            was_running = target.is_running()
            if was_running:
                target.halt()

            try:
                # Standard ARM Cortex-M core registers
                reg_names = [f"r{i}" for i in range(13)] + ["sp", "lr", "pc", "xpsr", "msp", "psp"]
                core_regs = {}
                for name in reg_names:
                    try:
                        val = target.read_core_register(name)
                        core_regs[name.upper()] = f"0x{val:08X}"
                    except Exception:
                        core_regs[name.upper()] = "N/A"

                # SCB Fault Status Registers
                SCB_CFSR  = 0xE000ED28
                SCB_HFSR  = 0xE000ED2C
                SCB_MMFAR = 0xE000ED34
                SCB_BFAR  = 0xE000ED38

                cfsr = target.read32(SCB_CFSR)
                hfsr = target.read32(SCB_HFSR)
                mmfar = target.read32(SCB_MMFAR)
                bfar = target.read32(SCB_BFAR)

                cfsr_decoded = decode_cfsr(cfsr, mmfar, bfar)
                hfsr_decoded = decode_hfsr(hfsr)

                return {
                    "target": target.part_number or "Cortex-M",
                    "core_registers": core_regs,
                    "fault_registers": {
                        "CFSR": f"0x{cfsr:08X}",
                        "HFSR": f"0x{hfsr:08X}",
                        "MMFAR": f"0x{mmfar:08X}",
                        "BFAR": f"0x{bfar:08X}",
                    },
                    "cfsr_decoded": cfsr_decoded,
                    "hfsr_decoded": hfsr_decoded,
                }
            finally:
                if was_running:
                    target.resume()

    @staticmethod
    def read_memory(address: int, count: int, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None, compact: bool = False) -> Dict[str, Any]:
        if count < 1 or count > 4096:
            raise ValueError('read_memory count must be between 1 and 4096; use chunked reads for larger snapshots')
        if address < 0 or address + count > 0x100000000:
            raise ValueError('Memory range is outside the 32-bit address space')

        def _do_read(target):
            # Fast 32-bit aligned block read (4x fewer SWD USB transactions)
            if (address % 4 == 0) and (count % 4 == 0):
                words = target.read_memory_block32(address, count // 4)
                return struct.pack(f"<{len(words)}I", *words)
            return bytes(target.read_memory_block8(address, count))

        raw_bytes = _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_read
        )
        if compact:
            import base64
            return {
                "address": f"0x{address:08X}",
                "count": count,
                "bytes_b64": base64.b64encode(raw_bytes).decode("ascii"),
            }
        hex_dump = " ".join(f"{b:02X}" for b in raw_bytes)
        return {
            "address": f"0x{address:08X}",
            "count": count,
            "bytes": list(raw_bytes),
            "hex_dump": hex_dump
        }

    @staticmethod
    def write_memory(address: int, value: int, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if not 0 <= address <= 0xFFFFFFFC or address % 4 or not 0 <= value <= 0xFFFFFFFF:
            raise ValueError('32-bit write requires an aligned address and uint32 value')

        def _do_write(target):
            target.write32(address, value)
            return {"address": f"0x{address:08X}", "value": f"0x{value:08X}", "status": "success"}

        return _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_write, retryable=False
        )

    @staticmethod
    def write_memory_byte(address: int, value: int, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if not 0 <= address <= 0xFFFFFFFF or not 0 <= value <= 255:
            raise ValueError('Byte write requires a 32-bit address and uint8 value')

        def _do_write_byte(target):
            target.write8(address, value & 0xFF)
            return {"address": f"0x{address:08X}", "value": f"0x{value & 0xFF:02X}", "status": "success"}

        return _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_write_byte, retryable=False
        )

    @staticmethod
    def write_memory_16(address: int, value: int, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if not 0 <= address <= 0xFFFFFFFE or (address % 2) != 0 or not 0 <= value <= 0xFFFF:
            raise ValueError('16-bit write requires a 2-byte aligned address and uint16 value')

        def _do_write_16(target):
            target.write16(address, value & 0xFFFF)
            return {"address": f"0x{address:08X}", "value": f"0x{value & 0xFFFF:04X}", "status": "success"}

        return _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_write_16, retryable=False
        )

    @staticmethod
    def write_memory_64(address: int, value: int, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if not 0 <= address <= 0xFFFFFFF8 or (address % 4) != 0 or not 0 <= value <= 0xFFFFFFFFFFFFFFFF:
            raise ValueError('64-bit write requires a 4-byte aligned address and uint64 value')

        def _do_write_64(target):
            lo = value & 0xFFFFFFFF
            hi = (value >> 32) & 0xFFFFFFFF
            target.write_memory_block32(address, [lo, hi])
            return {"address": f"0x{address:08X}", "value": f"0x{value:016X}", "status": "success"}

        return _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_write_64, retryable=False
        )

    @staticmethod
    def release_probe_pool() -> Dict[str, Any]:
        prev_probe = _PersistentProbePool.active_probe_id()
        _PersistentProbePool.release_all()
        return {"status": "released", "released_probe_id": prev_probe}

    @staticmethod
    def dump_memory_to_file(address: int, count: int, file_path: str, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if count <= 0 or count > 64 * 1024 * 1024:
            raise ValueError("dump_memory_to_file count must be between 1 and 64 MiB")
        if address < 0 or address + count > 0x100000000:
            raise ValueError("dump_memory_to_file address range exceeds 32-bit address space")

        def _do_dump(target):
            chunk_size = 4096
            bytes_written = 0
            with open(file_path, "wb") as f:
                while bytes_written < count:
                    to_read = min(chunk_size, count - bytes_written)
                    cur_addr = address + bytes_written
                    if (cur_addr % 4 == 0) and (to_read % 4 == 0):
                        words = target.read_memory_block32(cur_addr, to_read // 4)
                        raw = struct.pack(f"<{len(words)}I", *words)
                    else:
                        raw = bytes(target.read_memory_block8(cur_addr, to_read))
                    if len(raw) != to_read:
                        raise RuntimeError(f"Short memory read at 0x{cur_addr:08X}: expected {to_read}, got {len(raw)}")
                    f.write(raw)
                    bytes_written += len(raw)
            return {
                "status": "success",
                "address": f"0x{address:08X}",
                "count": bytes_written,
                "file_path": file_path,
            }

        return _PersistentProbePool.execute_with_session(
            probe_id, target_override, frequency, pack_path, _do_dump
        )

    @staticmethod
    def load_file_to_memory(address: int, file_path: str, probe_id: Optional[str] = None, target_override: Optional[str] = None, frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        file_size = os.path.getsize(file_path)
        if file_size <= 0 or file_size > 64 * 1024 * 1024:
            raise ValueError("load_file_to_memory file size must be between 1 byte and 64 MiB")
        if address < 0 or address + file_size > 0x100000000:
            raise ValueError("load_file_to_memory address range exceeds 32-bit address space")
        with open(file_path, "rb") as f:
            data = f.read()

        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency, pack=pack_path)
        with session:
            target = session.board.target
            chunk_size = 4096
            written = 0
            while written < len(data):
                chunk = list(data[written:written + chunk_size])
                target.write_memory_block8(address + written, chunk)
                written += len(chunk)

            return {
                "status": "success",
                "address": f"0x{address:08X}",
                "count": len(data),
                "file_path": file_path
            }

    @staticmethod
    def reset_target(halt: bool = False, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                     frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency, pack=pack_path)
        with session:
            target = session.board.target
            if halt:
                target.reset_and_halt()
            else:
                target.reset()
            return {"status": "success", "halted": halt}

    @staticmethod
    def halt_target(probe_id: Optional[str] = None, target_override: Optional[str] = None,
                    frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        def _do(target):
            target.halt()
            pc = target.read_core_register("pc")
            sp = target.read_core_register("sp")
            lr = target.read_core_register("lr")
            return {
                "status": "halted",
                "pc": f"0x{pc:08X}",
                "sp": f"0x{sp:08X}",
                "lr": f"0x{lr:08X}",
            }
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)

    @staticmethod
    def resume_target(probe_id: Optional[str] = None, target_override: Optional[str] = None,
                      frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        def _do(target):
            target.resume()
            return {"status": "running"}
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)

    @staticmethod
    def step_target(count: int = 1, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                    frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        steps = max(1, min(int(count), 64))
        def _do(target):
            if not target.is_halted():
                target.halt()
            for _ in range(steps):
                target.step()
            pc = target.read_core_register("pc")
            lr = target.read_core_register("lr")
            sp = target.read_core_register("sp")
            return {
                "status": "halted",
                "steps_executed": steps,
                "pc": f"0x{pc:08X}",
                "lr": f"0x{lr:08X}",
                "sp": f"0x{sp:08X}",
            }
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)

    @staticmethod
    def set_breakpoint(address: int, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                       frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if isinstance(address, bool):
            raise ValueError("Breakpoint address must be an integer, not bool")
        addr = int(address) & ~1
        if addr < 0 or addr > 0xFFFFFFFF:
            raise ValueError(f"Breakpoint address out of 32-bit range: {address}")
        def _do(target):
            ok = target.set_breakpoint(addr)
            if ok is False:
                raise RuntimeError(f"Hardware breakpoint slots exhausted or unsupported at 0x{addr:08X}")
            _PersistentProbePool._active_breakpoints.add(addr)
            return {"status": "breakpoint_set", "address": f"0x{addr:08X}", "active_count": len(_PersistentProbePool._active_breakpoints)}
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)

    @staticmethod
    def clear_breakpoint(address: int, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                         frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        if isinstance(address, bool):
            raise ValueError("Breakpoint address must be an integer, not bool")
        addr = int(address) & ~1
        if addr < 0 or addr > 0xFFFFFFFF:
            raise ValueError(f"Breakpoint address out of 32-bit range: {address}")
        def _do(target):
            target.remove_breakpoint(addr)
            _PersistentProbePool._active_breakpoints.discard(addr)
            return {"status": "breakpoint_cleared", "address": f"0x{addr:08X}", "active_count": len(_PersistentProbePool._active_breakpoints)}
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)

    @staticmethod
    def backtrace(axf_path: Optional[str] = None, max_depth: int = 16,
                  probe_id: Optional[str] = None, target_override: Optional[str] = None,
                  frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        depth = max(1, min(int(max_depth), 32))
        def _do(target):
            was_halted = target.is_halted()
            if not was_halted:
                target.halt()
            try:
                pc = target.read_core_register("pc")
                lr = target.read_core_register("lr")
                sp = target.read_core_register("sp")
                frames = [{"level": 0, "address": f"0x{pc & ~1:08X}", "raw_address": pc & ~1, "source": "PC"}]
                if lr not in (0, 0xFFFFFFFF) and (lr & 0xF0000000) != 0xF0000000:
                    frames.append({"level": 1, "address": f"0x{lr & ~1:08X}", "raw_address": lr & ~1, "source": "LR"})
                # Scan up to 256 bytes of stack for plausible Thumb return addresses (odd addresses in Flash/code)
                try:
                    words = target.read_memory_block32(sp & ~3, 64)
                    seen = {f["raw_address"] for f in frames}
                    for w in words:
                        if len(frames) >= depth:
                            break
                        if (w & 1) == 1 and 0x00000100 <= w < 0x20000000:
                            cand = (w & ~1) - 2
                            if cand not in seen:
                                seen.add(cand)
                                frames.append({"level": len(frames), "address": f"0x{cand:08X}", "raw_address": cand, "source": "SP_heuristic"})
                except Exception:
                    pass
                return {
                    "was_halted": was_halted,
                    "pc": f"0x{pc:08X}",
                    "lr": f"0x{lr:08X}",
                    "sp": f"0x{sp:08X}",
                    "frames": frames,
                }
            finally:
                if not was_halted:
                    try:
                        target.resume()
                    except Exception:
                        pass
        res = _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do, retryable=False)
        if axf_path and Path(axf_path).is_file():
            try:
                fn_res = AxfSymbolParser.parse_functions(axf_path)
                funcs = sorted(fn_res.get("functions", []), key=lambda f: f.get("raw_address", 0))
                for fr in res["frames"]:
                    ra = fr["raw_address"]
                    for fn in funcs:
                        start = fn.get("raw_address", 0)
                        end = start + max(2, int(fn.get("size", 0)))
                        if start <= ra < end:
                            fr["function"] = fn.get("name")
                            fr["offset"] = ra - start
                            break
            except Exception as e:
                res["symbol_note"] = f"Symbolization skipped: {e}"
        return res

    @staticmethod
    def verify_flash(file_path: str, base_address: Optional[int] = None,
                     probe_id: Optional[str] = None, target_override: Optional[str] = None,
                     pack_path: Optional[str] = None, frequency: Optional[int] = None) -> Dict[str, Any]:
        import zlib
        p = Path(file_path)
        if not p.is_file():
            raise FileNotFoundError(f"Firmware file not found: {file_path}")
        ext = p.suffix.lower()
        segments: List[tuple] = []
        if ext == ".hex":
            if not ensure_intelhex():
                raise RuntimeError("intelhex is required to verify .hex images")
            ih = IntelHex(str(p))
            for start, end in ih.segments():
                if end > start:
                    segments.append((int(start), bytes(ih.tobinarray(start=start, end=end - 1))))
        elif ext == ".bin":
            if base_address is None:
                raise ValueError("verify_flash requires `offset`/`base_address` for .bin files")
            if isinstance(base_address, bool) or int(base_address) < 0:
                raise ValueError("Invalid base_address for .bin verification")
            segments.append((int(base_address), p.read_bytes()))
        elif ext in (".elf", ".axf"):
            from elftools.elf.elffile import ELFFile
            with open(p, "rb") as ef:
                elf = ELFFile(ef)
                for seg in elf.iter_segments():
                    if seg["p_type"] == "PT_LOAD" and seg["p_filesz"] > 0:
                        load_addr = int(seg["p_paddr"] or seg["p_vaddr"])
                        seg_data = seg.data()[: int(seg["p_filesz"])]
                        if seg_data:
                            segments.append((load_addr, bytes(seg_data)))
            if not segments:
                raise ValueError("ELF/AXF contains no loadable PT_LOAD segments")
        else:
            raise ValueError(f"verify_flash supports .bin, .hex, .elf, and .axf files (got '{ext}')")

        total_bytes = sum(len(d) for _, d in segments)
        if total_bytes == 0:
            raise ValueError("Firmware image has 0 bytes")
        if total_bytes > 16 * 1024 * 1024:
            raise ValueError("verify_flash exceeds 16 MiB limit")
        for seg_addr, seg_data in segments:
            if seg_addr < 0 or seg_addr + len(seg_data) > 0x100000000:
                raise ValueError(f"Segment 0x{seg_addr:X} + {len(seg_data)} exceeds 32-bit address space")

        def _do(target):
            verified = 0
            mismatches = 0
            first_mismatch = None
            file_crc = 0
            flash_crc = 0
            for seg_addr, expected in segments:
                off = 0
                while off < len(expected):
                    chunk_exp = expected[off : off + 4096]
                    addr = seg_addr + off
                    if (addr % 4 == 0) and (len(chunk_exp) % 4 == 0):
                        words = target.read_memory_block32(addr, len(chunk_exp) // 4)
                        actual = struct.pack(f"<{len(words)}I", *words)
                    else:
                        actual = bytes(target.read_memory_block8(addr, len(chunk_exp)))
                    file_crc = zlib.crc32(chunk_exp, file_crc)
                    flash_crc = zlib.crc32(actual[: len(chunk_exp)], flash_crc)
                    if actual[: len(chunk_exp)] != chunk_exp:
                        for i in range(len(chunk_exp)):
                            got = actual[i] if i < len(actual) else -1
                            if got != chunk_exp[i]:
                                mismatches += 1
                                if first_mismatch is None:
                                    first_mismatch = {
                                        "address": f"0x{addr + i:08X}",
                                        "expected": f"0x{chunk_exp[i]:02X}",
                                        "actual": f"0x{got:02X}" if got >= 0 else "EOF",
                                    }
                    verified += len(chunk_exp)
                    off += len(chunk_exp)
            return {
                "verified": mismatches == 0,
                "total_bytes": verified,
                "mismatched_bytes": mismatches,
                "first_mismatch": first_mismatch,
                "file_crc32": f"0x{file_crc & 0xFFFFFFFF:08X}",
                "flash_crc32": f"0x{flash_crc & 0xFFFFFFFF:08X}",
                "segment_count": len(segments),
            }
        return _PersistentProbePool.execute_with_session(probe_id, target_override, frequency, pack_path, _do)

    @staticmethod
    def flash_firmware(file_path: str, target_override: Optional[str] = None, probe_id: Optional[str] = None,
                        pack_path: Optional[str] = None, frequency: Optional[int] = None,
                        after_flash: str = 'reset', control: Optional[Dict[str, Any]] = None,
                        base_address: Optional[int] = None) -> Dict[str, Any]:
        if after_flash not in ('reset', 'halt', 'none'):
            raise ValueError('after_flash must be reset, halt or none')
        from flash_control import require_recovered
        require_recovered(probe_id)
        def require_supported_target(name):
            # Previous bench work reported corrupt ING20 programming with the
            # bundled algorithm. Do not silently retry it or select a PATH CLI:
            # that bypasses cancellation, probe ownership, pack and final state.
            if isinstance(name, str) and name.strip().lower().replace('-', '').replace('_', '') in ('ing20', 'ing200', 'ing2000'):
                raise RuntimeError(
                    'ING20 SWD flashing is unsupported: the bundled flash algorithm '
                    'requires validation; external pyocd CLI fallback cannot preserve '
                    'cancellation, exclusive probe ownership, pack_path and after_flash. '
                    'No erase/program/reset was requested.')

        require_supported_target(target_override)
        folder = None
        if control is not None:
            if not isinstance(control, dict) or not probe_id or not control.get('run_id'):
                raise ValueError('Cancellable flash requires explicit run and probe IDs')
            if not isinstance(control.get('run_dir'), str) or not control['run_dir']:
                raise ValueError('Flash run directory missing')
            folder = Path(control['run_dir']).resolve()
            if not folder.is_dir():
                raise ValueError('Flash run directory missing')
        session = PyOCDController._create_session(probe_id, target_override, pack=pack_path, frequency=frequency)
        with session:
            # Explicitly avoid chip erase and an implicit post-program reset.
            # The caller-selected after_flash state is applied below.
            # PyOCD's default progress handler writes to stdout, which is the
            # JSON-RPC channel for this worker. A no-op callback keeps the wire
            # protocol clean while still allowing the flash operation to run.
            require_supported_target(session.board.target.part_number)

            def program():
                # Attach does not halt a running core. Halt, never reset, before
                # preparing flash; preserve bytes outside the supplied image.
                session.board.target.halt()
                programmer = FileProgrammer(session, progress=lambda _pct: None,
                                            chip_erase='sector', keep_unwritten=True, no_reset=True)
                if base_address is not None and str(file_path).lower().endswith('.bin'):
                    programmer.program(file_path, base_address=base_address)
                else:
                    programmer.program(file_path)

            if control is not None:
                from flash_control import FlashControl, FlashCancelled
                with FlashControl(session,probe_id,folder/'cancel',folder/'flash-state.json',control['run_id']) as guard:
                    try:
                        if guard.cancelled():raise FlashCancelled('Cancelled before programming')
                        program()
                        if guard.cancelled():raise FlashCancelled('Cancelled after programming')
                        guard.completed()
                    except FlashCancelled:
                        return guard.stop_confirmed()
                # Check again before any post-flash target reset.
                if (folder/'cancel').exists():
                    session.board.target.halt()
                    if session.board.target.get_state()!=Target.State.HALTED:raise RuntimeError('Post-flash halt unconfirmed')
                    return {'state':'CANCELLED','erase_program_stopped':True,'target_halted':True,'firmware_complete':True}
            else:
                program()
            if after_flash == 'reset':
                session.board.target.reset()
            elif after_flash == 'halt':
                session.board.target.reset_and_halt()
            trim_process_memory()
            pack_desc = f" (using pack: {os.path.basename(pack_path)})" if pack_path else ""
            freq_desc = f" @ {frequency // 1_000_000}MHz" if frequency and frequency >= 1_000_000 else ""
            return {
                "status": "success",
                "file_path": file_path,
                "pack_path": pack_path,
                "after_flash": after_flash,
                "message": f"Flashing completed successfully; after_flash={after_flash}{pack_desc}{freq_desc}."
            }

    @staticmethod
    def erase_flash(target_override: Optional[str] = None, probe_id: Optional[str] = None,
                    pack_path: Optional[str] = None, frequency: Optional[int] = None) -> Dict[str, Any]:
        """Perform explicit SWD chip erase via PyOCD FlashEraser."""
        if isinstance(target_override, str) and target_override.strip().lower().replace('-', '').replace('_', '') in ('ing20', 'ing200', 'ing2000'):
            raise RuntimeError('ING20 SWD flash/erase is unsupported; use ING UART ISP flasher instead.')
        from flash_control import require_recovered
        require_recovered(probe_id)
        session = PyOCDController._create_session(probe_id, target_override, pack=pack_path, frequency=frequency)
        with session:
            from pyocd.flash.eraser import FlashEraser
            session.board.target.halt()
            eraser = FlashEraser(session, FlashEraser.Mode.CHIP)
            eraser.erase()
            trim_process_memory()
            return {
                "status": "success",
                "target": session.board.target.part_number or target_override or "Cortex-M",
                "message": "Chip flash erase completed successfully.",
            }

    @staticmethod
    def diagnose_hardfault(probe_id: Optional[str] = None, target_override: Optional[str] = None, axf_path: Optional[str] = None,
                           frequency: Optional[int] = None, pack_path: Optional[str] = None) -> Dict[str, Any]:
        """Comprehensive HardFault diagnosis with call stack unwinding, EXC_RETURN decode, and address2line."""
        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency, pack=pack_path)
        with session:
            target = session.board.target
            was_running = target.is_running()
            if was_running:
                target.halt()

            try:
                # Standard ARM Cortex-M core registers
                reg_names = [f"r{i}" for i in range(13)] + ["sp", "lr", "pc", "xpsr", "msp", "psp"]
                core_regs = {}
                for name in reg_names:
                    try:
                        val = target.read_core_register(name)
                        core_regs[name.upper()] = f"0x{val:08X}"
                    except Exception:
                        core_regs[name.upper()] = "N/A"

                # SCB Fault Status Registers
                SCB_SHCSR = 0xE000ED24
                SCB_CFSR  = 0xE000ED28
                SCB_HFSR  = 0xE000ED2C
                SCB_MMFAR = 0xE000ED34
                SCB_BFAR  = 0xE000ED38

                shcsr = target.read32(SCB_SHCSR)
                cfsr = target.read32(SCB_CFSR)
                hfsr = target.read32(SCB_HFSR)
                mmfar = target.read32(SCB_MMFAR)
                bfar = target.read32(SCB_BFAR)

                shcsr_decoded = decode_shcsr(shcsr)
                cfsr_decoded = decode_cfsr(cfsr, mmfar, bfar)
                hfsr_decoded = decode_hfsr(hfsr)

                regs_info = {
                    "target": target.part_number or "Cortex-M",
                    "core_registers": core_regs,
                    "fault_registers": {
                        "SHCSR": f"0x{shcsr:08X}",
                        "CFSR": f"0x{cfsr:08X}",
                        "HFSR": f"0x{hfsr:08X}",
                        "MMFAR": f"0x{mmfar:08X}",
                        "BFAR": f"0x{bfar:08X}",
                    },
                    "shcsr_decoded": shcsr_decoded,
                    "cfsr_decoded": cfsr_decoded,
                    "hfsr_decoded": hfsr_decoded,
                }

                deep_analysis = None
                try:
                    from hardfault_analyzer import HardFaultAnalyzer
                    deep_analysis = HardFaultAnalyzer.diagnose_hardfault_deep(
                        session=session,
                        core_regs=core_regs,
                        fault_regs=regs_info["fault_registers"],
                        cfsr_decoded=cfsr_decoded,
                        hfsr_decoded=hfsr_decoded,
                        axf_path=axf_path
                    )
                except Exception as ex:
                    logger.error(f"Error performing deep HardFault analysis: {ex}", exc_info=True)
                    deep_analysis = {"error": str(ex)}
            finally:
                if was_running:
                    target.resume()

        pc = core_regs.get("PC", "0x00000000")
        lr = core_regs.get("LR", "0x00000000")
        msp = core_regs.get("MSP", "0x00000000")
        psp = core_regs.get("PSP", "0x00000000")
        bfar = regs_info["fault_registers"].get("BFAR", "0x00000000")

        # Compile AI diagnostic summary
        diagnosis_lines = []
        diagnosis_lines.append("=== Cortex-M HardFault 智能分析诊断报告 ===")
        diagnosis_lines.append(f"当前程序计数器 (PC): {pc}")
        diagnosis_lines.append(f"返回链接寄存器 (LR/EXC_RETURN): {lr}")
        diagnosis_lines.append(f"主栈指针 (MSP): {msp}")
        diagnosis_lines.append(f"进程栈指针 (PSP): {psp}")

        if deep_analysis and deep_analysis.get("active_stack_desc"):
            diagnosis_lines.append(f"• {deep_analysis['active_stack_desc']}")
        if deep_analysis and deep_analysis.get("crash_point_desc"):
            diagnosis_lines.append(f"• {deep_analysis['crash_point_desc']}")

        if "FORCED" in hfsr_decoded.get("flags", []):
            diagnosis_lines.append("• 故障类型: 强制硬故障 (Forced HardFault)，由低级故障升级触发。")

        if cfsr_decoded.get("flags"):
            diagnosis_lines.append(f"• 触发状态标志: {', '.join(cfsr_decoded['flags'])}")
            for exp in cfsr_decoded.get("explanations", []):
                diagnosis_lines.append(f"  - {exp}")
        else:
            diagnosis_lines.append("• 未检测到可配置故障标志 (CFSR=0)，可能是中断向量表错误或非法指令栈破坏。")

        # Specific recommendations
        recommendations = []
        cfsr_flags_str = " ".join(cfsr_decoded.get("flags", []))
        if "BFARVALID" in cfsr_flags_str:
            recommendations.append(f"检查对地址 {bfar} 的读写操作：确认对应外设时钟（如 RCC_APB1/2/AHB）是否已在代码中使能。")
        if "INVSTATE" in cfsr_flags_str:
            recommendations.append("检查函数指针跳转：ARM Cortex-M 仅支持 Thumb 模式，请确保函数指针地址的最低有效位 (LSB) 为 1。")
        if "UNALIGNED" in cfsr_flags_str:
            recommendations.append("检查结构体或数据指针对齐：是否存在未对齐的 32 位内存访问。")
        if "NOCP" in cfsr_flags_str:
            recommendations.append("浮点运算协处理器未使能：若在中断中使用了浮点计算，请在初始化时开启 SCB->CPACR 的 CP10 与 CP11 访问权限。")

        result = {
            "summary": "\n".join(diagnosis_lines),
            "recommendations": recommendations,
            "raw_dump": regs_info
        }
        if deep_analysis:
            result["deep_analysis"] = deep_analysis
        return result

    @staticmethod
    def detect_rtos_kernel(elf_path: str) -> Dict[str, Any]:
        """Detect underlying RTOS and inspect kernel symbol blocks from ELF/AXF file."""
        from rtos_tracer import RtosTracer
        return RtosTracer.detect_rtos_from_elf(elf_path)

    @staticmethod
    def capture_lcd_framebuffer(address: int, width: int, height: int, pixel_format: str = "rgb565",
                                probe_id: Optional[str] = None, target_override: Optional[str] = None,
                                frequency: Optional[int] = None) -> Dict[str, Any]:
        """Capture LCD display buffer from MCU RAM and convert to PNG Base64."""
        from lcd_mirror import LcdMirror
        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency)
        with session:
            target = session.board.target
            return LcdMirror.capture_framebuffer(target, address, width, height, pixel_format)

    @staticmethod
    def sample_pc_trace(count: int = 500, trace_caller: bool = False,
                        probe_id: Optional[str] = None, target_override: Optional[str] = None,
                        frequency: Optional[int] = None) -> Dict[str, Any]:
        """
        Burst-samples CPU program counter (PC) and optionally link register (LR) via SWD.
        Provides high-speed statistical profiling for hotspot functions and spinlock detection.
        """
        if trace_caller:
            raise ValueError('Live LR sampling is not supported; halt the target for a register snapshot instead')
        session = PyOCDController._create_session(probe_id, target_override, frequency=frequency)
        samples = []
        start_t = time.time()

        with session:
            target = session.board.target
            if not target.is_running():
                raise RuntimeError('PC statistical sampling requires a running target')
            # DWT_PCSR is the non-halting PC sample register. DCRSR core-register
            # reads are not valid live profiling and must not be used here.
            for i in range(max(1, min(count, 5000))):
                try:
                    pc = target.read32(0xE000101C)
                    if pc in (0, 0xFFFFFFFF):
                        raise RuntimeError('Target does not expose a valid DWT_PCSR sample')
                    lr = None
                    samples.append({
                        "i": i,
                        "pc": pc,
                        "lr": lr
                    })
                except Exception as e:
                    raise RuntimeError(f'PC sample failed at index {i}: {e}') from e

        duration_sec = time.time() - start_t
        rate = round(len(samples) / duration_sec, 1) if duration_sec > 0 else 0

        # Check if any sample indicates an exception or HardFault
        # Cortex-M EXC_RETURN starts with 0xFFFFFFF...
        # Also check if LR has exception return pattern
        exception_detected = False
        exception_desc = ""
        for s in samples:
            lr_val = s.get("lr")
            pc_val = s.get("pc", 0)
            if lr_val is not None and (lr_val & 0xFFFFFF00) == 0xFFFFFF00:
                exception_detected = True
                exception_desc = f"检测到中断/异常发生 (LR: 0x{lr_val:08X}, PC: 0x{pc_val:08X})"
                break

        return {
            "status": "success",
            "samples_count": len(samples),
            "duration_ms": round(duration_sec * 1000, 1),
            "samples_per_sec": rate,
            "trace_caller": trace_caller,
            "exception_detected": exception_detected,
            "exception_desc": exception_desc,
            "samples": samples
        }


class RTTController:
    """
    Segger RTT Controller supporting both J-Link (via pylink-square) and DAPLink (via PyOCD).
    Exposes a local TCP socket bridge so Tauri or any terminal can stream bi-directional RTT traffic.
    """
    _lock = threading.Lock()
    _running = False
    _thread = None
    _server_sock = None
    _client_sock = None
    _tcp_port = 0

    _mode = None  # 'jlink' or 'pyocd'
    _jlink = None
    _session = None
    _lease = None

    _ram_start = 0x20000000
    _ram_size = 0x20000
    _block_address = None
    _rx_buf = bytearray()
    _tx_queue: List[bytes] = []
    _buf_lock = threading.Lock()
    _max_rx_buf = 262144

    @classmethod
    def read_rtt(cls, max_bytes: int = 4096, clear_buffer: bool = True) -> Dict[str, Any]:
        if not cls._running:
            raise RuntimeError("RTT stream is not active; call start_rtt first")
        limit = max(1, min(int(max_bytes), cls._max_rx_buf))
        with cls._buf_lock:
            chunk = bytes(cls._rx_buf[:limit])
            if clear_buffer and chunk:
                del cls._rx_buf[:len(chunk)]
            remaining = len(cls._rx_buf)
        return {
            "status": "ok",
            "bytes_read": len(chunk),
            "remaining_bytes": remaining,
            "data": chunk.decode("utf-8", errors="replace"),
            "hex": chunk.hex(" ").upper(),
        }

    @classmethod
    def send_rtt(cls, data: str) -> Dict[str, Any]:
        if not cls._running:
            raise RuntimeError("RTT stream is not active; call start_rtt first")
        raw = data.encode("utf-8")
        with cls._buf_lock:
            cls._tx_queue.append(raw)
        return {"status": "queued", "bytes": len(raw)}

    @classmethod
    def start_rtt(cls, probe_id: Optional[str] = None, target_override: Optional[str] = None,
                  block_address: Optional[int] = None, probe_type: Optional[str] = None,
                  ram_start: Optional[int] = None, ram_size: Optional[int] = None) -> Dict[str, Any]:
        with cls._lock:
            if cls._running:
                return {
                    "status": "already_running",
                    "tcp_port": cls._tcp_port,
                    "mode": cls._mode
                }

            cls._block_address = block_address
            cls._ram_start = int(ram_start) if ram_start is not None else 0x20000000
            cls._ram_size = max(0x1000, int(ram_size) if ram_size is not None else 0x20000)

            # Create ephemeral TCP server for bi-directional streaming
            cls._server_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            cls._server_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            cls._server_sock.bind(("127.0.0.1", 0))
            cls._server_sock.listen(1)
            cls._tcp_port = cls._server_sock.getsockname()[1]

            # Decide probe type if not specified
            chosen_type = (probe_type or "").lower()
            if not chosen_type:
                for p in PyOCDController.list_probes():
                    if not probe_id or p["unique_id"] == probe_id:
                        chosen_type = p.get("probe_type", "generic")
                        break

            cls._running = True

            if chosen_type == "jlink" and ensure_pylink():
                try:
                    cls._start_jlink(probe_id, target_override, block_address)
                    cls._mode = "jlink"
                except Exception as e:
                    raise RuntimeError(f"J-Link RTT start failed: {e}") from e
            else:
                cls._start_pyocd(probe_id, target_override, block_address)
                cls._mode = "pyocd"

            # Launch background streaming worker thread
            cls._thread = threading.Thread(target=cls._rtt_worker_loop, daemon=True)
            cls._thread.start()

            return {
                "status": "started",
                "tcp_port": cls._tcp_port,
                "mode": cls._mode,
                "probe_type": chosen_type,
                "ram_start": f"0x{cls._ram_start:08X}",
                "ram_size": f"0x{cls._ram_size:X}"
            }

    @classmethod
    def _start_jlink(cls, probe_id: Optional[str], target_override: Optional[str], block_address: Optional[int]):
        _PersistentProbePool.release_all()
        cls._lease = ProbeLease(probe_id)
        cls._jlink = pylink.JLink()
        if probe_id and probe_id.isdigit():
            cls._jlink.open(int(probe_id))
        else:
            cls._jlink.open()

        chip = normalize_target(target_override) or "cortex_m"
        cls._jlink.set_tif(pylink.enums.JLinkInterfaces.SWD)
        cls._jlink.connect(chip)
        cb_addr = block_address if block_address else cls._block_address
        cls._jlink.rtt_start(cb_addr)
        logger.info(f"J-Link RTT started on target {chip} (CB addr: {cb_addr})")

    @classmethod
    def _start_pyocd(cls, probe_id: Optional[str], target_override: Optional[str], block_address: Optional[int]):
        norm_target = normalize_target(target_override) or "cortex_m"
        cls._session = PyOCDController._create_session(probe_id, norm_target, auto_open=False)
        cls._session.open()
        logger.info(f"PyOCD session opened for RTT on target {norm_target}")

    @classmethod
    def _rtt_worker_loop(cls):
        """Worker thread that pumps RTT Up/Down buffers into both an in-memory ring (for MCP read_rtt/send_rtt)
        and an optional non-blocking local TCP client."""
        logger.info(f"RTT TCP Bridge listening on 127.0.0.1:{cls._tcp_port}")
        cls._server_sock.setblocking(False)
        client = None
        cb_address = cls._block_address
        up_buf_ptr = None
        up_buf_size = 0
        down_cb_offset = None
        down_buf_ptr = None
        down_buf_size = 0

        def _load_rtt_cb_descriptors(target_obj, addr: int):
            nonlocal up_buf_ptr, up_buf_size, down_cb_offset, down_buf_ptr, down_buf_size
            hdr = bytes(target_obj.read_memory_block8(addr, 48))
            if len(hdr) < 48 or hdr[:10] != b"SEGGER RTT":
                return False
            max_up = int.from_bytes(hdr[16:20], "little")
            max_down = int.from_bytes(hdr[20:24], "little")
            if max_up == 0 or max_up > 16 or max_down > 16:
                return False
            u_ptr = int.from_bytes(hdr[28:32], "little")
            u_sz = int.from_bytes(hdr[32:36], "little")
            if not u_ptr or not (0 < u_sz <= 1024 * 1024):
                return False
            up_buf_ptr = u_ptr
            up_buf_size = u_sz
            down_cb_offset = 24 + 24 * max_up
            if max_down > 0:
                ddesc = bytes(target_obj.read_memory_block8(addr + down_cb_offset, 24))
                if len(ddesc) >= 12:
                    d_ptr = int.from_bytes(ddesc[4:8], "little")
                    d_sz = int.from_bytes(ddesc[8:12], "little")
                    if d_ptr and 2 <= d_sz <= 1024 * 1024:
                        down_buf_ptr = d_ptr
                        down_buf_size = d_sz
            return True

        while cls._running:
            try:
                if client is None and cls._server_sock is not None:
                    try:
                        accepted, addr = cls._server_sock.accept()
                        logger.info(f"RTT TCP Bridge connected by client: {addr}")
                        accepted.setblocking(False)
                        client = accepted
                        cls._client_sock = accepted
                    except BlockingIOError:
                        pass
                    except Exception:
                        pass

                rx_chunk = b""
                # A. Read outgoing RTT data from Target MCU
                if cls._mode == "jlink" and cls._jlink:
                    try:
                        data = cls._jlink.rtt_read(0, 1024)
                        if data:
                            rx_chunk = bytes(data)
                    except Exception as e:
                        logger.debug(f"JLink RTT read error: {e}")

                elif cls._mode == "pyocd" and cls._session:
                    target = cls._session.board.target
                    if cb_address is None:
                        try:
                            start_ram = cls._ram_start
                            total_len = cls._ram_size
                            chunk_size = 0x8000
                            overlap = 16
                            offset = 0
                            while offset < total_len and cb_address is None:
                                cur_addr = start_ram + offset
                                cur_len = min(chunk_size, total_len - offset)
                                words = target.read_memory_block32(cur_addr, max(1, cur_len // 4))
                                raw_bytes = bytearray()
                                for w in words:
                                    raw_bytes.extend(w.to_bytes(4, 'little'))
                                search_pos = 0
                                while True:
                                    magic_idx = raw_bytes.find(b"SEGGER RTT\x00\x00\x00\x00\x00\x00", search_pos)
                                    if magic_idx == -1:
                                        break
                                    cand = cur_addr + magic_idx
                                    if _load_rtt_cb_descriptors(target, cand):
                                        cb_address = cand
                                        logger.info(f"PyOCD found SEGGER RTT CB at 0x{cb_address:08X} (UpBuffer: 0x{up_buf_ptr:08X}, size {up_buf_size}B)")
                                        break
                                    search_pos = magic_idx + 1
                                if cur_len < chunk_size:
                                    break
                                offset += chunk_size - overlap
                        except Exception as e:
                            logger.debug(f"Scanning for RTT CB failed: {e}")
                    elif up_buf_ptr is None:
                        try:
                            _load_rtt_cb_descriptors(target, cb_address)
                        except Exception as e:
                            logger.debug(f"Reading explicit RTT CB at 0x{cb_address:08X} failed: {e}")

                    if cb_address and up_buf_ptr and up_buf_size > 0:
                        try:
                            wr_off = target.read32(cb_address + 36)
                            rd_off = target.read32(cb_address + 40)
                            if wr_off != rd_off and wr_off < up_buf_size and rd_off < up_buf_size:
                                if wr_off > rd_off:
                                    to_read = min(4096, wr_off - rd_off)
                                    data = target.read_memory_block8(up_buf_ptr + rd_off, to_read)
                                    target.write32(cb_address + 40, rd_off + len(data))
                                else:
                                    to_read1 = min(4096, up_buf_size - rd_off)
                                    d1 = target.read_memory_block8(up_buf_ptr + rd_off, to_read1)
                                    new_rd = (rd_off + len(d1)) % up_buf_size
                                    d2 = []
                                    if new_rd == 0 and wr_off > 0 and len(d1) < 4096:
                                        d2 = target.read_memory_block8(up_buf_ptr, min(4096 - len(d1), wr_off))
                                        new_rd = len(d2)
                                    data = d1 + d2
                                    target.write32(cb_address + 40, new_rd)
                                if data:
                                    rx_chunk = bytes(data)
                        except Exception as e:
                            logger.debug(f"PyOCD RTT read cycle: {e}")

                if rx_chunk:
                    with cls._buf_lock:
                        cls._rx_buf.extend(rx_chunk)
                        if len(cls._rx_buf) > cls._max_rx_buf:
                            del cls._rx_buf[:len(cls._rx_buf) - cls._max_rx_buf]
                    if client is not None:
                        try:
                            client.sendall(rx_chunk)
                        except Exception:
                            try:
                                client.close()
                            except Exception:
                                pass
                            client = None
                            cls._client_sock = None

                # B. Flush MCP queued TX and optional TCP client TX -> Target MCU RTT Down Buffer
                pending_tx: List[bytes] = []
                with cls._buf_lock:
                    if cls._tx_queue:
                        pending_tx.extend(cls._tx_queue)
                        cls._tx_queue.clear()
                if client is not None:
                    try:
                        client_data = client.recv(1024)
                        if client_data:
                            pending_tx.append(client_data)
                        elif client_data == b"":
                            client.close()
                            client = None
                            cls._client_sock = None
                    except (BlockingIOError, socket.error):
                        pass
                for chunk_out in pending_tx:
                    if cls._mode == "jlink" and cls._jlink:
                        cls._jlink.rtt_write(0, list(chunk_out))
                    elif cls._mode == "pyocd" and cls._session and cb_address and down_cb_offset and down_buf_ptr and down_buf_size >= 2:
                        try:
                            target = cls._session.board.target
                            wr_addr = cb_address + down_cb_offset + 12
                            wr_off = target.read32(wr_addr)
                            rd_off = target.read32(wr_addr + 4)
                            if wr_off < down_buf_size and rd_off < down_buf_size:
                                free_sp = (rd_off - wr_off - 1) if rd_off > wr_off else (down_buf_size - wr_off + rd_off - 1)
                                to_w = min(len(chunk_out), free_sp, 256)
                                if to_w > 0:
                                    first_n = min(to_w, down_buf_size - wr_off)
                                    target.write_memory_block8(down_buf_ptr + wr_off, list(chunk_out[:first_n]))
                                    new_wr = (wr_off + first_n) % down_buf_size
                                    if first_n < to_w:
                                        rem = to_w - first_n
                                        target.write_memory_block8(down_buf_ptr, list(chunk_out[first_n:to_w]))
                                        new_wr = rem
                                    target.write32(wr_addr, new_wr)
                        except Exception as e:
                            logger.debug(f"PyOCD RTT down-channel write error: {e}")

                time.sleep(0.01)
            except Exception as e:
                logger.error(f"RTT streaming loop exception: {e}")
                break

        logger.info("RTT worker loop finished.")
        cls.stop_rtt()

    @classmethod
    def stop_rtt(cls) -> Dict[str, Any]:
        worker = None
        with cls._lock:
            cls._running = False
            worker = cls._thread
            if cls._client_sock:
                try:
                    cls._client_sock.close()
                except Exception:
                    pass
                cls._client_sock = None
            if cls._server_sock:
                try:
                    cls._server_sock.close()
                except Exception:
                    pass
                cls._server_sock = None

        if worker and worker is not threading.current_thread() and worker.is_alive():
            worker.join(timeout=2.5)

        with cls._lock:
            if cls._thread is worker and (not worker or not worker.is_alive()):
                cls._thread = None
            if cls._jlink:
                try:
                    cls._jlink.rtt_stop()
                    cls._jlink.close()
                except Exception:
                    pass
                cls._jlink = None

            if cls._session:
                try:
                    cls._session.close()
                except Exception:
                    pass
                cls._session = None

            if cls._lease:
                cls._lease.close()
                cls._lease = None
            with cls._buf_lock:
                cls._rx_buf.clear()
                cls._tx_queue.clear()
            cls._tcp_port = 0
            cls._mode = None
            trim_process_memory()
            return {"status": "stopped"}


def format_bytes(size: int) -> str:
    """Format byte size into human-readable string."""
    if size < 1024:
        return f"{size} B"
    elif size < 1024 * 1024:
        return f"{size / 1024:.2f} KB"
    else:
        return f"{size / (1024 * 1024):.2f} MB"


class FirmwareResourceAnalyzer:
    """
    Analyzes embedded ARM Cortex-M firmware (.axf / .elf / binary ELF) for total RAM/ROM footprint,
    compiler toolchain detection (GCC, ARMCC, ARMClang), section layout, and module-level attribution.
    """

    @staticmethod
    def analyze(
        file_path: str,
        chip_flash_size: Optional[int] = None,
        chip_ram_size: Optional[int] = None,
        max_symbols_per_module: int = 25
    ) -> Dict[str, Any]:
        if not os.path.exists(file_path):
            raise FileNotFoundError(f"Firmware file not found: {file_path}")

        from map_analyzer import MapFileAnalyzer
        if file_path.lower().endswith(".map") or MapFileAnalyzer.is_map_file(file_path):
            return MapFileAnalyzer.analyze(file_path, chip_flash_size, chip_ram_size, max_symbols_per_module)

        # Check for companion .map file
        base_name = os.path.splitext(file_path)[0]
        dir_name = os.path.dirname(file_path)
        candidates = [
            base_name + ".map",
            os.path.join(dir_name, "listing", os.path.basename(base_name) + ".map"),
            os.path.join(dir_name, "..", "listing", os.path.basename(base_name) + ".map")
        ]
        for c in candidates:
            if os.path.isfile(c):
                try:
                    logger.info(f"Found companion map file for {file_path}: {c}")
                    res = MapFileAnalyzer.analyze(c, chip_flash_size, chip_ram_size, max_symbols_per_module)
                    res["file_path"] = file_path
                    res["file_name"] = os.path.basename(file_path)
                    return res
                except Exception as e:
                    logger.warning(f"Failed to parse companion map {c}: {e}, falling back to ELF parser")

        try:
            from elftools.elf.elffile import ELFFile
            from elftools.elf.sections import SymbolTableSection
        except ImportError:
            raise RuntimeError("pyelftools is not installed in Python daemon.")

        file_stat = os.stat(file_path)
        file_size = file_stat.st_size
        file_name = os.path.basename(file_path)

        with open(file_path, "rb") as f:
            magic = f.read(4)
            if magic != b"\x7fELF":
                raise ValueError(f"Invalid ELF/AXF binary: header magic is {magic!r}, expected '\\x7fELF'")
            f.seek(0)
            elf = ELFFile(f)

            # 1. Toolchain & Architecture Detection
            toolchain_type = "generic"
            toolchain_name = "Generic ELF Toolchain"
            raw_producer = ""

            comment_sec = elf.get_section_by_name(".comment")
            if comment_sec:
                try:
                    cdata = comment_sec.data().decode("utf-8", errors="ignore")
                    first_line = cdata.split("\n")[0].split("\x00")[0].strip()
                    raw_producer = first_line
                    if "GCC" in cdata or "GNU" in cdata:
                        toolchain_type = "gcc"
                        toolchain_name = f"GNU Arm GCC ({first_line})"
                    elif "ARM Compiler for Embedded 6" in cdata or "armclang" in cdata:
                        toolchain_type = "armclang"
                        toolchain_name = "Arm Compiler 6 (armclang)"
                    elif "ARM Compiler 5" in cdata or "ArmLink" in cdata or "ARM Linker" in cdata:
                        toolchain_type = "armcc"
                        toolchain_name = "Arm Compiler 5 (armcc / armlink)"
                except Exception:
                    pass

            if elf.has_dwarf_info():
                try:
                    di = elf.get_dwarf_info()
                    for cu in di.iter_CUs():
                        top_die = cu.get_top_DIE()
                        prod = top_die.attributes.get("DW_AT_producer")
                        if prod:
                            p_val = prod.value.decode("utf-8", errors="ignore")
                            if not raw_producer:
                                raw_producer = p_val
                            if toolchain_type == "generic":
                                if "GNU" in p_val or "GCC" in p_val:
                                    toolchain_type = "gcc"
                                    toolchain_name = f"GNU GCC ({p_val[:60]})"
                                elif "Arm Compiler 6" in p_val or "clang" in p_val:
                                    toolchain_type = "armclang"
                                    toolchain_name = "Arm Compiler 6 (armclang)"
                                elif "ARM Compiler" in p_val or "ArmC" in p_val:
                                    toolchain_type = "armcc"
                                    toolchain_name = "Arm Compiler 5 (armcc)"
                            break
                except Exception:
                    pass

            arch = elf.header.get("e_machine", "EM_ARM")
            arch_name = "ARM Cortex-M" if arch == "EM_ARM" else str(arch)

            # 2. Section Classification
            sections_info = []
            code_bytes = 0
            ro_data_bytes = 0
            rw_data_bytes = 0
            zi_data_bytes = 0

            for s in elf.iter_sections():
                name = s.name
                size = s["sh_size"]
                flags = s["sh_flags"]
                stype = s["sh_type"]
                addr = s["sh_addr"]

                if size == 0:
                    continue

                alloc = bool(flags & 0x2)      # SHF_ALLOC
                exec_instr = bool(flags & 0x4) # SHF_EXECINSTR
                write = bool(flags & 0x1)      # SHF_WRITE

                category = "Other"
                target = "None"

                if alloc:
                    if exec_instr:
                        category = "Code"
                        target = "ROM"
                        code_bytes += size
                    elif write:
                        if stype == "SHT_NOBITS":
                            category = "ZI-Data"
                            target = "RAM"
                            zi_data_bytes += size
                        else:
                            category = "RW-Data"
                            target = "ROM+RAM"
                            rw_data_bytes += size
                    else:
                        category = "RO-Data"
                        target = "ROM"
                        ro_data_bytes += size

                flags_str = ""
                if alloc: flags_str += "A"
                if write: flags_str += "W"
                if exec_instr: flags_str += "X"

                sections_info.append({
                    "name": name or f"[sec_{len(sections_info)}]",
                    "type": stype,
                    "address": f"0x{addr:08X}",
                    "raw_address": addr,
                    "size": size,
                    "size_str": format_bytes(size),
                    "flags": flags_str,
                    "category": category,
                    "target": target
                })

            rom_total_bytes = code_bytes + ro_data_bytes + rw_data_bytes
            ram_total_bytes = rw_data_bytes + zi_data_bytes

            # 3. DWARF Compile Unit Indexing (Range Map)
            cu_func_ranges = []
            if elf.has_dwarf_info():
                try:
                    di = elf.get_dwarf_info()
                    for cu in di.iter_CUs():
                        top_die = cu.get_top_DIE()
                        name_attr = top_die.attributes.get("DW_AT_name")
                        if not name_attr:
                            continue
                        full_path = name_attr.value.decode("utf-8", errors="ignore").replace("\\", "/")
                        file_base = os.path.basename(full_path)

                        for die in cu.iter_DIEs():
                            if die.tag == "DW_TAG_subprogram":
                                low = die.attributes.get("DW_AT_low_pc")
                                high = die.attributes.get("DW_AT_high_pc")
                                if low and high:
                                    l_val = low.value
                                    h_val = high.value
                                    if getattr(high, "form", "").startswith("DW_FORM_data"):
                                        h_val = l_val + h_val
                                    cu_func_ranges.append((l_val, h_val, file_base, full_path))
                except Exception:
                    pass

            cu_func_ranges.sort(key=lambda x: x[0])

            def find_cu_for_address(addr: int) -> Optional[tuple]:
                for l_val, h_val, f_base, f_path in cu_func_ranges:
                    if l_val <= addr < h_val:
                        return f_base, f_path
                return None

            # 4. Symbol & Module Attribution
            modules_map = defaultdict(lambda: {
                "name": "",
                "full_path": "",
                "code": 0,
                "ro_data": 0,
                "rw_data": 0,
                "zi_data": 0,
                "symbols": []
            })

            symtab = None
            for s in elf.iter_sections():
                if isinstance(s, SymbolTableSection):
                    symtab = s
                    break

            current_file_base = "system_lib"
            current_file_path = "[System / Core Library]"
            total_symbols_count = 0

            if symtab:
                for sym in symtab.iter_symbols():
                    st_type = sym["st_info"]["type"]
                    st_size = sym["st_size"]
                    st_value = sym["st_value"]
                    name = sym.name

                    if not name or name.startswith("$"):
                        continue

                    if st_type == "STT_FILE":
                        current_file_path = name.replace("\\", "/")
                        current_file_base = os.path.basename(current_file_path)
                        continue

                    if st_size > 0:
                        shndx = sym["st_shndx"]
                        if isinstance(shndx, int) and shndx < elf.num_sections():
                            sec = elf.get_section(shndx)
                            flags = sec["sh_flags"]
                            stype = sec["sh_type"]

                            alloc = bool(flags & 0x2)
                            exec_instr = bool(flags & 0x4)
                            write = bool(flags & 0x1)

                            if alloc:
                                total_symbols_count += 1
                                target_file_base = current_file_base
                                target_file_path = current_file_path

                                if exec_instr:
                                    matched_cu = find_cu_for_address(st_value)
                                    if matched_cu:
                                        target_file_base, target_file_path = matched_cu

                                mod_entry = modules_map[target_file_base]
                                mod_entry["name"] = target_file_base
                                if not mod_entry["full_path"] or mod_entry["full_path"] == "[System / Core Library]":
                                    mod_entry["full_path"] = target_file_path

                                sym_category = "Other"
                                if exec_instr:
                                    mod_entry["code"] += st_size
                                    sym_category = "Code"
                                elif write:
                                    if stype == "SHT_NOBITS":
                                        mod_entry["zi_data"] += st_size
                                        sym_category = "ZI-Data"
                                    else:
                                        mod_entry["rw_data"] += st_size
                                        sym_category = "RW-Data"
                                else:
                                    mod_entry["ro_data"] += st_size
                                    sym_category = "RO-Data"

                                mod_entry["symbols"].append({
                                    "name": name,
                                    "kind": "func" if exec_instr else "object",
                                    "address": f"0x{st_value:08X}",
                                    "raw_address": st_value,
                                    "size": st_size,
                                    "size_str": format_bytes(st_size),
                                    "category": sym_category
                                })

            module_list = []
            for mod_key, mod_val in modules_map.items():
                m_code = mod_val["code"]
                m_ro = mod_val["ro_data"]
                m_rw = mod_val["rw_data"]
                m_zi = mod_val["zi_data"]
                m_rom = m_code + m_ro + m_rw
                m_ram = m_rw + m_zi

                mod_symbols = sorted(mod_val["symbols"], key=lambda s: s["size"], reverse=True)

                module_list.append({
                    "name": mod_val["name"] or mod_key,
                    "full_path": mod_val["full_path"] or mod_key,
                    "code": m_code,
                    "ro_data": m_ro,
                    "rw_data": m_rw,
                    "zi_data": m_zi,
                    "rom_total": m_rom,
                    "ram_total": m_ram,
                    "code_str": format_bytes(m_code),
                    "ro_data_str": format_bytes(m_ro),
                    "rw_data_str": format_bytes(m_rw),
                    "zi_data_str": format_bytes(m_zi),
                    "rom_total_str": format_bytes(m_rom),
                    "ram_total_str": format_bytes(m_ram),
                    "rom_percent": round((m_rom / rom_total_bytes * 100), 2) if rom_total_bytes > 0 else 0.0,
                    "ram_percent": round((m_ram / ram_total_bytes * 100), 2) if ram_total_bytes > 0 else 0.0,
                    "symbols_count": len(mod_symbols),
                    "symbols": mod_symbols[:max_symbols_per_module]
                })

            module_list.sort(key=lambda m: m["rom_total"], reverse=True)

            flash_usage_percent = None
            ram_usage_percent = None
            flash_free_bytes = None
            ram_free_bytes = None

            if chip_flash_size and chip_flash_size > 0:
                flash_usage_percent = round((rom_total_bytes / chip_flash_size) * 100, 2)
                flash_free_bytes = max(0, chip_flash_size - rom_total_bytes)

            if chip_ram_size and chip_ram_size > 0:
                ram_usage_percent = round((ram_total_bytes / chip_ram_size) * 100, 2)
                ram_free_bytes = max(0, chip_ram_size - ram_total_bytes)

            summary = {
                "code_bytes": code_bytes,
                "ro_data_bytes": ro_data_bytes,
                "rw_data_bytes": rw_data_bytes,
                "zi_data_bytes": zi_data_bytes,
                "rom_total_bytes": rom_total_bytes,
                "ram_total_bytes": ram_total_bytes,
                "code_str": format_bytes(code_bytes),
                "ro_data_str": format_bytes(ro_data_bytes),
                "rw_data_str": format_bytes(rw_data_bytes),
                "zi_data_str": format_bytes(zi_data_bytes),
                "rom_total_str": format_bytes(rom_total_bytes),
                "ram_total_str": format_bytes(ram_total_bytes),
                "rom_code_ratio": round(code_bytes / rom_total_bytes * 100, 1) if rom_total_bytes > 0 else 0.0,
                "rom_ro_ratio": round(ro_data_bytes / rom_total_bytes * 100, 1) if rom_total_bytes > 0 else 0.0,
                "rom_rw_ratio": round(rw_data_bytes / rom_total_bytes * 100, 1) if rom_total_bytes > 0 else 0.0,
                "ram_rw_ratio": round(rw_data_bytes / ram_total_bytes * 100, 1) if ram_total_bytes > 0 else 0.0,
                "ram_zi_ratio": round(zi_data_bytes / ram_total_bytes * 100, 1) if ram_total_bytes > 0 else 0.0,
                "chip_flash_size": chip_flash_size,
                "chip_ram_size": chip_ram_size,
                "chip_flash_str": format_bytes(chip_flash_size) if chip_flash_size else None,
                "chip_ram_str": format_bytes(chip_ram_size) if chip_ram_size else None,
                "flash_usage_percent": flash_usage_percent,
                "ram_usage_percent": ram_usage_percent,
                "flash_free_bytes": flash_free_bytes,
                "ram_free_bytes": ram_free_bytes,
                "flash_free_str": format_bytes(flash_free_bytes) if flash_free_bytes is not None else None,
                "ram_free_str": format_bytes(ram_free_bytes) if ram_free_bytes is not None else None,
                "padding_total": 0,
                "padding_total_str": "0 B",
                "parse_status": {"warnings": 0, "inferred": 0, "format": "ELF / DWARF"}
            }

            # Top metrics
            all_funcs = []
            all_objs = []
            for m in module_list:
                for s in m.get("symbols", []):
                    if s.get("type") in ("Function", "Code"):
                        all_funcs.append(s)
                    else:
                        all_objs.append(s)
            all_funcs.sort(key=lambda x: x.get("size", 0), reverse=True)
            all_objs.sort(key=lambda x: x.get("size", 0), reverse=True)

            top_metrics = {
                "max_function": all_funcs[0] if all_funcs else {"name": "N/A", "size": 0, "size_str": "0 B"},
                "max_object": all_objs[0] if all_objs else {"name": "N/A", "size": 0, "size_str": "0 B"},
                "total_padding": {"size": 0, "size_str": "0 B"},
                "heap_stack_gap": {"size": max(0, ram_free_bytes or 0), "size_str": format_bytes(ram_free_bytes or 0), "low_margin": (ram_free_bytes or 0) < 2048}
            }

            # Treemap
            flash_treemap = {
                "name": "FLASH",
                "size": rom_total_bytes,
                "categories": [
                    {
                        "name": ".text (Code)",
                        "type": "code",
                        "color": "#3b82f6",
                        "size": code_bytes,
                        "size_str": format_bytes(code_bytes),
                        "percent": summary["rom_code_ratio"],
                        "items": [{"name": m["name"], "size": m["code"], "size_str": m["code_str"], "type": "code", "object": m["full_path"]} for m in module_list if m["code"] > 0][:12]
                    },
                    {
                        "name": ".rodata (RO)",
                        "type": "ro",
                        "color": "#a855f7",
                        "size": ro_data_bytes,
                        "size_str": format_bytes(ro_data_bytes),
                        "percent": summary["rom_ro_ratio"],
                        "items": [{"name": m["name"], "size": m["ro_data"], "size_str": m["ro_data_str"], "type": "ro", "object": m["full_path"]} for m in module_list if m["ro_data"] > 0][:12]
                    },
                    {
                        "name": ".data_init (RW)",
                        "type": "rw",
                        "color": "#f97316",
                        "size": rw_data_bytes,
                        "size_str": format_bytes(rw_data_bytes),
                        "percent": summary["rom_rw_ratio"],
                        "items": [{"name": m["name"], "size": m["rw_data"], "size_str": m["rw_data_str"], "type": "rw", "object": m["full_path"]} for m in module_list if m["rw_data"] > 0][:8]
                    },
                    {
                        "name": "Padding",
                        "type": "padding",
                        "color": "#64748b",
                        "size": 0,
                        "size_str": "0 B",
                        "percent": 0.0,
                        "items": []
                    }
                ]
            }

            ram_treemap = {
                "name": "RAM",
                "size": ram_total_bytes,
                "categories": [
                    {
                        "name": ".data (RW)",
                        "type": "rw",
                        "color": "#f97316",
                        "size": rw_data_bytes,
                        "size_str": format_bytes(rw_data_bytes),
                        "percent": summary["ram_rw_ratio"],
                        "items": [{"name": m["name"], "size": m["rw_data"], "size_str": m["rw_data_str"], "type": "rw", "object": m["full_path"]} for m in module_list if m["rw_data"] > 0][:8]
                    },
                    {
                        "name": ".bss (ZI)",
                        "type": "zi",
                        "color": "#22c55e",
                        "size": zi_data_bytes,
                        "size_str": format_bytes(zi_data_bytes),
                        "percent": summary["ram_zi_ratio"],
                        "items": [{"name": m["name"], "size": m["zi_data"], "size_str": m["zi_data_str"], "type": "zi", "object": m["full_path"]} for m in module_list if m["zi_data"] > 0][:12]
                    },
                    {
                        "name": "Free Gap (可用)",
                        "type": "free",
                        "color": "#1e293b",
                        "size": max(0, ram_free_bytes or 0),
                        "size_str": format_bytes(ram_free_bytes or 0),
                        "percent": round(max(0, ram_free_bytes or 0) / (chip_ram_size or 65536) * 100, 1),
                        "items": [{"name": "未分配自由 SRAM", "size": max(0, ram_free_bytes or 0), "size_str": format_bytes(ram_free_bytes or 0), "type": "free", "object": "System RAM"}]
                    }
                ]
            }

            # Linear memory
            flash_blocks = [
                {"name": s["name"], "start": s["address"], "size": s["size"], "size_str": s["size_str"], "type": s["category"].lower().replace("-", "_"), "section": s["name"], "object": s.get("object", "")}
                for s in sections_info if s.get("target") in ("ROM", "ROM+RAM") and s.get("size", 0) > 0
            ]
            ram_blocks = [
                {"name": ".data (RW)", "type": "rw", "size": rw_data_bytes, "size_str": format_bytes(rw_data_bytes), "growth": "none"},
                {"name": ".bss (ZI)", "type": "zi", "size": zi_data_bytes, "size_str": format_bytes(zi_data_bytes), "growth": "none"},
                {"name": f"Free Gap ({format_bytes(ram_free_bytes or 0)})", "type": "free", "size": max(0, ram_free_bytes or 0), "size_str": format_bytes(ram_free_bytes or 0), "warning": (ram_free_bytes or 0) < 2048, "growth": "none"}
            ]

            hierarchy_tree = [
                {
                    "id": "flash",
                    "label": "FLASH",
                    "size": rom_total_bytes,
                    "size_str": format_bytes(rom_total_bytes),
                    "type": "region",
                    "children": [
                        {"id": "flash_code", "label": ".text (代码)", "size": code_bytes, "size_str": format_bytes(code_bytes), "type": "code"},
                        {"id": "flash_ro", "label": ".rodata (只读数据)", "size": ro_data_bytes, "size_str": format_bytes(ro_data_bytes), "type": "ro"},
                        {"id": "flash_rw_init", "label": ".data_init (数据初值)", "size": rw_data_bytes, "size_str": format_bytes(rw_data_bytes), "type": "rw"}
                    ]
                },
                {
                    "id": "ram",
                    "label": "RAM",
                    "size": ram_total_bytes,
                    "size_str": format_bytes(ram_total_bytes),
                    "type": "region",
                    "children": [
                        {"id": "ram_data", "label": ".data (全局变量)", "size": rw_data_bytes, "size_str": format_bytes(rw_data_bytes), "type": "rw"},
                        {"id": "ram_bss", "label": ".bss (零初始化)", "size": zi_data_bytes, "size_str": format_bytes(zi_data_bytes), "type": "zi"},
                        {"id": "ram_free", "label": "Free Gap (空闲)", "size": max(0, ram_free_bytes or 0), "size_str": format_bytes(ram_free_bytes or 0), "type": "free"}
                    ]
                }
            ]

            trim_process_memory()

            return {
                "file_path": file_path,
                "file_name": file_name,
                "file_size": file_size,
                "file_size_str": format_bytes(file_size),
                "toolchain": {
                    "type": toolchain_type,
                    "name": toolchain_name,
                    "raw_producer": raw_producer
                },
                "architecture": arch_name,
                "summary": summary,
                "top_metrics": top_metrics,
                "linear_memory": {
                    "flash_base": "0x00000000",
                    "flash_end": f"0x{rom_total_bytes:08X}",
                    "flash_blocks": flash_blocks[:60],
                    "ram_base": "0x20000000",
                    "ram_end": f"0x{(0x20000000 + (chip_ram_size or 65536)):08X}",
                    "ram_blocks": ram_blocks
                },
                "treemap": {
                    "flash": flash_treemap,
                    "ram": ram_treemap
                },
                "hierarchy": hierarchy_tree,
                "sections": sections_info,
                "modules": module_list,
                "total_modules_count": len(module_list),
                "total_symbols_count": total_symbols_count
            }


class AxfSymbolParser:
    """
    Parser for Keil MDK .axf and GCC .elf files using pyelftools.
    Extracts global and static variables located in RAM with name, address, size and suggested type.
    """
    @staticmethod
    def parse_symbols(file_path: str, filter_keyword: Optional[str] = None, max_results: int = 200) -> Dict[str, Any]:
        try:
            from elftools.elf.elffile import ELFFile
            from elftools.elf.sections import SymbolTableSection
        except ImportError:
            raise RuntimeError("pyelftools is not installed in Python daemon.")

        symbols = []
        filter_kw = (filter_keyword or "").lower()

        with open(file_path, "rb") as f:
            elffile = ELFFile(f)
            
            # Locate symbol table
            symtab = None
            for section in elffile.iter_sections():
                if isinstance(section, SymbolTableSection):
                    symtab = section
                    break

            if not symtab:
                return {"file_path": file_path, "symbols": [], "count": 0, "message": "No symbol table found in AXF/ELF file."}

            for sym in symtab.iter_symbols():
                name = sym.name
                if not name or name.startswith("$") or name.startswith("."):
                    continue

                # Filter global/object variables (STT_OBJECT or STB_GLOBAL/STB_LOCAL located in RAM)
                addr = sym['st_value']
                size = sym['st_size']
                sym_type = sym['st_info']['type']
                sym_bind = sym['st_info']['bind']

                # Typically ARM Cortex-M SRAM is 0x20000000 - 0x200FFFFF or 0x10000000 - 0x100FFFFF or 0x30000000
                is_ram = (
                    (0x20000000 <= addr < 0x20100000) or
                    (0x10000000 <= addr < 0x10100000) or
                    (0x30000000 <= addr < 0x30100000)
                )

                if is_ram and size > 0 and sym_type in ('STT_OBJECT', 'STT_NOTYPE', 'STT_COMMON'):
                    if filter_kw and filter_kw not in name.lower():
                        continue

                    # Suggest format by size
                    suggested_type = "uint32"
                    if size == 1:
                        suggested_type = "uint8"
                    elif size == 2:
                        suggested_type = "uint16"
                    elif size == 4:
                        # If name contains float/temp/speed/angle, could default to float32
                        lower_n = name.lower()
                        if any(k in lower_n for k in ["flt", "float", "speed", "temp", "cur", "vol", "angle"]):
                            suggested_type = "float32"
                        else:
                            suggested_type = "int32"
                    elif size == 8:
                        suggested_type = "float64"

                    symbols.append({
                        "name": name,
                        "address": f"0x{addr:08X}",
                        "raw_address": addr,
                        "size": size,
                        "type": suggested_type,
                        "bind": sym_bind
                    })

                    if len(symbols) >= max_results:
                        break

        # Sort by address
        symbols.sort(key=lambda s: s["raw_address"])
        return {
            "file_path": file_path,
            "count": len(symbols),
            "symbols": symbols
        }

    @staticmethod
    def parse_functions(file_path: str, filter_keyword: Optional[str] = None, max_results: int = 500) -> Dict[str, Any]:
        """
        Parses Keil MDK .axf, GCC .elf, or raw ELF files (even without extension) to extract
        executable functions (STT_FUNC or code symbols in .text section) for DWT/PC profiling.
        """
        try:
            from elftools.elf.elffile import ELFFile
            from elftools.elf.sections import SymbolTableSection
        except ImportError:
            raise RuntimeError("pyelftools is not installed in Python daemon.")

        if not os.path.isfile(file_path):
            raise FileNotFoundError(f"文件不存在: {file_path}")

        functions = []
        filter_kw = (filter_keyword or "").lower()

        with open(file_path, "rb") as f:
            # Check ELF magic header 0x7F 'E' 'L' 'F'
            magic = f.read(4)
            if magic != b"\x7fELF":
                raise ValueError(f"文件不是标准的 ELF/AXF 二进制格式 (未包含 \\x7fELF 魔数): {file_path}")
            f.seek(0)
            elffile = ELFFile(f)

            symtab = None
            for section in elffile.iter_sections():
                if isinstance(section, SymbolTableSection):
                    symtab = section
                    break

            if not symtab:
                return {"file_path": file_path, "functions": [], "count": 0, "message": "ELF 文件中未找到符号表。"}

            for sym in symtab.iter_symbols():
                name = sym.name
                if not name or name.startswith("$") or name.startswith("."):
                    continue

                addr = sym['st_value']
                size = sym['st_size']
                sym_type = sym['st_info']['type']

                # Cortex-M Thumb instructions have LSB = 1 in symbol values
                clean_addr = addr & ~1

                if sym_type in ('STT_FUNC', 'STT_NOTYPE') and size > 0:
                    if filter_kw and filter_kw not in name.lower():
                        continue

                    category = "App Code"
                    lower_n = name.lower()
                    if "isr" in lower_n or "handler" in lower_n or "irq" in lower_n:
                        category = "ISR"
                    elif "ble" in lower_n or "hci" in lower_n or "ll_" in lower_n or "gap" in lower_n or "gatt" in lower_n:
                        category = "BLE Stack"
                    elif "os" in lower_n or "task" in lower_n or "xqueue" in lower_n or "vtask" in lower_n or "rt_" in lower_n:
                        category = "RTOS"
                    elif "driver" in lower_n or "hal_" in lower_n or "uart" in lower_n or "spi" in lower_n or "i2c" in lower_n or "dma" in lower_n:
                        category = "Driver/HAL"
                    elif "aes" in lower_n or "sha" in lower_n or "ecc" in lower_n or "crypto" in lower_n:
                        category = "Security"

                    functions.append({
                        "name": name,
                        "address": f"0x{clean_addr:08X}",
                        "raw_address": clean_addr,
                        "size": size,
                        "category": category
                    })

                    if len(functions) >= max_results:
                        break

        functions.sort(key=lambda x: x["raw_address"])
        return {
            "file_path": file_path,
            "count": len(functions),
            "functions": functions
        }

    @staticmethod
    def detect_lcd_framebuffer_symbol(file_path: str) -> Dict[str, Any]:
        """
        Scans global symbols in an AXF/ELF file for potential LCD framebuffers
        (e.g., matching 'lcd_buf', 'disp_buf', 'framebuffer', 'fb_mem', 'lv_disp_buf').
        """
        try:
            from elftools.elf.elffile import ELFFile
            from elftools.elf.sections import SymbolTableSection
        except ImportError:
            raise RuntimeError("pyelftools is not installed in Python daemon.")

        if not os.path.isfile(file_path):
            raise FileNotFoundError(f"文件不存在: {file_path}")

        candidates = []
        target_patterns = ["lcd", "disp", "framebuffer", "fb", "screen", "canvas", "oled"]

        with open(file_path, "rb") as f:
            magic = f.read(4)
            if magic != b"\x7fELF":
                raise ValueError(f"文件不是标准的 ELF/AXF 二进制格式: {file_path}")
            f.seek(0)
            elffile = ELFFile(f)

            symtab = None
            for section in elffile.iter_sections():
                if isinstance(section, SymbolTableSection):
                    symtab = section
                    break

            if symtab:
                for sym in symtab.iter_symbols():
                    name = sym.name
                    if not name or name.startswith("$") or name.startswith("."):
                        continue
                    addr = sym['st_value']
                    size = sym['st_size']
                    lower_n = name.lower()

                    # Check for framebuffer keywords and size > 256 bytes
                    if any(pat in lower_n for pat in target_patterns) and size >= 256:
                        # Guess dimensions if possible
                        # Common sizes: 128*64/8=1024, 320*240*2=153600, 240*240*2=115200, 160*80*2=25600, 480*320*2=307200
                        guessed_w = 320
                        guessed_h = 240
                        guessed_fmt = "rgb565"
                        if size == 1024:
                            guessed_w, guessed_h, guessed_fmt = 128, 64, "mono"
                        elif size == 115200:
                            guessed_w, guessed_h, guessed_fmt = 240, 240, "rgb565"
                        elif size == 153600:
                            guessed_w, guessed_h, guessed_fmt = 320, 240, "rgb565"
                        elif size == 307200:
                            guessed_w, guessed_h, guessed_fmt = 480, 320, "rgb565"

                        candidates.append({
                            "name": name,
                            "address": f"0x{addr:08X}",
                            "raw_address": addr,
                            "size": size,
                            "suggested_width": guessed_w,
                            "suggested_height": guessed_h,
                            "suggested_format": guessed_fmt
                        })

        return {
            "file_path": file_path,
            "count": len(candidates),
            "candidates": candidates
        }


class FirmwareMerger:
    """
    Firmware Merger for HEX and BIN files.
    - Merges multiple Intel HEX files into a single HEX or BIN file, with overlap detection.
    - Merges multiple BIN files into a single BIN or HEX file based on specified load offsets.
    - Provides segment information and memory layout preview.
    """

    @staticmethod
    def inspect_file(file_path: str, file_type: Optional[str] = None, offset: int = 0) -> Dict[str, Any]:
        """Inspects a firmware file (.hex or .bin) and returns address range, segments, and size."""
        if not os.path.isfile(file_path):
            raise FileNotFoundError(f"文件未找到: {file_path}")

        ext = os.path.splitext(file_path)[1].lower()
        t = (file_type or "").lower() or ("hex" if ext == ".hex" else "bin")
        file_size = os.path.getsize(file_path)

        if t == "hex":
            if not ensure_intelhex():
                raise RuntimeError("Python intelhex 模块未就绪，无法解析 HEX 文件")
            ih = IntelHex(file_path)
            if len(ih) == 0:
                min_addr = 0
                max_addr = 0
                segments = []
                data_size = 0
            else:
                min_addr = ih.minaddr()
                max_addr = ih.maxaddr()
                raw_segs = ih.segments()
                segments = [{"start": f"0x{s[0]:08X}", "end": f"0x{s[1]:08X}", "size": s[1] - s[0], "raw_start": s[0], "raw_end": s[1]} for s in raw_segs]
                data_size = len(ih)

            return {
                "file_path": file_path,
                "file_name": os.path.basename(file_path),
                "type": "hex",
                "file_size": file_size,
                "data_size": data_size,
                "min_addr": f"0x{min_addr:08X}",
                "max_addr": f"0x{max_addr:08X}",
                "raw_min_addr": min_addr,
                "raw_max_addr": max_addr,
                "segments": segments
            }
        else:
            # BIN file with specified base offset
            raw_start = int(offset)
            raw_end = raw_start + file_size
            segments = [{
                "start": f"0x{raw_start:08X}",
                "end": f"0x{raw_end:08X}",
                "size": file_size,
                "raw_start": raw_start,
                "raw_end": raw_end
            }]
            return {
                "file_path": file_path,
                "file_name": os.path.basename(file_path),
                "type": "bin",
                "file_size": file_size,
                "data_size": file_size,
                "min_addr": f"0x{raw_start:08X}",
                "max_addr": f"0x{max_end:08X}" if (max_end := max(0, raw_end - 1)) else "0x00000000",
                "raw_min_addr": raw_start,
                "raw_max_addr": max(0, raw_end - 1),
                "segments": segments
            }

    @staticmethod
    def merge_hex_files(
        files: List[Dict[str, Any]],
        output_path: str,
        output_format: str = "hex",
        overlap_strategy: str = "error",
        pad_byte: int = 0xFF
    ) -> Dict[str, Any]:
        """
        Merge multiple HEX files into one target file (.hex or .bin).
        - files: List of dicts, each with 'file_path', and optional 'offset' (to rebase if desired)
        - output_path: Target destination path
        - output_format: 'hex' or 'bin'
        - overlap_strategy: 'error' (raise on conflict), 'ignore' (keep earlier), 'replace' (newer overwrites earlier)
        - pad_byte: Filler byte (default 0xFF) when exporting to BIN
        """
        if not ensure_intelhex():
            raise RuntimeError("Python intelhex 模块未就绪，无法执行 HEX 合并")

        if not files:
            raise ValueError("未指定要合并的 HEX 文件")

        merged = IntelHex()
        norm_overlap = "replace" if overlap_strategy == "overwrite" else overlap_strategy
        merge_mode = norm_overlap if norm_overlap in ("error", "ignore", "replace") else "error"
        file_summaries = []

        for item in files:
            p = item.get("file_path")
            if not p or not os.path.isfile(p):
                raise FileNotFoundError(f"文件未找到: {p}")

            rebase = item.get("offset")
            ih_sub = IntelHex(p)
            if rebase is not None and str(rebase).strip():
                rb_val = int(str(rebase), 16 if str(rebase).startswith("0x") else 10)
                if rb_val != 0:
                    ih_sub.offset(rb_val)

            sub_min = ih_sub.minaddr() if len(ih_sub) > 0 else 0
            sub_max = ih_sub.maxaddr() if len(ih_sub) > 0 else 0

            try:
                merged.merge(ih_sub, overlap=merge_mode)
            except Exception as e:
                raise ValueError(f"合并文件 [{os.path.basename(p)}] 时发生地址段冲突重叠 (Overlap): {e}")

            file_summaries.append({
                "file_name": os.path.basename(p),
                "file_path": p,
                "size": len(ih_sub),
                "min_addr": f"0x{sub_min:08X}",
                "max_addr": f"0x{sub_max:08X}",
            })

        out_dir = os.path.dirname(os.path.abspath(output_path))
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)

        fmt = output_format.lower()
        if fmt == "bin":
            start_addr = merged.minaddr()
            end_addr = merged.maxaddr()
            merged.padding = pad_byte & 0xFF
            merged.tobinfile(output_path, start=start_addr, end=end_addr)
        else:
            merged.write_hex_file(output_path)

        total_size = os.path.getsize(output_path)
        min_addr = merged.minaddr() if len(merged) > 0 else 0
        max_addr = merged.maxaddr() if len(merged) > 0 else 0
        segs = [{"start": f"0x{s[0]:08X}", "end": f"0x{s[1]:08X}", "size": s[1] - s[0]} for s in merged.segments()]

        trim_process_memory()
        return {
            "status": "success",
            "output_path": output_path,
            "output_format": fmt,
            "file_size": total_size,
            "data_bytes": len(merged),
            "min_addr": f"0x{min_addr:08X}",
            "max_addr": f"0x{max_addr:08X}",
            "segments": segs,
            "merged_count": len(files),
            "inputs": file_summaries
        }

    @staticmethod
    def merge_bin_files(
        files: List[Dict[str, Any]],
        output_path: str,
        output_format: str = "bin",
        pad_byte: int = 0xFF,
        overlap_strategy: str = "error"
    ) -> Dict[str, Any]:
        """
        Merge multiple raw BIN files at defined target offsets into a unified BIN or HEX file.
        - files: List of dicts with 'file_path' and 'offset' (hex string or int, e.g. '0x02000000')
        - output_path: Output target path
        - output_format: 'bin' or 'hex'
        - pad_byte: Byte used to fill gaps between files (e.g. 0xFF or 0x00)
        - overlap_strategy: 'error', 'ignore', 'replace'
        """
        if not files:
            raise ValueError("未指定要合并的 BIN 文件列表")

        if not ensure_intelhex():
            raise RuntimeError("Python intelhex 模块未就绪，无法执行 BIN 地址合并")

        merged = IntelHex()
        norm_overlap = "replace" if overlap_strategy == "overwrite" else overlap_strategy
        merge_mode = norm_overlap if norm_overlap in ("error", "ignore", "replace") else "error"
        file_summaries = []

        for item in files:
            p = item.get("file_path")
            if not p or not os.path.isfile(p):
                raise FileNotFoundError(f"文件未找到: {p}")

            off_raw = item.get("offset", 0)
            if isinstance(off_raw, str):
                off = int(off_raw, 16 if off_raw.startswith("0x") else 10)
            else:
                off = int(off_raw)

            sub = IntelHex()
            sub.loadbin(p, offset=off)

            sub_min = sub.minaddr() if len(sub) > 0 else off
            sub_max = sub.maxaddr() if len(sub) > 0 else off

            try:
                merged.merge(sub, overlap=merge_mode)
            except Exception as e:
                raise ValueError(f"合并 BIN 文件 [{os.path.basename(p)}] @ 0x{off:08X} 发生冲突重叠 (Overlap): {e}")

            file_summaries.append({
                "file_name": os.path.basename(p),
                "file_path": p,
                "offset": f"0x{off:08X}",
                "size": os.path.getsize(p),
                "min_addr": f"0x{sub_min:08X}",
                "max_addr": f"0x{sub_max:08X}",
            })

        out_dir = os.path.dirname(os.path.abspath(output_path))
        if out_dir:
            os.makedirs(out_dir, exist_ok=True)

        fmt = output_format.lower()
        if fmt == "hex":
            merged.write_hex_file(output_path)
        else:
            start_addr = merged.minaddr()
            end_addr = merged.maxaddr()
            merged.padding = pad_byte & 0xFF
            merged.tobinfile(output_path, start=start_addr, end=end_addr)

        total_size = os.path.getsize(output_path)
        min_addr = merged.minaddr() if len(merged) > 0 else 0
        max_addr = merged.maxaddr() if len(merged) > 0 else 0
        segs = [{"start": f"0x{s[0]:08X}", "end": f"0x{s[1]:08X}", "size": s[1] - s[0]} for s in merged.segments()]

        trim_process_memory()
        return {
            "status": "success",
            "output_path": output_path,
            "output_format": fmt,
            "file_size": total_size,
            "data_bytes": len(merged),
            "min_addr": f"0x{min_addr:08X}",
            "max_addr": f"0x{max_addr:08X}",
            "segments": segs,
            "merged_count": len(files),
            "inputs": file_summaries
        }



class JScopeController:
    """
    JScope-like background memory sampling engine.
    Periodically polls watched RAM variables over SWD and streams telemetry text to a local TCP socket.
    """
    _lock = threading.Lock()
    _running = False
    _thread = None
    _server_sock = None
    _client_sock = None
    _tcp_port = 0
    _interval_ms = 20
    _interval_us = 20000
    _interval_sec = 0.02
    _swd_frequency_hz = 10_000_000
    _vars = []  # [{name, address, size, type}]

    _mode = None
    _jlink = None
    _session = None
    _lease = None
    _ring_lock = threading.Lock()
    _sample_ring = collections.deque(maxlen=1000)
    _total_samples = 0
    _last_error: Optional[str] = None

    @classmethod
    def read_samples(cls, max_samples: int = 200, clear: bool = False) -> Dict[str, Any]:
        limit = max(1, min(int(max_samples), 1000))
        with cls._ring_lock:
            items = list(cls._sample_ring)[-limit:]
            total = cls._total_samples
            last_err = cls._last_error
            if clear:
                cls._sample_ring.clear()
        stats: Dict[str, Dict[str, Any]] = {}
        for rec in items:
            vals = rec.get("values") or {}
            for k, v in vals.items():
                if v is None or isinstance(v, bool):
                    continue
                fv = float(v)
                st = stats.get(k)
                if st is None:
                    stats[k] = {"count": 1, "min": fv, "max": fv, "sum": fv, "last": v}
                else:
                    st["count"] += 1
                    if fv < st["min"]:
                        st["min"] = fv
                    if fv > st["max"]:
                        st["max"] = fv
                    st["sum"] += fv
                    st["last"] = v
        summary = {}
        for k, st in stats.items():
            summary[k] = {
                "count": st["count"],
                "min": round(st["min"], 6),
                "max": round(st["max"], 6),
                "mean": round(st["sum"] / st["count"], 6),
                "last": st["last"],
            }
        return {
            "running": cls._running,
            "total_samples": total,
            "returned_count": len(items),
            "last_error": last_err,
            "stats": summary,
            "samples": items,
        }

    @classmethod
    def start_sampling(cls, variables: List[Dict[str, Any]], interval_ms: int = 20,
                       probe_id: Optional[str] = None, target_override: Optional[str] = None,
                       probe_type: Optional[str] = None, interval_us: Optional[int] = None,
                       swd_frequency_hz: Optional[int] = None) -> Dict[str, Any]:
        with cls._lock:
            if cls._running or (cls._thread and cls._thread.is_alive()):
                raise RuntimeError('JScope sampling is already active or stopping; stop it before starting another session')

            if not variables:
                raise ValueError("No variables specified for JScope sampling")

            cls._vars = variables
            if interval_us is not None and interval_us > 0:
                cls._interval_us = max(1, interval_us)
                cls._interval_sec = cls._interval_us / 1_000_000.0
                cls._interval_ms = max(1, int(round(cls._interval_us / 1000.0)))
            else:
                cls._interval_ms = max(1, interval_ms)
                cls._interval_sec = cls._interval_ms / 1000.0
                cls._interval_us = cls._interval_ms * 1000

            cls._swd_frequency_hz = int(swd_frequency_hz) if swd_frequency_hz and swd_frequency_hz > 0 else 10_000_000

            # Create TCP server
            cls._server_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            cls._server_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            cls._server_sock.bind(("127.0.0.1", 0))
            cls._server_sock.listen(1)
            cls._tcp_port = cls._server_sock.getsockname()[1]

            chosen_type = (probe_type or "").lower()
            if not chosen_type:
                for p in PyOCDController.list_probes():
                    if not probe_id or p["unique_id"] == probe_id:
                        chosen_type = p.get("probe_type", "generic")
                        break

            if chosen_type == "jlink" and ensure_pylink():
                try:
                    _PersistentProbePool.release_all()
                    cls._lease = ProbeLease(probe_id)
                    cls._jlink = pylink.JLink()
                    if probe_id and probe_id.isdigit():
                        cls._jlink.open(int(probe_id))
                    else:
                        cls._jlink.open()
                    cls._jlink.set_tif(pylink.enums.JLinkInterfaces.SWD)
                    cls._jlink.connect(target_override or "Cortex-M4")
                    # Set J-Link SWD clock frequency in kHz
                    speed_khz = max(100, cls._swd_frequency_hz // 1000)
                    try:
                        cls._jlink.set_speed(speed_khz)
                        logger.info(f"JScope J-Link SWD speed set to {speed_khz} kHz ({cls._swd_frequency_hz} Hz)")
                    except Exception as e:
                        logger.warning(f"Could not set J-Link speed: {e}")
                    cls._mode = "jlink"
                except Exception as e:
                    raise RuntimeError(f"JScope J-Link start failed: {e}") from e
            else:
                cls._session = PyOCDController._create_session(probe_id, target_override, auto_open=False, frequency=cls._swd_frequency_hz)
                cls._session.open()
                logger.info(f"JScope PyOCD SWD frequency set to {cls._swd_frequency_hz} Hz")
                cls._mode = "pyocd"

            with cls._ring_lock:
                cls._sample_ring.clear()
                cls._total_samples = 0
                cls._last_error = None
            cls._running = True
            cls._thread = threading.Thread(target=cls._sample_worker_loop, daemon=True)
            cls._thread.start()

            return {
                "status": "started",
                "tcp_port": cls._tcp_port,
                "interval_ms": cls._interval_ms,
                "interval_us": cls._interval_us,
                "swd_frequency_hz": cls._swd_frequency_hz,
                "mode": cls._mode,
                "variable_count": len(cls._vars)
            }

    @staticmethod
    def _unpack_val(raw_bytes: bytes, size: int, vtype: str) -> Any:
        if not raw_bytes or len(raw_bytes) < size:
            return None
        try:
            if vtype == "float32" and size == 4:
                return struct.unpack("<f", raw_bytes[:4])[0]
            elif vtype == "float64" and size == 8:
                return struct.unpack("<d", raw_bytes[:8])[0]
            elif vtype == "int32" and size == 4:
                return struct.unpack("<i", raw_bytes[:4])[0]
            elif vtype == "uint32" and size == 4:
                return struct.unpack("<I", raw_bytes[:4])[0]
            elif vtype == "int16" and size >= 2:
                return struct.unpack("<h", raw_bytes[:2])[0]
            elif vtype == "uint16" and size >= 2:
                return struct.unpack("<H", raw_bytes[:2])[0]
            elif vtype == "int64" and size >= 8:
                return struct.unpack("<q", raw_bytes[:8])[0]
            elif vtype == "uint64" and size >= 8:
                return struct.unpack("<Q", raw_bytes[:8])[0]
            elif vtype == "int8" and size >= 1:
                return struct.unpack("<b", raw_bytes[:1])[0]
            elif vtype == "uint8" and size >= 1:
                return struct.unpack("<B", raw_bytes[:1])[0]
            else:
                return struct.unpack("<I", raw_bytes[:4])[0] if len(raw_bytes) >= 4 else int.from_bytes(raw_bytes, "little")
        except Exception:
            return None

    @classmethod
    def _sample_worker_loop(cls):
        logger.info(f"JScope sampling TCP bridge listening on port {cls._tcp_port} (Period: {cls._interval_us}us)")
        cls._server_sock.setblocking(False)
        client = None

        interval_sec = cls._interval_sec
        buffer_chunks = []
        last_flush_time = time.perf_counter()
        next_sample_time = time.perf_counter()

        # Cache variables and mode pointers
        mode = cls._mode
        jlink = cls._jlink
        target = cls._session.board.target if cls._session else None

        processed_vars = []
        for v in cls._vars:
            name = v["name"]
            addr = v["raw_address"] if "raw_address" in v else int(v["address"], 16)
            size = int(v.get("size", 4))
            vtype = v.get("type", "int32")
            processed_vars.append((name, addr, size, vtype))

        while cls._running:
            try:
                if client is None and cls._server_sock is not None:
                    try:
                        c, addr = cls._server_sock.accept()
                        logger.info(f"JScope client connected from {addr}")
                        c.setblocking(False)
                        client = c
                        cls._client_sock = client
                    except BlockingIOError:
                        pass
                    except Exception:
                        pass

                line_parts = []
                rec_vals: Dict[str, Any] = {}

                # Fast read watched variables
                for name, addr, size, vtype in processed_vars:
                    val = None
                    try:
                        if mode == "jlink" and jlink:
                            if size == 4 and vtype in ("uint32", "int32", "float32"):
                                val_u32 = jlink.memory_read32(addr, 1)[0]
                                if vtype == "float32":
                                    val = struct.unpack("<f", struct.pack("<I", val_u32))[0]
                                elif vtype == "int32":
                                    val = struct.unpack("<i", struct.pack("<I", val_u32))[0]
                                else:
                                    val = val_u32
                            else:
                                raw_bytes = bytes(jlink.memory_read8(addr, size))
                                val = cls._unpack_val(raw_bytes, size, vtype)
                        elif mode == "pyocd" and target:
                            if size == 4 and vtype in ("uint32", "int32", "float32"):
                                val_u32 = target.read32(addr)
                                if vtype == "float32":
                                    val = struct.unpack("<f", struct.pack("<I", val_u32))[0]
                                elif vtype == "int32":
                                    val = struct.unpack("<i", struct.pack("<I", val_u32))[0]
                                else:
                                    val = val_u32
                            else:
                                raw_bytes = bytes(target.read_memory_block8(addr, size))
                                val = cls._unpack_val(raw_bytes, size, vtype)
                    except Exception as err:
                        logger.debug(f"Read var {name} failed: {err}")
                        raise RuntimeError(f'Failed to sample {name}: {err}') from err

                    rec_vals[name] = val
                    if isinstance(val, float):
                        line_parts.append(f"{name}:{val:.3f}")
                    elif val is not None:
                        line_parts.append(f"{name}:{val}")

                if rec_vals:
                    with cls._ring_lock:
                        cls._sample_ring.append({"ts_ms": int(time.time() * 1000), "values": rec_vals})
                        cls._total_samples += 1

                if line_parts and client is not None:
                    buffer_chunks.append(" ".join(line_parts) + "\n")

                # Batched flushing to prevent socket bottleneck at high sampling rates (keep unsent tail on EWOULDBLOCK)
                now_perf = time.perf_counter()
                if client is not None and ((now_perf - last_flush_time >= 0.005) or len(buffer_chunks) >= 50 or interval_sec >= 0.005):
                    if buffer_chunks:
                        out_data = "".join(buffer_chunks).encode("utf-8")
                        try:
                            sent = client.send(out_data)
                            if sent < len(out_data):
                                buffer_chunks = [out_data[sent:].decode("utf-8", errors="ignore")]
                            else:
                                buffer_chunks.clear()
                        except BlockingIOError:
                            if len(buffer_chunks) > 256:
                                buffer_chunks = buffer_chunks[-64:]
                        except socket.error:
                            try:
                                client.close()
                            except Exception:
                                pass
                            client = None
                            cls._client_sock = None
                            buffer_chunks.clear()
                    last_flush_time = now_perf

                # Responsive sleep pacing (never pin CPU at 100% busy-wait)
                next_sample_time += interval_sec
                current_time = time.perf_counter()
                sleep_needed = next_sample_time - current_time

                if sleep_needed > 0:
                    remaining = sleep_needed
                    while remaining > 0 and cls._running:
                        time.sleep(min(remaining, 0.01))
                        remaining = next_sample_time - time.perf_counter()
                else:
                    if -sleep_needed > 2 * interval_sec:
                        next_sample_time = current_time

            except Exception as e:
                logger.error(f"JScope sampling loop error: {e}")
                with cls._ring_lock:
                    cls._last_error = str(e)
                break

        # Flush remaining buffer before exiting
        if buffer_chunks and client:
            try:
                client.sendall("".join(buffer_chunks).encode("utf-8"))
            except Exception:
                pass

        cls.stop_sampling()

    @classmethod
    def stop_sampling(cls) -> Dict[str, Any]:
        worker = None
        is_self = False
        with cls._lock:
            cls._running = False
            worker = cls._thread
            is_self = (worker is threading.current_thread())
            if cls._client_sock:
                try:
                    cls._client_sock.close()
                except Exception:
                    pass
                cls._client_sock = None
            if cls._server_sock:
                try:
                    cls._server_sock.close()
                except Exception:
                    pass
                cls._server_sock = None

        if worker and not is_self and worker.is_alive():
            worker.join(timeout=2.5)

        with cls._lock:
            if cls._thread is worker and (is_self or not worker or not worker.is_alive()):
                cls._thread = None
            if not is_self and worker and worker.is_alive():
                logger.warning("JScope worker still exiting; deferring probe handle close")
                return {"status": "stopping"}
            if cls._jlink:
                try:
                    cls._jlink.close()
                except Exception:
                    pass
                cls._jlink = None

            if cls._session:
                try:
                    cls._session.close()
                except Exception:
                    pass
                cls._session = None

            if cls._lease:
                cls._lease.close()
                cls._lease = None
            cls._tcp_port = 0
            cls._mode = None
            trim_process_memory()
            return {"status": "stopped"}


class DesktopBridgeClient:
    """与正在运行的 Tauri/Vue 桌面主进程进行本地进程间资源共享通信。"""
    @staticmethod
    def get_bridge_info() -> Optional[Dict[str, Any]]:
        bridge_file = Path(tempfile.gettempdir()) / "ai-hil-serial-bridge.json"
        if not bridge_file.exists():
            return None
        try:
            data = json.loads(bridge_file.read_text(encoding="utf-8"))
            pid = data.get("pid")
            port = data.get("port")
            if pid and port and is_process_running(int(pid)):
                return data
        except Exception:
            pass
        return None

    @classmethod
    def call_bridge(cls, action: str, **kwargs) -> Optional[Dict[str, Any]]:
        info = cls.get_bridge_info()
        if not info:
            return None
        port = info.get("port")
        if not port:
            return None

        # Keep a flat request for the Rust bridge.  The nested params object is
        # retained for older test bridges and third-party adapters.
        req = {"action": action, **kwargs, "params": kwargs}
        if info.get("token"):
            req["token"] = info["token"]
        try:
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            req_timeout = float(kwargs.get("timeout", 0.5) or 0.5)
            s.settimeout(max(3.5, req_timeout + 1.5))
            s.connect(("127.0.0.1", int(port)))
            s.sendall((json.dumps(req) + "\n").encode("utf-8"))

            resp_bytes = b""
            while b"\n" not in resp_bytes:
                chunk = s.recv(4096)
                if not chunk:
                    break
                resp_bytes += chunk
                if len(resp_bytes) > 4 * 1024 * 1024:
                    raise RuntimeError("Desktop bridge response exceeds 4 MiB")
            s.close()

            if resp_bytes:
                return json.loads(resp_bytes.decode("utf-8", errors="replace").strip())
            raise RuntimeError(f"Desktop UI bridge closed connection without response for {action}")
        except Exception as e:
            logger.warning(f"[DesktopBridgeClient] Bridge call error ({action}): {e}")
            if is_process_running(int(info.get("pid", 0))):
                raise RuntimeError(f"Desktop UI bridge is running (PID {info.get('pid')}) but {action} failed: {e}") from e
        return None


class ResourceBusyError(RuntimeError):
    """A physical resource is owned by the desktop or another task."""
    def __init__(self, payload: Dict[str, Any]):
        self.payload = payload
        super().__init__(payload.get("message", "Resource is busy"))


def raise_bridge_error(response: Optional[Dict[str, Any]], resource: str) -> None:
    if not response:
        return
    result = response.get("result") if isinstance(response.get("result"), dict) else response
    status = result.get("status") if isinstance(result, dict) else None
    if status == "resource_busy":
        raise ResourceBusyError({
            "status": "resource_busy",
            "resource": result.get("resource", resource),
            "owner": result.get("owner", "desktop-ui"),
            "retryable": result.get("retryable", True),
            "message": result.get("message", "Resource is owned by the desktop UI"),
        })
    if status == "error" or response.get("success") is False:
        message = result.get("message") if isinstance(result, dict) else None
        raise RuntimeError(message or response.get("error") or "Desktop bridge request failed")


class SerialController:
    """多串口并发管理与智能端口调度控制器。
    支持同时打开多个串口进行独立收发，当仅有一个串口活动时支持免传 port_name 智能路由。
    """
    _lock = threading.Lock()
    _ports: Dict[str, Any] = {}          # port_name -> serial.Serial
    _rx_buffers: Dict[str, bytearray] = {} # port_name -> bytearray
    _rx_threads: Dict[str, threading.Thread] = {}
    _running_flags: Dict[str, bool] = {}
    _journals: Dict[str, Any] = {}
    _last_active_port: Optional[str] = None

    @classmethod
    def list_ports(cls) -> List[Dict[str, Any]]:
        """枚举系统当前所有可用串口及状态。"""
        bridge_resp = DesktopBridgeClient.call_bridge("list_serial_ports")
        raise_bridge_error(bridge_resp, "serial:enumeration")
        if bridge_resp and (bridge_resp.get("success") or bridge_resp.get("status") in ("ok", "shared_read_only", "opened_shared", "already_open")):
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return res.get("ports", bridge_resp.get("ports", []))

        if not ensure_serial():
            raise RuntimeError("pyserial 未安装或不可用")

        ports = serial.tools.list_ports.comports()
        result = []
        with cls._lock:
            for p in sorted(ports, key=lambda x: x.device):
                is_open = p.device in cls._ports and cls._ports[p.device].is_open
                result.append({
                    "port": p.device,
                    "description": p.description or "",
                    "hwid": p.hwid or "",
                    "is_open": is_open,
                    "is_default": (p.device == cls._last_active_port) if cls._last_active_port else False
                })
        return result

    @classmethod
    def _read_worker(cls, port_name: str, ser: Any):
        """后台持续读取线程，存入环形/定长缓存队列。"""
        while cls._running_flags.get(port_name, False):
            try:
                if cls._ports.get(port_name) is not ser:
                    break
                if ser.in_waiting > 0:
                    data = ser.read(ser.in_waiting)
                    if data:
                        with cls._lock:
                            buf = cls._rx_buffers.setdefault(port_name, bytearray())
                            buf.extend(data)
                            # 保持最大 1MB 缓存，防止内存无限上涨
                            if len(buf) > 1024 * 1024:
                                del buf[:len(buf) - 1024 * 1024]
                        journal = cls._journals.get(port_name)
                        if journal is not None:
                            journal.append(data)
                else:
                    time.sleep(0.01)
            except Exception as e:
                logger.warning(f"Serial worker read error on {port_name}: {e}")
                if cls._ports.get(port_name) is ser:
                    journal = cls._journals.get(port_name)
                    if journal is not None:
                        journal.fail(e)
                break

    @classmethod
    def open_port(
        cls,
        port_name: str,
        baudrate: int = 115200,
        data_bits: int = 8,
        stop_bits: float = 1,
        parity: str = "N",
        timeout: float = 0.5,
        access_mode: str = "control"
    ) -> Dict[str, Any]:
        """打开指定串口，或在桌面 UI 已连接时以共享/观测模式附加。"""
        port_name = port_name.strip().upper() if port_name.upper().startswith("COM") else port_name.strip()
        if access_mode not in ("observe", "control", "shared"):
            raise ValueError("access_mode must be observe, control, or shared")
        bridge_resp = DesktopBridgeClient.call_bridge(
            "open_serial_port",
            port_name=port_name,
            baudrate=baudrate,
            data_bits=data_bits,
            stop_bits=stop_bits,
            parity=parity,
            access_mode=access_mode,
        )
        raise_bridge_error(bridge_resp, f"serial:{port_name}")
        if bridge_resp and (bridge_resp.get("success") or bridge_resp.get("status") in (
            "ok", "shared_read_only", "shared_control", "attached_observe", "opened", "opened_shared", "already_open"
        )):
            cls._last_active_port = port_name
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return {
                "status": res.get("status", "shared_read_only"),
                "port": res.get("port", port_name),
                "baudrate": res.get("baudrate", baudrate),
                "data_bits": res.get("data_bits", data_bits),
                "stop_bits": res.get("stop_bits", stop_bits),
                "parity": res.get("parity", parity),
                "dtr": res.get("dtr"),
                "rts": res.get("rts"),
                "already_open": res.get("already_open", False),
                "shared_with_vue": True,
                "owner": res.get("owner", "desktop-ui"),
                "read_only": res.get("read_only", access_mode == "observe"),
                "control_mode": res.get("control_mode", "read_only" if access_mode == "observe" else "shared"),
                "message": res.get("message", "Port shared with desktop")
            }

        if not ensure_serial():
            raise RuntimeError("pyserial 未安装或不可用")

        with cls._lock:
            if port_name in cls._ports and cls._ports[port_name].is_open:
                if cls._ports[port_name].baudrate != baudrate:
                    raise RuntimeError('Port already open at a different baud rate')
                cls._last_active_port = port_name
                return {
                    "status": "already_open",
                    "port": port_name,
                    "baudrate": cls._ports[port_name].baudrate,
                    "message": f"串口 {port_name} 已经处于打开状态"
                }

            # 解析串口参数
            parity_map = {
                "N": serial.PARITY_NONE,
                "E": serial.PARITY_EVEN,
                "O": serial.PARITY_ODD,
                "M": serial.PARITY_MARK,
                "S": serial.PARITY_SPACE
            }
            p_val = parity_map.get(parity.upper(), serial.PARITY_NONE)

            stopbits_map = {
                1: serial.STOPBITS_ONE,
                1.5: serial.STOPBITS_ONE_POINT_FIVE,
                2: serial.STOPBITS_TWO
            }
            s_val = stopbits_map.get(stop_bits, serial.STOPBITS_ONE)

            ser = serial.Serial(
                port=port_name,
                baudrate=baudrate,
                bytesize=data_bits,
                parity=p_val,
                stopbits=s_val,
                timeout=timeout
            )

            cls._ports[port_name] = ser
            cls._rx_buffers[port_name] = bytearray()
            cls._running_flags[port_name] = True
            cls._last_active_port = port_name

            t = threading.Thread(target=cls._read_worker, args=(port_name, ser), daemon=True)
            cls._rx_threads[port_name] = t
            t.start()

            active_ports = [p for p, s in cls._ports.items() if s.is_open]
            return {
                "status": "opened",
                "port": port_name,
                "baudrate": baudrate,
                "data_bits": data_bits,
                "stop_bits": stop_bits,
                "parity": parity,
                "total_open_ports": len(active_ports),
                "open_ports": active_ports
            }

    @classmethod
    def _resolve_port_name(cls, port_name: Optional[str] = None) -> str:
        """智能解析目标串口：
        1. 如果指定了 port_name 且已打开，直接使用。
        2. 如果未指定：
           - 若当前仅打开了一个串口，自动匹配使用该串口；
           - 若打开了多个串口，优先回退到最近活跃的串口 _last_active_port（若仍在打开列表中）；
           - 否则抛出明确提示，引导用户选择具体串口。
        """
        open_list = [p for p, s in cls._ports.items() if s.is_open]
        if not open_list:
            raise RuntimeError("当前未打开任何串口，请先调用 open_serial_port 打开目标串口")

        if port_name:
            target = port_name.strip().upper() if port_name.upper().startswith("COM") else port_name.strip()
            if target in open_list:
                return target
            raise RuntimeError(f"指定的串口 {port_name} 未打开。当前已打开的串口列表: {open_list}")

        # 未指定端口
        if len(open_list) == 1:
            return open_list[0]

        if cls._last_active_port and cls._last_active_port in open_list:
            return cls._last_active_port

        raise RuntimeError(f"当前打开了多个串口 {open_list}，请在参数中指定 port_name 以明确操作目标")

    @classmethod
    def close_port(cls, port_name: Optional[str] = None) -> Dict[str, Any]:
        """关闭串口或从桌面 UI 共享会话分离。若仅打开一个串口可不传 port_name。"""
        bridge_resp = DesktopBridgeClient.call_bridge("close_serial_port", port_name=port_name)
        raise_bridge_error(bridge_resp, f"serial:{port_name or 'active'}")
        if bridge_resp and (bridge_resp.get("success") or bridge_resp.get("status") in ("ok", "closed", "detached")):
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return {
                "status": res.get("status", "closed"),
                "closed_physical": res.get("closed_physical", True),
                "port": res.get("port", res.get("port_name", port_name or "active")),
                "shared_with_vue": True,
                "message": res.get("message", ""),
            }

        with cls._lock:
            target = cls._resolve_port_name(port_name)
            cls._running_flags[target] = False
            ser = cls._ports.pop(target, None)
            if ser:
                try:
                    ser.close()
                except Exception:
                    pass
            cls._rx_buffers.pop(target, None)
            cls._rx_threads.pop(target, None)
            if cls._last_active_port == target:
                remaining = [p for p, s in cls._ports.items() if s.is_open]
                cls._last_active_port = remaining[-1] if remaining else None

            remaining_ports = [p for p, s in cls._ports.items() if s.is_open]
            return {
                "status": "closed",
                "port": target,
                "remaining_open_ports": remaining_ports
            }

    @classmethod
    def send_data(
        cls,
        data: str,
        port_name: Optional[str] = None,
        is_hex: bool = False,
        append_crlf: bool = False
    ) -> Dict[str, Any]:
        """向串口发送数据。未指定 port_name 且只打开单个串口时自动免选。"""
        bridge_resp = DesktopBridgeClient.call_bridge("send_serial_data", port_name=port_name, data=data, is_hex=is_hex, append_crlf=append_crlf)
        raise_bridge_error(bridge_resp, f"serial:{port_name or 'active'}")
        if bridge_resp and (bridge_resp.get("success") or bridge_resp.get("status") == "ok"):
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return {
                "status": "sent",
                "port": res.get("port", res.get("port_name", port_name or "active")),
                "session_id": res.get("session_id"),
                "bytes_written": res.get("bytes_sent", len(data)),
                "shared_with_vue": True,
                "control_mode": res.get("control_mode", "shared"),
            }

        with cls._lock:
            target = cls._resolve_port_name(port_name)
            ser = cls._ports[target]
            cls._last_active_port = target

            if is_hex:
                hex_cleaned = "".join(data.split())
                payload = bytes.fromhex(hex_cleaned)
            else:
                text_to_send = data
                if append_crlf and not text_to_send.endswith("\r\n"):
                    if text_to_send.endswith("\n"):
                        text_to_send = text_to_send[:-1] + "\r\n"
                    else:
                        text_to_send += "\r\n"
                payload = text_to_send.encode("utf-8", errors="replace")

            bytes_written = ser.write(payload)
            ser.flush()

            return {
                "status": "sent",
                "port": target,
                "bytes_written": bytes_written,
                "is_hex": is_hex
            }

    @classmethod
    def read_data(
        cls,
        port_name: Optional[str] = None,
        max_bytes: int = 4096,
        timeout: float = 0.5,
        format_type: str = "text",
        clear_buffer: bool = True,
        include_tx: bool = False,
    ) -> Dict[str, Any]:
        """从串口接收缓存或总线读取数据。未指定 port_name 且只打开单个串口时自动免选。"""
        bridge_resp = DesktopBridgeClient.call_bridge(
            "read_serial_data",
            port_name=port_name,
            max_bytes=max_bytes,
            timeout=timeout,
            format=format_type,
            clear_buffer=clear_buffer,
            include_tx=include_tx,
        )
        raise_bridge_error(bridge_resp, f"serial:{port_name or 'active'}")
        if bridge_resp and (bridge_resp.get("success") or bridge_resp.get("status") == "ok"):
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            text_val = res.get("text", "")
            hex_val = res.get("hex", "")
            if "data" in res and not text_val and not hex_val:
                if format_type.lower() == "hex":
                    hex_val = str(res.get("data", ""))
                else:
                    text_val = str(res.get("data", ""))
            data_val = hex_val if format_type == "hex" else text_val
            out = {
                "status": "read",
                "port": res.get("port", res.get("port_name", port_name or "active")),
                "format": format_type,
                "bytes_read": res.get("bytes_read", res.get("bytes_count", res.get("bytes_len", len(data_val)))),
                "data": data_val,
                "text": text_val,
                "hex": hex_val,
                "cursor": res.get("cursor"),
                "gap": res.get("gap", False),
                "include_tx": res.get("include_tx", include_tx),
                "control_mode": res.get("control_mode", "shared"),
                "shared_with_vue": True
            }
            if "events" in res:
                out["events"] = res["events"]
            return out

        target = cls._resolve_port_name(port_name)

        # 稍微等待数据到达
        start_wait = time.perf_counter()
        while time.perf_counter() - start_wait < timeout:
            with cls._lock:
                buf = cls._rx_buffers.get(target, bytearray())
                if len(buf) > 0:
                    break
            time.sleep(0.02)

        with cls._lock:
            cls._last_active_port = target
            buf = cls._rx_buffers.get(target, bytearray())
            read_len = min(len(buf), max_bytes)
            raw = bytes(buf[:read_len])
            if clear_buffer:
                del buf[:read_len]

        if format_type.lower() == "hex":
            formatted_data = raw.hex().upper()
        else:
            formatted_data = raw.decode("utf-8", errors="replace")

        return {
            "port": target,
            "bytes_read": len(raw),
            "format": format_type,
            "data": formatted_data,
            "has_more": len(buf) > 0
        }

    @classmethod
    def ui_state(cls) -> Dict[str, Any]:
        response = DesktopBridgeClient.call_bridge("get_ui_state")
        if not response:
            return {"status": "standalone", "owner": "mcp-daemon", "serial_sessions": []}
        raise_bridge_error(response, "desktop-ui")
        result = response.get("result", response)
        return result if isinstance(result, dict) else {"status": "ok", "value": result}

    @classmethod
    def serial_snapshot(cls, port_name: Optional[str] = None, after: int = 0, limit: int = 200) -> Dict[str, Any]:
        response = DesktopBridgeClient.call_bridge(
            "get_serial_snapshot", port_name=port_name, after=after, after_cursor=after, limit=limit
        )
        if not response:
            raise RuntimeError("No desktop UI bridge is available for a shared serial snapshot")
        raise_bridge_error(response, f"serial:{port_name or 'active'}")
        result = response.get("result", response)
        return result if isinstance(result, dict) else {"status": "ok", "value": result}

    @classmethod
    def reset_serial(cls, port_name: Optional[str], sequence: str) -> Dict[str, Any]:
        response = DesktopBridgeClient.call_bridge("reset_serial", port_name=port_name, sequence=sequence)
        if not response:
            raise RuntimeError("Serial reset requires the desktop UI bridge and an explicitly opened session")
        raise_bridge_error(response, f"serial:{port_name or 'active'}")
        result = response.get("result", response)
        return result if isinstance(result, dict) else {"status": "ok", "value": result}

    @classmethod
    def set_serial_lines(
        cls,
        port_name: Optional[str] = None,
        dtr: Optional[bool] = None,
        rts: Optional[bool] = None,
    ) -> Dict[str, Any]:
        """直接设置当前共享或独立串口的 DTR / RTS 流控信号线电平。"""
        if dtr is None and rts is None:
            raise ValueError("At least one of dtr or rts must be specified")
        bridge_resp = DesktopBridgeClient.call_bridge(
            "set_serial_lines", port_name=port_name, dtr=dtr, rts=rts
        )
        if bridge_resp is not None:
            raise_bridge_error(bridge_resp, f"serial:{port_name or 'active'}")
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return {
                "status": res.get("status", "ok"),
                "port": res.get("port", port_name or "active"),
                "dtr": res.get("dtr"),
                "rts": res.get("rts"),
                "shared_with_vue": True,
            }

        with cls._lock:
            target = cls._resolve_port_name(port_name)
            ser = cls._ports[target]
            cls._last_active_port = target
            if dtr is not None:
                ser.dtr = bool(dtr)
            if rts is not None:
                ser.rts = bool(rts)
            return {
                "status": "ok",
                "port": target,
                "dtr": bool(ser.dtr),
                "rts": bool(ser.rts),
                "shared_with_vue": False,
            }

    @classmethod
    def reconfigure_port(
        cls,
        port_name: Optional[str] = None,
        baudrate: Optional[int] = None,
        data_bits: Optional[int] = None,
        stop_bits: Optional[float] = None,
        parity: Optional[str] = None,
    ) -> Dict[str, Any]:
        """在不关闭窗口或重建会话的情况下实时修改已打开串口的波特率/帧格式。"""
        if baudrate is None and data_bits is None and stop_bits is None and parity is None:
            raise ValueError("At least one parameter (baudrate, data_bits, stop_bits, parity) is required")
        bridge_resp = DesktopBridgeClient.call_bridge(
            "reconfigure_serial",
            port_name=port_name,
            baudrate=baudrate,
            data_bits=data_bits,
            stop_bits=stop_bits,
            parity=parity,
        )
        if bridge_resp is not None:
            raise_bridge_error(bridge_resp, f"serial:{port_name or 'active'}")
            res = bridge_resp.get("result") if isinstance(bridge_resp.get("result"), dict) else bridge_resp
            return {**res, "shared_with_vue": True}

        if not ensure_serial():
            raise RuntimeError("pyserial 未安装或不可用")
        with cls._lock:
            target = cls._resolve_port_name(port_name)
            ser = cls._ports[target]
            cls._last_active_port = target
            if baudrate is not None:
                if baudrate < 300 or baudrate > 4_000_000:
                    raise ValueError("baudrate must be in 300..4000000")
                ser.baudrate = int(baudrate)
            if data_bits is not None:
                if data_bits not in (5, 6, 7, 8):
                    raise ValueError("data_bits must be 5..8")
                ser.bytesize = int(data_bits)
            if stop_bits is not None:
                stop_map = {1: serial.STOPBITS_ONE, 1.5: serial.STOPBITS_ONE_POINT_FIVE, 2: serial.STOPBITS_TWO}
                if stop_bits not in stop_map:
                    raise ValueError("stop_bits must be 1, 1.5, or 2")
                ser.stopbits = stop_map[stop_bits]
            if parity is not None:
                p_map = {"N": serial.PARITY_NONE, "E": serial.PARITY_EVEN, "O": serial.PARITY_ODD, "M": serial.PARITY_MARK, "S": serial.PARITY_SPACE}
                sym = str(parity).strip().upper()
                if sym not in p_map:
                    raise ValueError("parity must be N/E/O/M/S")
                ser.parity = p_map[sym]
            return {
                "status": "ok",
                "port": target,
                "baudrate": ser.baudrate,
                "data_bits": ser.bytesize,
                "stop_bits": ser.stopbits,
                "parity": ser.parity,
                "shared_with_vue": False,
            }


# MCP Tools Definitions
MCP_TOOLS = [
    {"name":"acknowledge_flash_recovery","description":"Explicitly acknowledge verified board recovery after an UNKNOWN interrupted flash; never acknowledges an active writer","inputSchema":{"type":"object","properties":{"probe_id":{"type":"string"},"confirmation":{"type":"string","enum":["board_recovery_verified"]}},"required":["probe_id","confirmation"]}},
    {"name":"get_debug_capabilities","description":"Query offline instrumentation capabilities and installed instrument drivers","inputSchema":{"type":"object","properties":{}}},
    {"name":"analyze_power_capture","description":"Offline power JSONL integration; never current-board HIL proof","inputSchema":{"type":"object","properties":{"file_path":{"type":"string"},"start_ns":{"type":"string"},"end_ns":{"type":"string"},"max_gap_ns":{"type":"string"}},"required":["file_path","start_ns","end_ns"]}},
    {"name":"start_debug_analysis","description":"Start an isolated offline analysis task","inputSchema":{"type":"object","properties":{"operation":{"type":"string"},"arguments":{"type":"object"},"timeout_ms":{"type":"integer"}},"required":["operation","arguments"]}},
    {"name":"get_debug_analysis_status","description":"Query offline analysis status","inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"]}},
    {"name":"stop_debug_analysis","description":"Cancel offline analysis without touching hardware","inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"]}},
    {"name":"get_debug_analysis_result","description":"Read completed offline analysis result","inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"]}},
    {"name":"analyze_instrumentation","description":"Analyze a HILI file or decoded events offline; use start_debug_analysis for large files","inputSchema":{"type":"object","properties":{"file_path":{"type":"string"},"mode":{"type":"string","enum":["binary","text"]},"events":{"type":"array"},"budgets":{"type":"object"},"device_id":{"type":"string"},"session_id":{"type":"string"}}}},
    {"name":"analyze_crash_bundle","description":"Validate an offline crash bundle","inputSchema":{"type":"object","properties":{"directory":{"type":"string"},"elf_path":{"type":"string"},"build_id":{"type":"string"}},"required":["directory"]}},
    {"name":"protocol_plugin_analyze","description":"Run a trusted local Python decoder on recorded data; no host device API is passed",
     "inputSchema":{"type":"object","properties":{"plugin_path":{"type":"string"},"payload":{"type":"object"},"timeout_ms":{"type":"integer"}},"required":["plugin_path","payload"]}},
    {"name": "get_hiltest_events", "description": "Read incremental HIL events without consuming other readers",
     "inputSchema": {"type": "object", "properties": {"run_id": {"type": "string"}, "after": {"type": "integer"}, "limit": {"type": "integer"}}, "required": ["run_id"]}},
    {"name": "get_hiltest_report", "description": "Read the final HIL report and artifact directory",
     "inputSchema": {"type": "object", "properties": {"run_id": {"type": "string"}}, "required": ["run_id"]}},
    {"name": "validate_hiltest", "description": "Validate a HIL test document or file without hardware access",
     "inputSchema": {"type": "object", "properties": {"document": {"type": "object"}, "file": {"type": "string"}, "parameters": {"type": "object"}}}},
    {"name": "run_hiltest", "description": "Start a headless HIL test and immediately return its run_id",
     "inputSchema": {"type": "object", "properties": {"document": {"type": "object"}, "file": {"type": "string"}, "parameters": {"type": "object"}}}},
    {"name": "get_hiltest_status", "description": "Read status and report location for a HIL test",
     "inputSchema": {"type": "object", "properties": {"run_id": {"type": "string"}}, "required": ["run_id"]}},
    {"name": "stop_hiltest", "description": "Request cooperative cancellation of a HIL test",
     "inputSchema": {"type": "object", "properties": {"run_id": {"type": "string"}}, "required": ["run_id"]}},
    {
        "name": "list_probes",
        "description": "列出所有连接至宿主机的 DAPLink / CMSIS-DAP / JLink 硬件调试器探针",
        "inputSchema": {"type": "object", "properties": {}}
    },
    {
        "name": "read_core_registers",
        "description": "读取 ARM Cortex-M 核心寄存器与 SCB 故障寄存器 (CFSR/HFSR/BFAR/MMFAR)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_id": {"type": "string", "description": "调试器探针 Unique ID (可选)"},
                "target_override": {"type": "string", "description": "目标芯片型号 (如 stm32f407vg)"}
            }
        }
    },
    {
        "name": "read_memory",
        "description": "读取目标单片机内存地址空间数据 (返回 HEX Dump 与字节数据)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "起始内存地址，例如 0x20000000"},
                "count": {"type": "integer", "description": "读取字节数，最大 4096", "default": 64},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address"]
        }
    },
    {
        "name": "write_memory",
        "description": "写入 32 位值到目标单片机指定内存地址",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "内存地址"},
                "value": {"type": "integer", "description": "32位无符号数值"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "value"]
        }
    },
    {
        "name": "flash_firmware",
        "description": "通过 SWD 协议将本地固件文件 (.bin/.hex/.elf) 烧录至目标芯片 Flash (支持外部 CMSIS-Pack 下载算法)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "本地固件文件的绝对物理路径"},
                "target_override": {"type": "string", "description": "目标单片机芯片型号 (如 gd32f403rc / stm32f103c8)"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "pack_path": {"type": "string", "description": "CMSIS-Pack (.pack) 文件绝对物理路径 (用于加载芯片专有 Flash 下载算法)"},
                "frequency": {"type": "integer", "description": "SWD 烧录工作时钟频率 (Hz，如 10000000)"}
            },
            "required": ["file_path"]
        }
    },
    {
        "name": "reset_target",
        "description": "通过 SWD 硬件/软件复位目标单片机",
        "inputSchema": {
            "type": "object",
            "properties": {
                "halt": {"type": "boolean", "description": "复位后是否保持挂起 (Halt)", "default": False},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            }
        }
    },
    {
        "name": "diagnose_hardfault",
        "description": "自动化全流程分析 Cortex-M 硬件硬故障 (HardFault)，提取崩溃现场、回溯双栈调用链、解析源文件行并输出 AI 诊断建议",
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"},
                "axf_path": {"type": "string", "description": "固件 ELF/AXF 文件绝对路径 (用于反汇编、解析调用栈符号与源码行)"}
            }
        }
    },
    {
        "name": "detect_rtos_kernel",
        "description": "深度探测固件中的嵌入式操作系统 (FreeRTOS, RTX5, ThreadX, uCOS-II, uCOS-III, RT-Thread) 并分析内核控制块符号地址",
        "inputSchema": {
            "type": "object",
            "properties": {
                "elf_path": {"type": "string", "description": "固件 ELF/AXF/OUT 文件的绝对物理路径"}
            },
            "required": ["elf_path"]
        }
    },
    {
        "name": "start_rtt",
        "description": "启动 SEGGER RTT 实时数据传输引擎 (支持 J-Link 及 DAPLink 探针)，建立本地高速双向流通信",
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_id": {"type": "string", "description": "探针 Unique ID (可选)"},
                "target_override": {"type": "string", "description": "目标芯片型号 (如 Cortex-M4)"},
                "probe_type": {"type": "string", "description": "探针驱动类型: 'jlink' 或 'daplink'"},
                "block_address": {"type": "integer", "description": "SEGGER RTT 控制块在 RAM 中的起始物理地址 (可选)"},
                "ram_start": {"type": "integer", "description": "目标芯片 RAM 内存扫描起始地址 (如 0x20000000，可选)"},
                "ram_size": {"type": "integer", "description": "目标芯片 RAM 内存扫描范围大小 (如 0x10000 表示 64KB，可选)"}
            }
        }
    },
    {
        "name": "stop_rtt",
        "description": "停止 SEGGER RTT 传输并释放调试探针句柄与网络端口",
        "inputSchema": {
            "type": "object",
            "properties": {}
        }
    },
    {
        "name": "parse_axf_symbols",
        "description": "解析 Keil MDK .axf 或 GCC .elf 固件，提取 SRAM 全局变量符号 (名称/地址/大小/类型)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": ".axf 或 .elf 绝对物理路径"},
                "filter_keyword": {"type": "string", "description": "变量名过滤关键字 (可选)"},
                "max_results": {"type": "integer", "description": "最大提取符号数", "default": 200}
            },
            "required": ["file_path"]
        }
    },
    {
        "name": "start_jscope_sampling",
        "description": "启动后台 SWD 高速无侵入周期变量采样 (类似 J-Scope)，支持微秒至毫秒级周期 (最高1MHz)，通过本地 TCP 桥接输出波形数据",
        "inputSchema": {
            "type": "object",
            "properties": {
                "variables": {"type": "array", "description": "待监视变量列表"},
                "interval_ms": {"type": "integer", "description": "采样周期毫秒 (如 20)", "default": 20},
                "interval_us": {"type": "integer", "description": "微秒级采样周期 (1 至 1000000 µs，优先于 interval_ms)"},
                "swd_frequency_hz": {"type": "integer", "description": "SWD 接口时钟频率 (Hz，如 10000000 代表 10MHz)", "default": 10000000},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"},
                "probe_type": {"type": "string", "description": "探针类型: 'jlink' 或 'daplink'"}
            },
            "required": ["variables"]
        }
    },
    {
        "name": "stop_jscope_sampling",
        "description": "停止 J-Scope 变量采样",
        "inputSchema": {
            "type": "object",
            "properties": {}
        }
    },
    {
        "name": "write_memory_byte",
        "description": "写入单个字节 (8位数值) 到目标单片机指定内存地址",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "内存物理地址"},
                "value": {"type": "integer", "description": "8位无符号数值 (0-255)"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "value"]
        }
    },
    {
        "name": "dump_memory_to_file",
        "description": "将目标单片机指定内存地址范围 (Flash 或 RAM) 转储导出为本地 .bin 文件",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "起始内存地址，例如 0x08000000 或 0x20000000"},
                "count": {"type": "integer", "description": "导出的总字节数"},
                "file_path": {"type": "string", "description": "输出 .bin 文件的绝对物理路径"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "count", "file_path"]
        }
    },
    {
        "name": "load_file_to_memory",
        "description": "将本地二进制文件 (.bin) 加载写入至单片机指定 RAM 地址",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "目标 RAM 起始物理地址"},
                "file_path": {"type": "string", "description": "本地 .bin 文件物理路径"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "file_path"]
        }
    },
    {
        "name": "analyze_firmware_resources",
        "description": "深度分析嵌入式固件 (.axf/.elf) 的 Flash/ROM 与 SRAM 资源占用情况。根据 GCC、ARMCC、ARMClang 等不同编译器输出规则，提取总 Code/RO/RW/ZI 内存、各模块源文件及函数的资源占用与占比，并支持目标芯片容量评估与优化诊断",
        "inputSchema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "本地 .axf 或 .elf 固件文件的绝对物理路径"},
                "chip_flash_size": {"type": "integer", "description": "目标芯片 Flash 容量 (可选，字节数，如 524288 表示 512KB)"},
                "chip_ram_size": {"type": "integer", "description": "目标芯片 SRAM 容量 (可选，字节数，如 65536 表示 64KB)"},
                "max_symbols_per_module": {"type": "integer", "description": "每个模块返回的最大符号数 (默认 25)", "default": 25}
            },
            "required": ["file_path"]
        }
    },
    {
        "name": "svd_get_devices",
        "description": "获取已加载 CMSIS-Pack 中定义的所有芯片型号 (ING91800, ING91600, ING2000 等) 及其内存基地址与容量",
        "inputSchema": {"type": "object", "properties": {}}
    },
    {
        "name": "svd_get_peripherals",
        "description": "解析并返回指定芯片的 SVD 外设列表 (外设名称、基地址、描述、组名)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "device_name": {"type": "string", "description": "芯片型号，如 ING91800"},
                "custom_svd_path": {"type": "string", "description": "自定义外部 .svd 物理路径 (可选)"}
            },
            "required": ["device_name"]
        }
    },
    {
        "name": "svd_get_registers",
        "description": "获取指定外设的全部寄存器定义，包含偏移、绝对地址、访问权限 (RO/RW/WO)、复位值及 32 位位域 (Fields)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "device_name": {"type": "string", "description": "芯片型号"},
                "peripheral_name": {"type": "string", "description": "外设名称，如 UART0"},
                "custom_svd_path": {"type": "string", "description": "自定义外部 .svd 物理路径 (可选)"}
            },
            "required": ["device_name", "peripheral_name"]
        }
    },
    {
        "name": "svd_read_register",
        "description": "通过 SWD 硬件读取目标单片机指定 SVD 寄存器 32 位值",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "寄存器物理绝对地址"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address"]
        }
    },
    {
        "name": "svd_read_all_registers",
        "description": "批量读取外设的一组寄存器 32 位值",
        "inputSchema": {
            "type": "object",
            "properties": {
                "addresses": {"type": "array", "items": {"type": "integer"}, "description": "寄存器绝对地址列表"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["addresses"]
        }
    },
    {
        "name": "svd_write_register",
        "description": "通过 SWD 硬件向目标单片机指定 SVD 寄存器写入 32 位值",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "寄存器物理绝对地址"},
                "value": {"type": "integer", "description": "32位无符号数值"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "value"]
        }
    },
    {
        "name": "svd_write_field",
        "description": "按位域 (Bitfield) 安全修改硬件寄存器并回写 (Read-Modify-Write)",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": {"type": "integer", "description": "寄存器物理绝对地址"},
                "bit_offset": {"type": "integer", "description": "位域起始偏移 (0-31)"},
                "bit_width": {"type": "integer", "description": "位域宽度 (1-32)"},
                "field_value": {"type": "integer", "description": "欲写入的位域数值"},
                "probe_id": {"type": "string", "description": "探针 ID"},
                "target_override": {"type": "string", "description": "目标芯片型号"}
            },
            "required": ["address", "bit_offset", "bit_width", "field_value"]
        }
    },
    {
        "name": "svd_import_pack",
        "description": "动态导入 CMSIS-Pack (.pack) 文件并解析其内置的芯片、Flash 算法与 SVD 外设定义",
        "inputSchema": {
            "type": "object",
            "properties": {
                "pack_path": {"type": "string", "description": "CMSIS-Pack 文件完整物理路径 (.pack)"}
            },
            "required": ["pack_path"]
        }
    },
    {
        "name": "get_ui_state",
        "description": "读取桌面 UI 当前持有的串口会话、捕获游标和 MCP 可用权限；只读，不抢占资源",
        "inputSchema": {"type": "object", "properties": {}}
    },
    {
        "name": "get_serial_snapshot",
        "description": "读取桌面 UI 串口共享环形日志的增量快照；不会清空 UI 缓冲或改变会话",
        "inputSchema": {"type": "object", "properties": {
            "port_name": {"type": "string"},
            "after": {"type": "integer", "minimum": 0},
            "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 200}
        }}
    },
    {
        "name": "reset_serial",
        "description": "请求串口 RTS/DTR 复位；在桌面协作模式下安全复用桌面已打开会话并同步引脚状态，若 UI 已开启只读保护锁则返回 resource_busy",
        "inputSchema": {"type": "object", "properties": {
            "port_name": {"type": "string"},
            "sequence": {"type": "string", "enum": ["reset", "bootloader"], "default": "reset"}
        }}
    },
    {
        "name": "set_serial_lines",
        "description": "控制共享串口或独立串口的 DTR / RTS 信号线电平，并实时同步回桌面 UI 按钮状态",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port_name": {"type": "string", "description": "目标串口号 (单串口或桌面已连接时可选)"},
                "dtr": {"type": "boolean", "description": "目标 DTR 电平 (true=拉高/置位, false=释放)"},
                "rts": {"type": "boolean", "description": "目标 RTS 电平 (true=拉高/置位, false=释放)"}
            }
        }
    },
    {
        "name": "reconfigure_serial",
        "description": "在不关闭串口、不断开 UI 标签页的情况下实时调整当前串口的波特率、数据位、停止位和校验位",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port_name": {"type": "string", "description": "目标串口号 (单串口或桌面已连接时可选)"},
                "baudrate": {"type": "integer", "description": "新波特率 (300..4000000)"},
                "data_bits": {"type": "integer", "description": "数据位 (5, 6, 7, 8)"},
                "stop_bits": {"type": "number", "description": "停止位 (1, 2)"},
                "parity": {"type": "string", "description": "校验位 ('N', 'E', 'O')"}
            }
        }
    },
    {
        "name": "list_serial_ports",
        "description": "列出系统当前所有可用的物理与虚拟串口设备及其打开状态、协同桥接权限和默认/活跃标识",
        "inputSchema": {"type": "object", "properties": {}}
    },
    {
        "name": "open_serial_port",
        "description": "打开指定串口，或以共享协同/只读观测模式挂载桌面 UI 已打开的串口（支持波特率、数据位、停止位、校验位配置）",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port_name": {"type": "string", "description": "串口端口号（如 COM3 或 /dev/ttyUSB0）"},
                "baudrate": {"type": "integer", "description": "波特率 (默认 115200)", "default": 115200},
                "data_bits": {"type": "integer", "description": "数据位 (5, 6, 7, 8，默认 8)", "default": 8},
                "stop_bits": {"type": "number", "description": "停止位 (1, 1.5, 2，默认 1)", "default": 1},
                "parity": {"type": "string", "description": "校验位 ('N'=None, 'E'=Even, 'O'=Odd, 'M'=Mark, 'S'=Space，默认 'N')", "default": "N"},
                "timeout": {"type": "number", "description": "读取超时秒数 (默认 0.5)", "default": 0.5},
                "access_mode": {"type": "string", "enum": ["observe", "control", "shared"], "default": "observe", "description": "observe 只读共享现有 UI 会话；control/shared 与桌面共享读写及引脚控制（仅当 UI 锁为只读时返回 resource_busy）"}
            },
            "required": ["port_name"]
        }
    },
    {
        "name": "close_serial_port",
        "description": "关闭 MCP 独立打开的串口；若端口由桌面 UI 持有，则仅从 MCP 侧分离而保持 UI 连接不中断",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port_name": {"type": "string", "description": "要关闭或分离的串口端口号（如 COM3，单串口时可选）"}
            }
        }
    },
    {
        "name": "send_serial_data",
        "description": "向串口发送数据（支持文本或 HEX；若桌面 UI 已打开且允许协同控制，则直接通过桌面桥接发送并实时回显到 UI 日志）",
        "inputSchema": {
            "type": "object",
            "properties": {
                "data": {"type": "string", "description": "要发送的文本内容或 HEX 字符串 (如 'AT\\r\\n' 或 'AA BB 01 02')"},
                "port_name": {"type": "string", "description": "目标串口端口号（如 COM3，单串口时可选）"},
                "is_hex": {"type": "boolean", "description": "是否为十六进制 HEX 字节串模式 (默认 false)", "default": False},
                "append_crlf": {"type": "boolean", "description": "是否自动在末尾追加 \\r\\n 换行符 (仅文本模式有效，默认 false)", "default": False}
            },
            "required": ["data"]
        }
    },
    {
        "name": "read_serial_data",
        "description": "从串口共享环形捕获缓冲读取最新数据；支持文本/HEX 格式及可选同步返回 TX 记录与结构化事件",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port_name": {"type": "string", "description": "目标串口端口号（如 COM3，单串口时可选）"},
                "max_bytes": {"type": "integer", "description": "最大读取字节数 (默认 4096)", "default": 4096},
                "timeout": {"type": "number", "description": "等待数据到达超时秒数 (默认 0.5)", "default": 0.5},
                "format": {"type": "string", "description": "数据返回格式: 'text' (UTF-8字符串) 或 'hex' (大写HEX串，默认 'text')", "default": "text"},
                "clear_buffer": {"type": "boolean", "description": "是否推进 MCP 自己的游标；不会清空 UI 原始环形日志 (默认 true)", "default": True},
                "include_tx": {"type": "boolean", "description": "是否在返回数据与事件列表中同时包含 TX 发送记录 (默认 false，仅读 RX)", "default": False}
            }
        }
    },
    {
        "name": "inspect_firmware_file",
        "description": "检测并解析固件文件 (.hex 或 .bin)，返回其地址段范围、分段 (Segments)、有效数据大小等信息",
        "inputSchema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "固件文件绝对路径 (.hex 或 .bin)"},
                "file_type": {"type": "string", "description": "可选类型 ('hex' 或 'bin'，默认自动根据扩展名识别)"},
                "offset": {"type": "integer", "description": "若是 bin 文件的装载基地址 (默认 0)"}
            },
            "required": ["file_path"]
        }
    },
    {
        "name": "merge_hex_files",
        "description": "将多个 Intel HEX 文件合并为一个统一的目标固件文件（支持输出为 .hex 或 .bin），具备重叠冲突检测",
        "inputSchema": {
            "type": "object",
            "properties": {
                "files": {
                    "type": "array",
                    "description": "要合并的 HEX 文件列表，每项含 file_path 及可选的重定位 offset",
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_path": {"type": "string"},
                            "offset": {"type": "string", "description": "地址重定位偏移 (可选，如 '0x00000000')"}
                        },
                        "required": ["file_path"]
                    }
                },
                "output_path": {"type": "string", "description": "合并后保存的目标文件绝对路径"},
                "output_format": {"type": "string", "description": "输出格式: 'hex' 或 'bin' (默认 'hex')", "default": "hex"},
                "overlap_strategy": {"type": "string", "description": "地址冲突处理策略: 'error'(报错中断), 'ignore'(保留先入), 'replace'(覆盖更新)", "default": "error"},
                "pad_byte": {"type": "integer", "description": "输出为 BIN 时空白区域的填充字节 (默认 0xFF)", "default": 255}
            },
            "required": ["files", "output_path"]
        }
    },
    {
        "name": "merge_bin_files",
        "description": "将多个原始 BIN 二进制文件按指定起始偏移地址合并为一个统一的目标固件（支持输出为 .bin 或 .hex）",
        "inputSchema": {
            "type": "object",
            "properties": {
                "files": {
                    "type": "array",
                    "description": "要合并的 BIN 文件列表，每项必须指定起始装载地址 offset 与 file_path",
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_path": {"type": "string"},
                            "offset": {"type": "string", "description": "装载物理基地址 (如 '0x02000000')"}
                        },
                        "required": ["file_path", "offset"]
                    }
                },
                "output_path": {"type": "string", "description": "合并后保存的目标文件绝对路径"},
                "output_format": {"type": "string", "description": "输出格式: 'bin' 或 'hex' (默认 'bin')", "default": "bin"},
                "pad_byte": {"type": "integer", "description": "段间空白填充字节 (默认 0xFF)", "default": 255},
                "overlap_strategy": {"type": "string", "description": "地址重叠策略: 'error', 'ignore', 'replace'", "default": "error"}
            },
            "required": ["files", "output_path"]
        }
    },
    {
        "name": "halt_target",
        "description": "暂停目标 Cortex-M 内核并返回当前 PC/SP/LR",
        "inputSchema": {"type": "object", "properties": {"probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}}
    },
    {
        "name": "resume_target",
        "description": "恢复已暂停的 Cortex-M 内核运行",
        "inputSchema": {"type": "object", "properties": {"probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}}
    },
    {
        "name": "step_target",
        "description": "单步执行目标 Cortex-M 指令 (1..64 步) 并返回新 PC/LR/SP",
        "inputSchema": {"type": "object", "properties": {"count": {"type": "integer", "default": 1}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}}
    },
    {
        "name": "set_breakpoint",
        "description": "在指定代码地址设置硬件断点",
        "inputSchema": {"type": "object", "properties": {"address": {"type": "string"}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}, "required": ["address"]}
    },
    {
        "name": "clear_breakpoint",
        "description": "移除指定地址的硬件断点",
        "inputSchema": {"type": "object", "properties": {"address": {"type": "string"}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}, "required": ["address"]}
    },
    {
        "name": "backtrace",
        "description": "抓取当前调用栈帧 (PC/LR/SP 启发式回溯) 并可选结合 ELF/AXF 解析函数名",
        "inputSchema": {"type": "object", "properties": {"axf_path": {"type": "string"}, "max_depth": {"type": "integer", "default": 16}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}}
    },
    {
        "name": "verify_flash",
        "description": "分块回读目标 Flash 并与本地 .bin/.hex 固件逐字节及 CRC32 校验比对",
        "inputSchema": {"type": "object", "properties": {"file_path": {"type": "string"}, "offset": {"type": "integer"}, "base_address": {"type": "integer"}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}, "required": ["file_path"]}
    },
    {
        "name": "read_jscope_samples",
        "description": "读取 JScope 后台采集环形缓冲区的最新变量采样点及 min/max/mean 统计",
        "inputSchema": {"type": "object", "properties": {"max_samples": {"type": "integer", "default": 200}, "clear": {"type": "boolean", "default": False}}}
    },
    {
        "name": "erase_flash",
        "description": "全片擦除目标 MCU Flash (不可逆破坏性操作)",
        "inputSchema": {"type": "object", "properties": {"probe_id": {"type": "string"}, "target_override": {"type": "string"}, "pack_path": {"type": "string"}, "frequency": {"type": "integer"}}}
    },
    {
        "name": "read_rtt",
        "description": "读取活跃 SEGGER RTT Up 通道环形缓存日志",
        "inputSchema": {"type": "object", "properties": {"max_bytes": {"type": "integer", "default": 8192}, "clear_buffer": {"type": "boolean", "default": True}}}
    },
    {
        "name": "send_rtt",
        "description": "向活跃 SEGGER RTT Down 通道写入命令或数据",
        "inputSchema": {"type": "object", "properties": {"data": {"type": "string"}}, "required": ["data"]}
    },
    {
        "name": "parse_firmware_functions",
        "description": "从 ELF/AXF 固件中解析所有函数符号、起始地址与代码大小",
        "inputSchema": {"type": "object", "properties": {"file_path": {"type": "string"}}, "required": ["file_path"]}
    },
    {
        "name": "capture_lcd_framebuffer",
        "description": "通过 SWD 抓取目标 SRAM 显存帧缓冲 (RGB565/MONO/RGB888)",
        "inputSchema": {"type": "object", "properties": {"address": {"type": "string"}, "width": {"type": "integer"}, "height": {"type": "integer"}, "pixel_format": {"type": "string"}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}}, "required": ["address", "width", "height"]}
    },
    {
        "name": "sample_pc_trace",
        "description": "对运行中目标 MCU 的 PC 指针进行统计采样并映射函数热点分布",
        "inputSchema": {"type": "object", "properties": {"sample_count": {"type": "integer", "default": 200}, "duration_ms": {"type": "integer", "default": 1000}, "probe_id": {"type": "string"}, "target_override": {"type": "string"}}}
    }
]

MCP_SERVER_NAME = "embedded-hil-debugger"
MCP_SERVER_VERSION = os.environ.get("MCP_SERVER_VERSION", "1.6.0")
MCP_DEFAULT_PROTOCOL_VERSION = "2024-11-05"

# 兼容旧调用方式：直接以工具名作为 JSON-RPC method
DIRECT_TOOL_METHODS = [
    "get_ui_state",
    "get_serial_snapshot",
    "reset_serial",
    "set_serial_lines",
    "reconfigure_serial",
    "get_debug_capabilities", "analyze_power_capture", "start_debug_analysis", "get_debug_analysis_status", "stop_debug_analysis", "get_debug_analysis_result",
    "analyze_instrumentation",
    "analyze_crash_bundle",
    "begin_probe_scope",
    "capture_hil_evidence",
    "native_svd_assert",
    "read_framebuffer_raw",
    "resolve_symbol",
    "acknowledge_flash_recovery",
    "protocol_plugin_analyze",
    "get_hiltest_events",
    "get_hiltest_report",
    "validate_hiltest",
    "run_hiltest",
    "get_hiltest_status",
    "stop_hiltest",
    "read_memory_image",
    "list_probes",
    "read_core_registers",
    "read_memory",
    "write_memory",
    "write_memory_byte",
    "write_memory_16",
    "write_memory_64",
    "release_probe_pool",
    "dump_memory_to_file",
    "load_file_to_memory",
    "flash_firmware",
    "erase_flash",
    "reset_target",
    "diagnose_hardfault",
    "start_rtt",
    "read_rtt",
    "send_rtt",
    "stop_rtt",
    "hil_probe",
    "hil_diagnose",
    "hil_serial",
    "hil_flash",
    "hil_svd",
    "hil_test",
    "hil_analyze",
    "hil_stream",
    "parse_axf_symbols",
    "start_jscope_sampling",
    "stop_jscope_sampling",
    "analyze_firmware_resources",
    "svd_get_devices",
    "svd_get_peripherals",
    "svd_get_registers",
    "svd_read_register",
    "svd_read_all_registers",
    "svd_write_register",
    "svd_write_field",
    "svd_import_pack",
    "list_serial_ports",
    "open_serial_port",
    "close_serial_port",
    "send_serial_data",
    "read_serial_data",
    "inspect_firmware_file",
    "merge_hex_files",
    "merge_bin_files",
    "detect_rtos_kernel",
    "capture_lcd_framebuffer",
    "parse_firmware_functions",
    "detect_lcd_framebuffer_symbol",
    "sample_pc_trace",
    "halt_target",
    "resume_target",
    "step_target",
    "set_breakpoint",
    "clear_breakpoint",
    "backtrace",
    "verify_flash",
    "read_jscope_samples",
]


def wrap_tool_result(payload: Any, tool_name: str = "tool", max_chars: Optional[int] = None) -> Dict[str, Any]:
    """把工具原始返回值包装成紧凑 MCP CallToolResult，并施加 Token 预算防爆仓保护。"""
    from mcp_ai_tools import DEFAULT_MAX_CHARS, apply_token_budget
    text = payload if isinstance(payload, str) else json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
    budget = DEFAULT_MAX_CHARS if max_chars is None else int(max_chars)
    text = apply_token_budget(text, tool_name, budget)
    return {"content": [{"type": "text", "text": text}], "isError": False}


def wrap_tool_error(error: Any, tool_name: str = "tool") -> Dict[str, Any]:
    """工具级失败按 MCP 约定用 isError 上报，并自动附带面向 AI 的自愈修复建议 (hint)。"""
    if isinstance(error, ResourceBusyError):
        text = json.dumps(error.payload, ensure_ascii=False, separators=(",", ":"))
        return {"content": [{"type": "text", "text": text}], "isError": True}
    from mcp_ai_tools import build_actionable_error
    return build_actionable_error(error, tool_name)


_HIL_RUNNER = None
_NATIVE_PROBE_LEASES = []
_HIL_RUNNER_LOCK = threading.Lock()


def get_hil_runner() -> "HilRunner":
    global _HIL_RUNNER
    if not ensure_hil_runner():
        raise RuntimeError('HIL runner is unavailable in this daemon build')
    with _HIL_RUNNER_LOCK:
        if _HIL_RUNNER is None:
            report_root = os.environ.get('HIL_REPORT_DIR') or str(Path(os.environ.get('LOCALAPPDATA', str(Path.home()))) / 'AI-HIL-Debugger' / 'reports')
            _HIL_RUNNER = HilRunner({'pyocd': PyOCDController, 'serial': SerialController}, report_root)
        return _HIL_RUNNER


def hil_run(arguments: Dict[str, Any]) -> Dict[str, Any]:
    document = arguments.get('document')
    file = arguments.get('file')
    if not document and not file:
        raise ValueError('run_hiltest requires document or file')
    return get_hil_runner().start(document=document, file=file, parameters=arguments.get('parameters'))


def dispatch_tool(name: str, arguments: Dict[str, Any]) -> Any:
    """Dispatch tool call to corresponding handler."""
    from mcp_ai_tools import COMPACT_TOOL_NAMES, dispatch_compact_tool
    if name in COMPACT_TOOL_NAMES:
        return dispatch_compact_tool(
            name, arguments, dispatch_tool, _PersistentProbePool, PyOCDController, SerialController
        )
    if name=='acknowledge_flash_recovery':
        from flash_control import acknowledge_recovery
        return acknowledge_recovery(arguments['probe_id'],arguments.get('confirmation'))
    if name == "release_probe_pool":
        return PyOCDController.release_probe_pool()
    if name in (
        'write_memory', 'write_memory_byte', 'write_memory_16', 'write_memory_64', 'load_file_to_memory', 'flash_firmware',
        'erase_flash', 'reset_target', 'halt_target', 'resume_target', 'step_target',
        'set_breakpoint', 'clear_breakpoint', 'svd_write_register', 'svd_write_field'
    ):
        from flash_control import require_recovered
        selected = arguments.get('probe_id') or _PersistentProbePool.active_probe_id()
        if not selected:
            probes = PyOCDController.list_probes()
            if len(probes) == 1:
                selected = probes[0]['unique_id']
        if selected:
            require_recovered(selected)
    hardware_methods = {
        'read_core_registers', 'read_memory', 'write_memory', 'write_memory_byte',
        'write_memory_16', 'write_memory_64',
        'dump_memory_to_file', 'load_file_to_memory', 'flash_firmware', 'verify_flash',
        'erase_flash', 'reset_target', 'halt_target', 'resume_target', 'step_target',
        'set_breakpoint', 'clear_breakpoint', 'backtrace', 'diagnose_hardfault',
        'capture_lcd_framebuffer', 'read_framebuffer_raw', 'native_svd_assert',
        'capture_hil_evidence', 'sample_pc_trace',
        'svd_read_register', 'svd_read_all_registers', 'svd_write_register', 'svd_write_field',
        'start_rtt', 'start_jscope_sampling',
    }
    if name in hardware_methods:
        for controller in (RTTController, JScopeController):
            if controller._running or (controller._thread and controller._thread.is_alive()):
                raise RuntimeError('Debug probe is occupied by RTT/JScope; stop the active stream before another SWD operation')
    if name in ('get_debug_capabilities','analyze_instrumentation','analyze_crash_bundle','analyze_power_capture','start_debug_analysis','get_debug_analysis_status','stop_debug_analysis','get_debug_analysis_result'):
        from debug_service import dispatch
        return dispatch(name,arguments)
    if name == 'begin_probe_scope':
        if os.environ.get('HIL_NATIVE_WORKER') != '1':
            raise RuntimeError('Probe scope is internal to the native runner')
        available = {p['unique_id'] for p in PyOCDController.list_probes()}
        requested = arguments.get('probe_ids', [])
        if any(p not in available for p in requested):
            raise ValueError('Probe scope requires complete connected probe IDs')
        inherited_os_lock = bool(arguments.get('inherited_os_lock', False))
        leases = []
        try:
            for probe in requested:
                leases.append(
                    ProbeLease(
                        probe,
                        allow_nested=True,
                        cross_thread=True,
                        inherited_os_lock=inherited_os_lock,
                    )
                )
        except Exception:
            for lease in leases: lease.close()
            raise
        _NATIVE_PROBE_LEASES.extend(leases)
        return {'acquired': requested}
    if name == 'resolve_symbol':
        from elftools.elf.elffile import ELFFile
        with open(arguments['axf_path'], 'rb') as source:
            table = ELFFile(source).get_section_by_name('.symtab')
            raw_matches = table.get_symbol_by_name(arguments['symbol']) if table else []
            matches = [m for m in (raw_matches or []) if m['st_shndx'] != 'SHN_UNDEF']
            if len(matches) != 1:
                raise ValueError('Symbol must resolve uniquely (excluding undefined symbols)')
            return {'address': int(matches[0]['st_value']), 'size': int(matches[0]['st_size'])}
    if name == 'read_framebuffer_raw':
        p = arguments
        width, height = int(p['width']), int(p['height'])
        if not 1 <= width <= 4096 or not 1 <= height <= 4096: raise ValueError('Invalid framebuffer dimensions')
        fmt = p.get('pixel_format', 'rgb565')
        if fmt not in ('rgb565', 'rgb888', 'argb8888', 'mono', '1bit'): raise ValueError('Unsupported pixel format')
        count = (width*height+7)//8 if fmt in ('mono', '1bit') else width*height*{'rgb565':2,'rgb888':3,'argb8888':4}[fmt]
        if count > 16*1024*1024: raise ValueError('Framebuffer exceeds 16 MiB')
        address = int(str(p['address']), 0) if isinstance(p['address'], str) else p['address']
        if address < 0 or address + count > 2**32: raise ValueError('Framebuffer address overflow')
        def _do_fb(target):
            data = bytearray()
            for offset in range(0, count, 4096):
                size = min(4096, count - offset)
                cur_addr = address + offset
                if (cur_addr % 4 == 0) and (size % 4 == 0):
                    words = target.read_memory_block32(cur_addr, size // 4)
                    chunk = struct.pack(f"<{len(words)}I", *words)
                else:
                    chunk = bytes(target.read_memory_block8(cur_addr, size))
                if len(chunk) != size:
                    raise RuntimeError('Incomplete framebuffer read')
                data.extend(chunk)
            return data

        data = _PersistentProbePool.execute_with_session(
            p.get('probe_id'), p.get('target_override'), p.get('frequency'), None, _do_fb
        )
        return {**p, 'data': data.hex(), 'pixel_format': fmt}
    if name == 'native_svd_assert':
        from svd_manager import SvdManager
        p = arguments
        regs = SvdManager.get_registers(p['target_device'], p['peripheral'])
        reg = next((r for r in regs if r['name'] == p['register']), None)
        if not reg: raise ValueError('SVD register missing')
        address = int(reg['address'], 0)
        value = SvdManager.read_register(address, p['probe_id'], p['target_device'])['value_uint']
        if p.get('field_name'):
            field = next((f for f in reg['fields'] if f['name'] == p['field_name']), None)
            if field is None: raise ValueError('SVD field missing')
            value = (value >> field['bit_offset']) & ((1 << field['bit_width']) - 1)
        from hil.worker import compare
        compare(value, p['expected_reg_val'], p.get('operator', '=='))
        return {'actual': value}
    if name == 'capture_hil_evidence':
        p = arguments
        with PyOCDController._create_session(p['probe_id'], p.get('target_device'), frequency=p.get('frequency'), pack=p.get('pack_path')) as session:
            target = session.board.target
            target.halt()
            result = {'core': {}, 'fault': {}, 'errors': []}
            for reg in ('pc', 'lr', 'sp', 'xpsr', 'msp', 'psp'):
                try: result['core'][reg] = target.read_core_register(reg)
                except Exception as exc: result['errors'].append(str(exc))
            for reg, address in [('CFSR', 0xE000ED28), ('HFSR', 0xE000ED2C), ('MMFAR', 0xE000ED34), ('BFAR', 0xE000ED38)]:
                try: result['fault'][reg] = target.read32(address)
                except Exception as exc: result['errors'].append(str(exc))
            settings = p.get('evidence', {})
            if 'memory_addr' in settings:
                count = int(settings.get('count', 256))
                if not 1 <= count <= 4096: raise ValueError('Evidence count out of range')
                raw = target.read_memory_block8(settings['memory_addr'], count)
                if len(raw) != count: raise RuntimeError('Incomplete evidence memory read')
                result['memory'] = {'address': settings['memory_addr'], 'bytes': list(raw)}
            return result
    if name == 'protocol_plugin_analyze':
        from hil.plugins import analyze
        return analyze(arguments['plugin_path'], arguments['payload'], arguments.get('timeout_ms', 2000))
    if name == 'run_hiltest':
        return hil_run(arguments)
    if name == 'get_hiltest_status':
        return get_hil_runner().get(arguments['run_id'])
    if name == 'stop_hiltest':
        return get_hil_runner().stop(arguments['run_id'])
    if name == 'get_hiltest_events':
        return get_hil_runner().events(arguments['run_id'], arguments.get('after', 0), arguments.get('limit', 200))
    if name == 'get_hiltest_report':
        return get_hil_runner().report(arguments['run_id'])
    if name == 'validate_hiltest':
        from hil.config import load_plan
        plan = load_plan(arguments.get('document'), arguments.get('file'), arguments.get('parameters'))
        return {'valid': True, 'plan': plan}
    probe_id = arguments.get("probe_id")
    target_override = arguments.get("target_override")

    if name == 'read_memory_image':
        address = int(str(arguments['address']), 0)
        count = int(arguments['count'])
        if not 0 < count <= 1024 * 1024 or address < 0 or address + count > 2**32:
            raise ValueError('Invalid memory image range')
        path = arguments['file_path']
        if str(path).lower().endswith(('.hex', '.ihex')):
            if not ensure_intelhex():
                raise RuntimeError('Python intelhex 模块未就绪，无法读取 HEX 文件')
            image = IntelHex(path)
            if not any(start < address + count and end > address for start, end in image.segments()):
                raise ValueError('HEX file has no data in the selected address range')
            return list(image.tobinarray(start=address, size=count))
        if not str(path).lower().endswith('.bin'):
            raise ValueError('Memory image must be a BIN or Intel HEX file')
        with open(path, 'rb') as image:
            image.seek(0, os.SEEK_END)
            file_len = image.tell()
            if address >= file_len:
                raise ValueError(f'BIN file offset 0x{address:X} exceeds file length {file_len}')
            image.seek(address)
            return list(image.read(count))
    if name == "list_probes":
        return PyOCDController.list_probes()
    elif name == "read_core_registers":
        return PyOCDController.read_core_registers(
            probe_id,
            target_override,
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "read_memory":
        address = arguments["address"]
        if isinstance(address, str):
            address = int(address.strip(), 0)
        count = int(arguments.get("count", 64))
        compact = bool(arguments.get("compact", False))
        return PyOCDController.read_memory(
            address,
            count,
            probe_id,
            target_override,
            frequency=arguments.get('frequency'),
            pack_path=arguments.get('pack_path'),
            compact=compact,
        )
    elif name == "write_memory":
        address = arguments["address"]
        if isinstance(address, str):
            address = int(address.strip(), 0)
        value = arguments["value"]
        if isinstance(value, str):
            value = int(value.strip(), 0)
        return PyOCDController.write_memory(
            address,
            value,
            probe_id,
            target_override,
            frequency=arguments.get('frequency'),
            pack_path=arguments.get('pack_path'),
        )
    elif name == "write_memory_byte":
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        value = parse_int_flexible(arguments["value"])
        return PyOCDController.write_memory_byte(
            address,
            value,
            probe_id,
            target_override,
            frequency=arguments.get('frequency'),
            pack_path=arguments.get('pack_path'),
        )
    elif name == "write_memory_16":
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        value = parse_int_flexible(arguments["value"])
        return PyOCDController.write_memory_16(
            address,
            value,
            probe_id,
            target_override,
            frequency=arguments.get('frequency'),
            pack_path=arguments.get('pack_path'),
        )
    elif name == "write_memory_64":
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        value = parse_int_flexible(arguments["value"])
        return PyOCDController.write_memory_64(
            address,
            value,
            probe_id,
            target_override,
            frequency=arguments.get('frequency'),
            pack_path=arguments.get('pack_path'),
        )
    elif name == "dump_memory_to_file":
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        count = int(arguments["count"])
        file_path = arguments["file_path"]
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = parse_int_flexible(freq)
        return PyOCDController.dump_memory_to_file(
            address,
            count,
            file_path,
            probe_id,
            target_override,
            frequency=freq,
            pack_path=arguments.get("pack_path"),
        )
    elif name == "load_file_to_memory":
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        file_path = arguments["file_path"]
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = parse_int_flexible(freq)
        return PyOCDController.load_file_to_memory(
            address,
            file_path,
            probe_id,
            target_override,
            frequency=freq,
            pack_path=arguments.get("pack_path"),
        )
    elif name == "flash_firmware":
        from mcp_ai_tools import parse_int_flexible
        file_path = arguments.get("file_path") or arguments.get("path")
        if not file_path:
            raise KeyError("file_path")
        pack_path = arguments.get("pack_path")
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = parse_int_flexible(freq)
        base_addr = arguments.get("offset")
        if base_addr is None:
            base_addr = arguments.get("base_address")
        if isinstance(base_addr, str) and base_addr.strip():
            base_addr = parse_int_flexible(base_addr)
        elif isinstance(base_addr, int):
            base_addr = int(base_addr)
        else:
            base_addr = None
        return PyOCDController.flash_firmware(
            file_path,
            target_override,
            probe_id,
            pack_path=pack_path,
            frequency=freq,
            after_flash=arguments.get('after_flash', 'reset'),
            control=arguments.get('control'),
            base_address=base_addr,
        )
    elif name == "erase_flash":
        from mcp_ai_tools import parse_int_flexible
        pack_path = arguments.get("pack_path")
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = parse_int_flexible(freq)
        return PyOCDController.erase_flash(target_override, probe_id, pack_path=pack_path, frequency=freq)
    elif name == "reset_target":
        halt = bool(arguments.get("halt", False))
        return PyOCDController.reset_target(halt, probe_id, target_override, frequency=arguments.get('frequency'), pack_path=arguments.get('pack_path'))
    elif name == "diagnose_hardfault":
        axf_path = arguments.get("axf_path")
        return PyOCDController.diagnose_hardfault(
            probe_id,
            target_override,
            axf_path,
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "detect_rtos_kernel":
        elf_path = arguments["elf_path"]
        return PyOCDController.detect_rtos_kernel(elf_path)
    elif name == "capture_lcd_framebuffer":
        address = arguments["address"]
        if isinstance(address, str):
            address = int(address, 16 if address.startswith("0x") else 10)
        width = int(arguments.get("width", 320))
        height = int(arguments.get("height", 240))
        pixel_format = arguments.get("pixel_format", "rgb565")
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = int(freq, 16 if freq.startswith("0x") else 10)
        return PyOCDController.capture_lcd_framebuffer(address, width, height, pixel_format, probe_id, target_override, frequency=freq)
    elif name == "parse_firmware_functions":
        file_path = arguments["file_path"]
        kw = arguments.get("filter_keyword")
        max_r = int(arguments.get("max_results", 500))
        return AxfSymbolParser.parse_functions(file_path, kw, max_r)
    elif name == "detect_lcd_framebuffer_symbol":
        file_path = arguments["file_path"]
        return AxfSymbolParser.detect_lcd_framebuffer_symbol(file_path)
    elif name == "sample_pc_trace":
        count = int(arguments.get("count") or arguments.get("sample_count") or 500)
        trace_caller = bool(arguments.get("trace_caller", False))
        freq = arguments.get("frequency")
        if isinstance(freq, str):
            freq = int(freq, 16 if freq.startswith("0x") else 10)
        return PyOCDController.sample_pc_trace(count, trace_caller, probe_id, target_override, frequency=freq)
    elif name == "start_rtt":
        probe_type = arguments.get("probe_type")
        block_addr = arguments.get("block_address")
        if isinstance(block_addr, str):
            block_addr = int(block_addr, 16 if block_addr.startswith("0x") else 10)
        ram_start = arguments.get("ram_start")
        if isinstance(ram_start, str):
            ram_start = int(ram_start, 16 if ram_start.startswith("0x") else 10)
        ram_size = arguments.get("ram_size")
        if isinstance(ram_size, str):
            ram_size = int(ram_size, 16 if ram_size.startswith("0x") else 10)
        probes = [p for p in PyOCDController.list_probes() if (not probe_id or p['unique_id'] == probe_id) and (not probe_type or p['probe_type'] == probe_type)]
        if len(probes) != 1:
            raise ValueError('Select exactly one debug probe for RTT')
        probe_id = probes[0]['unique_id']
        try:
            return RTTController.start_rtt(probe_id, target_override, block_addr, probe_type, ram_start=ram_start, ram_size=ram_size)
        except Exception:
            RTTController.stop_rtt()
            raise
    elif name == "stop_rtt":
        return RTTController.stop_rtt()
    elif name == "read_rtt":
        return RTTController.read_rtt(
            max_bytes=int(arguments.get("max_bytes", 4096)),
            clear_buffer=bool(arguments.get("clear_buffer", True)),
        )
    elif name == "send_rtt":
        return RTTController.send_rtt(str(arguments.get("data", "")))
    elif name == "parse_axf_symbols":
        file_path = arguments["file_path"]
        kw = arguments.get("filter_keyword")
        max_r = int(arguments.get("max_results", 200))
        return AxfSymbolParser.parse_symbols(file_path, kw, max_r)
    elif name == "start_jscope_sampling":
        variables = arguments["variables"]
        interval = int(arguments.get("interval_ms", 20))
        interval_us = arguments.get("interval_us")
        if interval_us is not None:
            interval_us = int(interval_us)
        swd_freq = arguments.get("swd_frequency_hz")
        if swd_freq is not None:
            swd_freq = int(swd_freq)
        probe_type = arguments.get("probe_type")
        probes = [p for p in PyOCDController.list_probes() if (not probe_id or p['unique_id'] == probe_id) and (not probe_type or p['probe_type'] == probe_type)]
        if len(probes) != 1:
            raise ValueError('Select exactly one debug probe for JScope')
        probe_id = probes[0]['unique_id']
        try:
            return JScopeController.start_sampling(variables, interval, probe_id, target_override, probe_type,
                                                  interval_us=interval_us, swd_frequency_hz=swd_freq)
        except Exception:
            JScopeController.stop_sampling()
            raise
    elif name == "stop_jscope_sampling":
        return JScopeController.stop_sampling()
    elif name == "analyze_firmware_resources":
        file_path = arguments["file_path"]
        chip_flash = arguments.get("chip_flash_size")
        if isinstance(chip_flash, str):
            chip_flash = int(chip_flash, 16 if chip_flash.startswith("0x") else 10)
        chip_ram = arguments.get("chip_ram_size")
        if isinstance(chip_ram, str):
            chip_ram = int(chip_ram, 16 if chip_ram.startswith("0x") else 10)
        max_syms = int(arguments.get("max_symbols_per_module", 25))
        return FirmwareResourceAnalyzer.analyze(file_path, chip_flash, chip_ram, max_syms)
    elif name == "svd_get_devices":
        from svd_manager import SvdManager
        return SvdManager.list_devices()
    elif name == "svd_get_peripherals":
        from svd_manager import SvdManager
        device_name = arguments["device_name"]
        custom_svd = arguments.get("custom_svd_path")
        return SvdManager.get_peripherals(device_name, custom_svd)
    elif name == "svd_get_registers":
        from svd_manager import SvdManager
        device_name = arguments["device_name"]
        peripheral_name = arguments["peripheral_name"]
        custom_svd = arguments.get("custom_svd_path")
        return SvdManager.get_registers(device_name, peripheral_name, custom_svd)
    elif name == "svd_read_register":
        from svd_manager import SvdManager
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        return SvdManager.read_register(address, probe_id, target_override)
    elif name == "svd_read_all_registers":
        from svd_manager import SvdManager
        from mcp_ai_tools import parse_int_flexible
        addresses = arguments["addresses"]
        int_addrs = [parse_int_flexible(a) for a in addresses]
        return SvdManager.read_all_registers(int_addrs, probe_id, target_override)
    elif name == "svd_write_register":
        from svd_manager import SvdManager
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        value = parse_int_flexible(arguments["value"])
        return SvdManager.write_register(address, value, probe_id, target_override)
    elif name == "svd_write_field":
        from svd_manager import SvdManager
        from mcp_ai_tools import parse_int_flexible
        address = parse_int_flexible(arguments["address"])
        bit_offset = int(arguments["bit_offset"])
        bit_width = int(arguments["bit_width"])
        field_val = parse_int_flexible(arguments["field_value"])
        return SvdManager.write_field(address, bit_offset, bit_width, field_val, probe_id, target_override)
    elif name == "svd_import_pack":
        from svd_manager import SvdManager
        pack_path = arguments["pack_path"]
        return SvdManager.import_pack(pack_path)
    elif name == "get_ui_state":
        return SerialController.ui_state()
    elif name == "get_serial_snapshot":
        return SerialController.serial_snapshot(
            port_name=arguments.get("port_name"),
            after=int(arguments.get("after", 0)),
            limit=int(arguments.get("limit", 200)),
        )
    elif name == "reset_serial":
        sequence = str(arguments.get("sequence", "reset"))
        if sequence not in ("reset", "bootloader"):
            raise ValueError("sequence must be reset or bootloader")
        return SerialController.reset_serial(arguments.get("port_name"), sequence)
    elif name == "set_serial_lines":
        return SerialController.set_serial_lines(
            port_name=arguments.get("port_name"),
            dtr=arguments.get("dtr"),
            rts=arguments.get("rts"),
        )
    elif name == "reconfigure_serial":
        baudrate = arguments.get("baudrate")
        data_bits = arguments.get("data_bits")
        stop_bits = arguments.get("stop_bits")
        parity = arguments.get("parity")
        return SerialController.reconfigure_port(
            port_name=arguments.get("port_name"),
            baudrate=int(baudrate) if baudrate is not None else None,
            data_bits=int(data_bits) if data_bits is not None else None,
            stop_bits=float(stop_bits) if stop_bits is not None else None,
            parity=str(parity) if parity is not None else None,
        )
    elif name == "list_serial_ports":
        return SerialController.list_ports()
    elif name == "open_serial_port":
        port_name = arguments["port_name"]
        baudrate = int(arguments.get("baudrate", 115200))
        data_bits = int(arguments.get("data_bits", 8))
        stop_bits = float(arguments.get("stop_bits", 1))
        parity = str(arguments.get("parity", "N"))
        timeout = float(arguments.get("timeout", 0.5))
        access_mode = str(arguments.get("access_mode", "observe"))
        return SerialController.open_port(
            port_name=port_name,
            baudrate=baudrate,
            data_bits=data_bits,
            stop_bits=stop_bits,
            parity=parity,
            timeout=timeout,
            access_mode=access_mode
        )
    elif name == "close_serial_port":
        port_name = arguments.get("port_name")
        return SerialController.close_port(port_name=port_name)
    elif name == "send_serial_data":
        data = arguments["data"]
        port_name = arguments.get("port_name")
        is_hex = bool(arguments.get("is_hex", False))
        append_crlf = bool(arguments.get("append_crlf", False))
        return SerialController.send_data(
            data=data,
            port_name=port_name,
            is_hex=is_hex,
            append_crlf=append_crlf
        )
    elif name == "read_serial_data":
        port_name = arguments.get("port_name")
        max_bytes = int(arguments.get("max_bytes", 4096))
        timeout = float(arguments.get("timeout", 0.5))
        fmt = str(arguments.get("format", "text"))
        clear_buf = bool(arguments.get("clear_buffer", True))
        include_tx = bool(arguments.get("include_tx", False))
        return SerialController.read_data(
            port_name=port_name,
            max_bytes=max_bytes,
            timeout=timeout,
            format_type=fmt,
            clear_buffer=clear_buf,
            include_tx=include_tx,
        )
    elif name == "inspect_firmware_file":
        file_path = arguments["file_path"]
        file_type = arguments.get("file_type")
        offset = int(arguments.get("offset", 0))
        return FirmwareMerger.inspect_file(file_path, file_type, offset)
    elif name == "merge_hex_files":
        files = arguments["files"]
        output_path = arguments["output_path"]
        output_format = arguments.get("output_format", "hex")
        overlap_strategy = arguments.get("overlap_strategy", "error")
        pad_byte = int(arguments.get("pad_byte", 255))
        return FirmwareMerger.merge_hex_files(
            files=files,
            output_path=output_path,
            output_format=output_format,
            overlap_strategy=overlap_strategy,
            pad_byte=pad_byte
        )
    elif name == "halt_target":
        return PyOCDController.halt_target(
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "resume_target":
        return PyOCDController.resume_target(
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "step_target":
        return PyOCDController.step_target(
            count=int(arguments.get("count", 1)),
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "set_breakpoint":
        from mcp_ai_tools import parse_int_flexible
        addr = parse_int_flexible(arguments["address"])
        return PyOCDController.set_breakpoint(
            address=addr,
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "clear_breakpoint":
        from mcp_ai_tools import parse_int_flexible
        addr = parse_int_flexible(arguments["address"])
        return PyOCDController.clear_breakpoint(
            address=addr,
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "backtrace":
        return PyOCDController.backtrace(
            axf_path=arguments.get("axf_path") or arguments.get("elf_path"),
            max_depth=int(arguments.get("max_depth", 16)),
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            frequency=arguments.get("frequency"),
            pack_path=arguments.get("pack_path"),
        )
    elif name == "verify_flash":
        raw_base = arguments.get("base_address")
        if raw_base is None:
            raw_base = arguments.get("offset")
        base_addr = (int(raw_base, 0) if isinstance(raw_base, str) else int(raw_base)) if raw_base is not None else None
        return PyOCDController.verify_flash(
            file_path=arguments["file_path"],
            base_address=base_addr,
            probe_id=arguments.get("probe_id"),
            target_override=arguments.get("target_override"),
            pack_path=arguments.get("pack_path"),
            frequency=arguments.get("frequency"),
        )
    elif name == "read_jscope_samples":
        return JScopeController.read_samples(
            max_samples=int(arguments.get("max_samples", 200)),
            clear=bool(arguments.get("clear", False)),
        )
    elif name == "merge_bin_files":
        files = arguments["files"]
        output_path = arguments["output_path"]
        output_format = arguments.get("output_format", "bin")
        pad_byte = int(arguments.get("pad_byte", 255))
        overlap_strategy = arguments.get("overlap_strategy", "error")
        return FirmwareMerger.merge_bin_files(
            files=files,
            output_path=output_path,
            output_format=output_format,
            pad_byte=pad_byte,
            overlap_strategy=overlap_strategy
        )
    else:
        raise ValueError(f"Unknown MCP tool: {name}")


def is_process_running(pid: int) -> bool:
    """Check if process with given PID is still active."""
    if pid <= 0:
        return False
    if sys.platform == "win32":
        try:
            import ctypes
            kernel32 = ctypes.windll.kernel32
            SYNCHRONIZE = 0x00100000
            PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, False, pid)
            if not handle:
                return False
            res = kernel32.WaitForSingleObject(handle, 0)
            kernel32.CloseHandle(handle)
            # 258 == WAIT_TIMEOUT (still running); 0 == WAIT_OBJECT_0 (terminated)
            return res == 258
        except Exception:
            return False
    else:
        try:
            os.kill(pid, 0)
            return True
        except (OSError, ProcessLookupError):
            return False


def start_parent_watchdog(parent_pid: int):
    """Monitors parent process; automatically terminates daemon if parent dies."""
    def _watchdog():
        logger.info(f"Parent watchdog started for PID {parent_pid}")
        while True:
            time.sleep(1.0)
            if not is_process_running(parent_pid):
                logger.info(f"Parent process PID {parent_pid} terminated. Exiting daemon immediately.")
                os._exit(0)

    t = threading.Thread(target=_watchdog, daemon=True, name="ParentWatchdogThread")
    t.start()


def main():
    logger.info("Starting HIL Python Daemon (JSON-RPC 2.0 / MCP Server)...")
    trim_process_memory()

    # Parse parent PID from env var or CLI args
    parent_pid = None
    if "AI_HIL_PARENT_PID" in os.environ:
        try:
            parent_pid = int(os.environ["AI_HIL_PARENT_PID"])
        except ValueError:
            pass

    for i, arg in enumerate(sys.argv):
        if arg == "--parent-pid" and i + 1 < len(sys.argv):
            try:
                parent_pid = int(sys.argv[i + 1])
            except ValueError:
                pass

    if parent_pid and parent_pid > 0:
        logger.info(f"Configured parent process monitoring for PID: {parent_pid}")
        start_parent_watchdog(parent_pid)

    from concurrent.futures import ThreadPoolExecutor
    from mcp_ai_tools import COMPACT_MCP_TOOLS, MCP_AI_INSTRUCTIONS

    # Profile selection: default 'compact' (8 routed AI-friendly tools, ~80% fewer tokens);
    # pass --mcp-profile=full or AI_HIL_MCP_PROFILE=full to expose all 54 legacy flat tools.
    mcp_profile = os.environ.get("AI_HIL_MCP_PROFILE", "compact").strip().lower()
    for i, arg in enumerate(sys.argv):
        if arg.startswith("--mcp-profile="):
            mcp_profile = arg.split("=", 1)[1].strip().lower()
        elif arg == "--mcp-profile" and i + 1 < len(sys.argv):
            mcp_profile = sys.argv[i + 1].strip().lower()
    active_mcp_tools = MCP_TOOLS if mcp_profile == "full" else COMPACT_MCP_TOOLS
    logger.info(f"MCP profile='{mcp_profile}' exposing {len(active_mcp_tools)} tools (all 54 legacy names remain callable).")

    stdout_lock = threading.Lock()
    executor = ThreadPoolExecutor(max_workers=4, thread_name_prefix="mcp-rpc")

    def write_response(resp_obj: Dict[str, Any]) -> None:
        line_out = json.dumps(resp_obj, ensure_ascii=False, separators=(",", ":")) + "\n"
        with stdout_lock:
            sys.stdout.write(line_out)
            sys.stdout.flush()

    def handle_tool_async(req_id_val, method_val, params_val):
        try:
            if method_val in ("tools/call", "call_tool"):
                tool_name = params_val.get("name")
                tool_args = params_val.get("arguments") or {}
                max_chars = tool_args.get("max_chars")
                try:
                    res = wrap_tool_result(dispatch_tool(tool_name, tool_args), tool_name=tool_name or "tool", max_chars=max_chars)
                except Exception as tool_error:
                    logger.error(f"Tool '{tool_name}' failed: {tool_error}")
                    res = wrap_tool_error(tool_error, tool_name)
            elif method_val in DIRECT_TOOL_METHODS:
                res = dispatch_tool(method_val, params_val)
            else:
                raise ValueError(f"Method not found: {method_val}")
            write_response({"jsonrpc": "2.0", "result": res, "id": req_id_val})
        except Exception as exc:
            logger.error(f"Error handling method '{method_val}': {exc}\n{traceback.format_exc()}")
            err_code = -32601 if "Method not found" in str(exc) else -32603
            write_response({
                "jsonrpc": "2.0",
                "error": {
                    "code": err_code,
                    "message": str(exc),
                    "data": traceback.format_exc()
                },
                "id": req_id_val
            })

    def _cleanup_all_resources():
        try:
            if RTTController._running:
                RTTController.stop_rtt()
        except Exception:
            pass
        try:
            if JScopeController._running:
                JScopeController.stop_sampling()
        except Exception:
            pass
        try:
            for p_name in list(SerialController._ports.keys()):
                try:
                    SerialController.close_port(p_name)
                except Exception:
                    pass
        except Exception:
            pass
        try:
            _PersistentProbePool.release_all()
        except Exception:
            pass
        try:
            while _NATIVE_PROBE_LEASES:
                lease = _NATIVE_PROBE_LEASES.pop()
                try:
                    lease.close()
                except Exception:
                    pass
        except Exception:
            pass

    while True:
        try:
            line = sys.stdin.readline()
            if not line:
                # EOF: Drain in-flight tasks, release USB probe/RTT/JScope/serial resources cleanly before exit
                logger.info("stdin closed (EOF), draining in-flight tasks and releasing all resources.")
                executor.shutdown(wait=True)
                _cleanup_all_resources()
                os._exit(0)

            line = line.strip()
            if not line:
                continue

            try:
                request = json.loads(line)
            except Exception as e:
                write_response({
                    "jsonrpc": "2.0",
                    "error": {"code": -32700, "message": f"Parse error: {e}"},
                    "id": None
                })
                continue

            req_id = request.get("id")
            method = request.get("method")
            params = request.get("params") or {}

            # MCP 通知（无 id）不需要应答，静默处理
            if req_id is None:
                continue

            # Lightweight protocol methods answer immediately on main thread (never blocked by slow flash/analysis)
            if method in ("shutdown", "exit"):
                executor.shutdown(wait=True)
                _cleanup_all_resources()
                write_response({"jsonrpc": "2.0", "result": "ok", "id": req_id})
                logger.info("Explicit shutdown requested via RPC. Exiting.")
                os._exit(0)
            elif method == "initialize":
                requested = params.get("protocolVersion")
                write_response({
                    "jsonrpc": "2.0",
                    "result": {
                        "protocolVersion": requested or MCP_DEFAULT_PROTOCOL_VERSION,
                        "capabilities": {
                            "tools": {"listChanged": False},
                            "resources": {"subscribe": False, "listChanged": False},
                            "prompts": {"listChanged": False},
                        },
                        "serverInfo": {"name": MCP_SERVER_NAME, "version": MCP_SERVER_VERSION},
                        "instructions": MCP_AI_INSTRUCTIONS,
                    },
                    "id": req_id,
                })
            elif method == "ping":
                write_response({"jsonrpc": "2.0", "result": {}, "id": req_id})
            elif method == "resources/list":
                write_response({
                    "jsonrpc": "2.0",
                    "result": {
                        "resources": [
                            {
                                "uri": "hil://status",
                                "name": "Live Hardware & Session Status",
                                "description": "Active SWD probes, serial ports, RTT/JScope stream state.",
                                "mimeType": "application/json",
                            },
                            {
                                "uri": "hil://capabilities",
                                "name": "HIL Debugger Capabilities",
                                "description": "Supported SWD, serial, flashing, SVD, and analysis capabilities.",
                                "mimeType": "application/json",
                            },
                            {
                                "uri": "hil://ui/state",
                                "name": "Desktop UI & Hardware Bridge State",
                                "description": "Live Desktop UI serial sessions and MCP control_mode (shared/ui_locked).",
                                "mimeType": "application/json",
                            },
                            {
                                "uri": "hil://serial/ports",
                                "name": "Available Serial Ports",
                                "description": "Currently enumerated serial ports.",
                                "mimeType": "application/json",
                            },
                        ]
                    },
                    "id": req_id,
                })
            elif method == "resources/read":
                uri = str(params.get("uri") or "")
                try:
                    if uri == "hil://status":
                        payload = {
                            "server": MCP_SERVER_NAME,
                            "version": MCP_SERVER_VERSION,
                            "probes": PyOCDController.list_probes(),
                            "serial_ports": SerialController.list_ports(),
                            "rtt_running": bool(RTTController._running),
                            "jscope_running": bool(JScopeController._running),
                        }
                    elif uri == "hil://capabilities":
                        payload = dispatch_tool("get_debug_capabilities", {})
                    elif uri == "hil://ui/state":
                        payload = dispatch_tool("get_ui_state", {})
                    elif uri == "hil://serial/ports":
                        payload = {"ports": SerialController.list_ports()}
                    else:
                        write_response({
                            "jsonrpc": "2.0",
                            "error": {"code": -32602, "message": f"Unknown resource URI: {uri}"},
                            "id": req_id,
                        })
                        continue
                    write_response({
                        "jsonrpc": "2.0",
                        "result": {
                            "contents": [{
                                "uri": uri,
                                "mimeType": "application/json",
                                "text": json.dumps(payload, ensure_ascii=False, indent=2),
                            }]
                        },
                        "id": req_id,
                    })
                except Exception as exc:
                    write_response({
                        "jsonrpc": "2.0",
                        "error": {"code": -32603, "message": str(exc)},
                        "id": req_id,
                    })
            elif method == "prompts/list":
                write_response({
                    "jsonrpc": "2.0",
                    "result": {
                        "prompts": [
                            {
                                "name": "triage_hardfault",
                                "description": "Step-by-step Cortex-M HardFault diagnosis using hil_diagnose and ELF symbolization.",
                                "arguments": [
                                    {"name": "axf_path", "description": "Optional path to .axf/.elf firmware", "required": False},
                                    {"name": "port_name", "description": "Optional serial port for recent log tail", "required": False},
                                ],
                            },
                            {
                                "name": "flash_and_verify",
                                "description": "Inspect firmware image, flash target, verify Flash readback, and verify serial boot banner.",
                                "arguments": [
                                    {"name": "file_path", "description": "Path to .bin/.hex/.elf firmware", "required": True},
                                    {"name": "port_name", "description": "Optional serial port to check boot log", "required": False},
                                ],
                            },
                            {
                                "name": "serial_command_test",
                                "description": "Send a command over serial and assert expected response with hil_serial(action='send_and_expect').",
                                "arguments": [
                                    {"name": "port_name", "description": "Serial port name", "required": True},
                                    {"name": "command", "description": "Command string to send", "required": True},
                                    {"name": "expect", "description": "Expected response substring", "required": True},
                                ],
                            },
                        ]
                    },
                    "id": req_id,
                })
            elif method == "prompts/get":
                pname = str(params.get("name") or "")
                pargs = params.get("arguments") or {}
                if pname in ("triage_hardfault", "hardfault-triage"):
                    axf = pargs.get("axf_path") or pargs.get("elf_path") or "<path/to/firmware.axf>"
                    port = pargs.get("port_name") or "<optional COM port>"
                    msg = (
                        f"Diagnose the target MCU crash:\n"
                        f"1. Call `hil_diagnose(axf_path='{axf}', port_name='{port}', allow_halt=true)`.\n"
                        f"2. Inspect CFSR/HFSR/BFAR/MMFAR, stacked PC/LR, and symbolized frames.\n"
                        f"3. If needed, call `hil_probe(action='backtrace', axf_path='{axf}')` or `batch_read_mem` around SP/BFAR."
                    )
                elif pname in ("flash_and_verify", "flash-and-verify"):
                    fp = pargs.get("file_path") or "<firmware.bin>"
                    port = pargs.get("port_name") or "<optional COM port>"
                    msg = (
                        f"Flash and verify `{fp}`:\n"
                        f"1. Call `hil_flash(action='inspect', file_path='{fp}')`.\n"
                        f"2. Call `hil_flash(action='flash_and_verify', file_path='{fp}', after_flash='reset')`.\n"
                        f"3. Verify boot log on `{port}` via `hil_serial(action='send_and_expect')`."
                    )
                elif pname in ("serial_command_test", "uart-bringup-check"):
                    port = pargs.get("port_name") or "COM3"
                    cmd = pargs.get("command") or "AT+VER"
                    exp = pargs.get("expect") or "OK"
                    msg = (
                        f"Run an atomic serial command check on `{port}`:\n"
                        f"Call `hil_serial(action='send_and_expect', port_name='{port}', data='{cmd}', append_crlf=true, expect='{exp}', timeout_ms=2000)`."
                    )
                else:
                    write_response({
                        "jsonrpc": "2.0",
                        "error": {"code": -32602, "message": f"Unknown prompt: {pname}"},
                        "id": req_id,
                    })
                    continue
                write_response({
                    "jsonrpc": "2.0",
                    "result": {
                        "description": f"Workflow prompt for {pname}",
                        "messages": [{"role": "user", "content": {"type": "text", "text": msg}}],
                    },
                    "id": req_id,
                })
            elif method == "tools/list" or method == "list_tools":
                write_response({"jsonrpc": "2.0", "result": {"tools": active_mcp_tools}, "id": req_id})
            else:
                executor.submit(handle_tool_async, req_id, method, params)

        except KeyboardInterrupt:
            break
        except Exception as e:
            logger.error(f"Top-level loop error: {e}")

    _PersistentProbePool.release_all()
    executor.shutdown(wait=False)
    logger.info("HIL Python Daemon terminated.")
    os._exit(0)


if __name__ == "__main__":
    if '--debug-analysis-worker' in sys.argv:
        from debug_service import worker
        worker(sys.argv[sys.argv.index('--debug-analysis-worker')+1])
    elif '--protocol-plugin-worker' in sys.argv:
        from hil.plugins import worker
        sys.exit(worker(sys.argv[sys.argv.index('--protocol-plugin-worker') + 1]))
    elif '--hil-worker' in sys.argv:
        from hil.worker import Worker, watch_supervisor
        folder = Path(sys.argv[sys.argv.index('--hil-worker') + 1]).resolve()
        if '--hil-supervisor' in sys.argv:
            supervisor = int(sys.argv[sys.argv.index('--hil-supervisor') + 1])
            threading.Thread(target=watch_supervisor, args=(folder, supervisor), daemon=True).start()
        plan = json.loads((folder / 'plan.json').read_text(encoding='utf-8'))
        result = Worker(plan, folder, {'pyocd': PyOCDController, 'serial': SerialController}).run()
        sys.exit({'PASS': 0, 'FAIL': 1, 'ERROR': 2, 'CANCELLED': 3}.get(result, 2))
    elif '--mode' in sys.argv and sys.argv.index('--mode') + 1 < len(sys.argv) and sys.argv[sys.argv.index('--mode') + 1] == 'stdio-mcp':
        # Deployment configs for Claude/Codex/Cursor/etc. pass an explicit
        # stdio-mcp mode.  Keep it equivalent to the default no-argument MCP
        # entry instead of routing it through the HIL CLI parser.
        main()
    elif any(flag in sys.argv for flag in ('--mode', '--validate', '--file', '--replay-events', '--help')):
        import argparse
        from hil.config import load_plan
        parser = argparse.ArgumentParser(description='Headless HIL test runner')
        parser.add_argument('--mode', choices=['hiltest'], default='hiltest')
        parser.add_argument('--file', required=True)
        parser.add_argument('--report-dir', default='reports')
        parser.add_argument('--validate', action='store_true')
        parser.add_argument('--replay-events', help='Replay events.jsonl without accessing hardware')
        parser.add_argument('--set', action='append', default=[], metavar='NAME=VALUE')
        args = parser.parse_args()
        try:
            overrides = dict(item.split('=', 1) for item in args.set)
            if args.validate:
                print(json.dumps({'valid': True, 'plan': load_plan(file=args.file, parameters=overrides)}, ensure_ascii=False))
                sys.exit(0)
            if args.replay_events:
                from hil.replay import replay
                import uuid
                report = replay(load_plan(file=args.file, parameters=overrides), args.replay_events,
                    Path(args.report_dir) / ('replay-' + uuid.uuid4().hex[:12]))
                print(json.dumps(report, ensure_ascii=False), flush=True)
                sys.exit(0 if report['state'] == 'PASS' else 1)
            if not ensure_hil_runner():
                raise RuntimeError('HIL runner is unavailable in this daemon build')
            runner = HilRunner(report_root=args.report_dir)
            state = runner.start(file=args.file, parameters=overrides)
            print(json.dumps(state, ensure_ascii=False), flush=True)
            try:
                while not state['done']:
                    time.sleep(.1)
                    state = runner.get(state['run_id'])
            except KeyboardInterrupt:
                runner.stop(state['run_id'])
                while not state['done']:
                    time.sleep(.1)
                    state = runner.get(state['run_id'])
            print(json.dumps(state, ensure_ascii=False), flush=True)
            sys.exit({'PASS': 0, 'FAIL': 1, 'CANCELLED': 3}.get(state['state'], 2))
        except Exception as exc:
            print(json.dumps({'state': 'ERROR', 'error': str(exc)}, ensure_ascii=False), flush=True)
            sys.exit(2)
    else:
        main()
