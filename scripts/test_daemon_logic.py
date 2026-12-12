"""Regression tests against production daemon code. All probe access is mocked."""
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from unittest.mock import ANY, MagicMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src-tauri' / 'daemon'))
import daemon_entry as daemon
from svd_manager import SvdManager
from probe_lease import ProbeLease, LeasedSession


class DaemonLogicTests(unittest.TestCase):
    def test_probe_lease_excludes_other_operations_and_releases_on_error(self):
        lease = ProbeLease('unit-test-probe-20261023')
        try:
            with self.assertRaisesRegex(RuntimeError, 'occupied'):
                ProbeLease('unit-test-probe-20261023')
        finally:
            lease.close()
        session = MagicMock()
        session.open.side_effect = RuntimeError('open failed')
        with self.assertRaisesRegex(RuntimeError, 'open failed'):
            LeasedSession(session, 'unit-test-probe-20261023').open()
        ProbeLease('unit-test-probe-20261023').close()

    def test_frequency_forwarded(self):
        for name in ('read_memory', 'write_memory', 'write_memory_byte'):
            with self.subTest(name=name), patch.object(daemon.PyOCDController, name) as method:
                daemon.dispatch_tool(name, {'address': '0x20000000', 'value': 1, 'count': 4, 'frequency': 1000000})
                self.assertEqual(method.call_args.kwargs['frequency'], 1000000)

    def test_flash_halt_has_no_implicit_reset_or_chip_erase(self):
        session = MagicMock()
        target = session.board.target
        with patch.object(daemon.PyOCDController, '_create_session', return_value=session), patch.object(daemon, 'FileProgrammer') as programmer:
            daemon.PyOCDController.flash_firmware('test.hex', 'chip', 'probe', after_flash='halt')
            programmer.assert_called_once_with(session, progress=ANY, chip_erase='sector', keep_unwritten=True, no_reset=True)
            self.assertTrue(callable(programmer.call_args.kwargs['progress']))
            target.halt.assert_called_once()
            target.reset_and_halt.assert_called_once()
            target.reset.assert_not_called()

    def test_jscope_repeated_start_rejected_before_lock_recursion(self):
        with patch.object(daemon.JScopeController, '_running', True):
            with self.assertRaisesRegex(RuntimeError, 'already active'):
                daemon.JScopeController.start_sampling([{'name': 'x'}])

    def test_background_probe_ownership(self):
        with patch.object(daemon.RTTController, '_running', True), patch.object(daemon.PyOCDController, 'write_memory') as write:
            with self.assertRaisesRegex(RuntimeError, 'occupied'):
                daemon.dispatch_tool('write_memory', {'address': '0x20000000', 'value': 1})
            write.assert_not_called()

    def test_read_never_silently_truncates(self):
        with patch.object(daemon.PyOCDController, '_create_session') as create:
            for count in (0, -1, 4097, 65536):
                with self.assertRaises(ValueError):
                    daemon.PyOCDController.read_memory(0x20000000, count)
            create.assert_not_called()

    def test_halted_target_resumed_on_fault_read_failure(self):
        session = MagicMock()
        target = session.board.target
        target.is_running.return_value = True
        target.read32.side_effect = RuntimeError('bus fault')
        for name in ('read_core_registers', 'diagnose_hardfault'):
            target.reset_mock()
            with patch.object(daemon.PyOCDController, '_create_session', return_value=session):
                with self.assertRaisesRegex(RuntimeError, 'bus fault'):
                    getattr(daemon.PyOCDController, name)()
            target.halt.assert_called_once()
            target.resume.assert_called_once()

    def test_pc_sampling_uses_live_pcsr_not_core_registers(self):
        session = MagicMock()
        target = session.board.target
        target.is_running.return_value = True
        target.read32.return_value = 0x08000010
        with patch.object(daemon.PyOCDController, '_create_session', return_value=session):
            result = daemon.PyOCDController.sample_pc_trace(2)
        self.assertEqual(result['samples_count'], 2)
        target.read_core_register.assert_not_called()
        target.read32.assert_called_with(0xE000101C)

    def test_svd_access_semantics_and_inheritance(self):
        xml = ET.fromstring('''<device><size>8</size><access>read-write</access><peripherals><peripheral>
          <name>UART</name><baseAddress>0x40000000</baseAddress><registers>
          <register><name>DATA</name><addressOffset>0</addressOffset></register>
          <register><name>STATUS</name><addressOffset>4</addressOffset><modifiedWriteValues>oneToClear</modifiedWriteValues></register>
          <register><name>RX</name><addressOffset>8</addressOffset><readAction>clear</readAction></register>
          </registers></peripheral></peripherals></device>''')
        with patch.object(SvdManager, '_get_device_svd_root', return_value=xml):
            registers = SvdManager.get_registers('test-device', 'UART')
        self.assertEqual(registers[0]['size'], 8)
        self.assertEqual(registers[0]['access'], 'read-write')
        with self.assertRaisesRegex(ValueError, 'special write'):
            SvdManager._policy('test-device', 0x40000004, write=True, field=True)
        with self.assertRaisesRegex(ValueError, 'side effects'):
            SvdManager._policy('test-device', 0x40000008)

    @unittest.skipUnless(daemon.ensure_intelhex(), 'intelhex unavailable')
    def test_hex_image_decoded_at_selected_address(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / 'image.hex'
            image = daemon.IntelHex()
            image[0x20000001] = 0x42
            image.write_hex_file(str(path))
            result = daemon.dispatch_tool('read_memory_image', {'file_path': str(path), 'address': '0x20000000', 'count': 4})
            self.assertEqual(result, [255, 0x42, 255, 255])
            with self.assertRaisesRegex(ValueError, 'no data'):
                daemon.dispatch_tool('read_memory_image', {'file_path': str(path), 'address': '0x10000000', 'count': 4})

    def test_svd_w1c_field_not_blocked_by_register_level_hoisting(self):
        xml = ET.fromstring('''
        <device><peripherals><peripheral><name>TIMER</name><baseAddress>0x40001000</baseAddress>
          <registers>
            <register><name>SR</name><addressOffset>0x00</addressOffset><size>32</size><access>read-write</access>
              <fields>
                <field><name>UIF</name><bitOffset>0</bitOffset><bitWidth>1</bitWidth><modifiedWriteValues>oneToClear</modifiedWriteValues></field>
              </fields>
            </register>
          </registers>
        </peripheral></peripherals></device>''')
        SvdManager._register_policies.clear()
        with patch.object(SvdManager, '_get_device_svd_root', return_value=xml):
            regs = SvdManager.get_registers('w1c-dev', 'TIMER')
        self.assertEqual(regs[0]['fields'][0]['modified_write'], 'oneToClear')
        # Direct register write (e.g. writing 1 to clear UIF) must be allowed; only RMW field write is guarded
        SvdManager._policy('w1c-dev', 0x40001000, write=True, field=False)

    def test_jscope_read_samples_computes_stats(self):
        with daemon.JScopeController._ring_lock:
            daemon.JScopeController._sample_ring.clear()
            daemon.JScopeController._sample_ring.append({"ts_ms": 1000, "values": {"rpm": 100, "temp": 25.0}})
            daemon.JScopeController._sample_ring.append({"ts_ms": 1020, "values": {"rpm": 200, "temp": 27.0}})
            daemon.JScopeController._total_samples = 2
        res = daemon.dispatch_tool("hil_stream", {"action": "read_jscope", "max_samples": 10, "clear": True})
        self.assertEqual(res["returned_count"], 2)
        self.assertEqual(res["stats"]["rpm"]["min"], 100.0)
        self.assertEqual(res["stats"]["rpm"]["max"], 200.0)
        self.assertEqual(res["stats"]["rpm"]["mean"], 150.0)
        self.assertEqual(len(daemon.JScopeController._sample_ring), 0)

    def test_verify_flash_compares_bin_crc_and_mismatches(self):
        with tempfile.TemporaryDirectory() as folder:
            bin_path = Path(folder) / "app.bin"
            bin_path.write_bytes(bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]))

            class FakeTarget:
                def read_memory_block32(self, addr, words):
                    return [0x44332211, 0x88776655]

            with patch.object(
                daemon._PersistentProbePool,
                'execute_with_session',
                side_effect=lambda p, t, f, pk, fn: fn(FakeTarget()),
            ):
                ok = daemon.dispatch_tool("hil_flash", {"action": "verify", "file_path": str(bin_path), "offset": 0x08000000})
            self.assertTrue(ok["verified"])
            self.assertEqual(ok["mismatched_bytes"], 0)
            self.assertEqual(ok["file_crc32"], ok["flash_crc32"])

    def test_hil_probe_core_control_and_backtrace(self):
        class FakeTarget:
            def __init__(self):
                self.halted = False
                self.bps = set()
            def is_halted(self):
                return self.halted
            def halt(self):
                self.halted = True
            def resume(self):
                self.halted = False
            def step(self):
                pass
            def set_breakpoint(self, addr):
                self.bps.add(addr)
                return True
            def remove_breakpoint(self, addr):
                self.bps.discard(addr)
            def read_core_register(self, name):
                return {"pc": 0x08000400, "lr": 0x08000201, "sp": 0x20001000}[name]
            def read_memory_block32(self, addr, count):
                return [0x08000105] + [0] * (count - 1)

        fake = FakeTarget()
        with patch.object(
            daemon._PersistentProbePool,
            'execute_with_session',
            side_effect=lambda p, t, f, pk, fn, retryable=True: (
                (_ for _ in ()).throw(AssertionError("expected retryable=False")) if retryable else fn(fake)
            ),
        ):
            r1 = daemon.dispatch_tool("hil_probe", {"action": "halt"})
            self.assertEqual(r1["status"], "halted")
            r2 = daemon.dispatch_tool("hil_probe", {"action": "step", "count": 2})
            self.assertEqual(r2["steps_executed"], 2)
            r3 = daemon.dispatch_tool("hil_probe", {"action": "set_breakpoint", "address": "0x08000400"})
            self.assertEqual(r3["status"], "breakpoint_set")
            r4 = daemon.dispatch_tool("hil_probe", {"action": "backtrace"})
            self.assertGreaterEqual(len(r4["frames"]), 2)
            r5 = daemon.dispatch_tool("hil_probe", {"action": "clear_breakpoint", "address": "0x08000400"})
            self.assertEqual(r5["status"], "breakpoint_cleared")
            r6 = daemon.dispatch_tool("hil_probe", {"action": "resume"})
            self.assertEqual(r6["status"], "running")

    def test_15_round4_stream_status_svd_policy_and_prompts(self):
        # hil_stream(action="status") reports inactive RTT/JScope cleanly
        st = daemon.dispatch_tool("hil_stream", {"action": "status"})
        self.assertFalse(st["rtt_running"])
        self.assertFalse(st["jscope_running"])

        # SvdManager._policy honors raw_base_address on auto-hydration
        from svd_manager import SvdManager
        SvdManager._register_policies.pop(("TEST_DEV", 0x40001000), None)
        SvdManager._register_policies.pop(("test_dev", 0x40001000), None)
        hydrated = []

        def fake_get_registers(dev, periph):
            hydrated.append((dev, periph))
            SvdManager._register_policies[(dev, 0x40001000)] = {
                "name": "CR",
                "size": 32,
                "access": "read-write",
                "read_action": None,
                "modified_write": None,
                "fields": [],
            }
            return []

        with patch.object(
            SvdManager,
            'get_peripherals',
            return_value=[{"name": "UART0", "raw_base_address": 0x40001000}],
        ), patch.object(
            SvdManager,
            'get_registers',
            side_effect=fake_get_registers,
        ):
            pol = SvdManager._policy("TEST_DEV", 0x40001000, write=False)
            self.assertEqual(hydrated, [("TEST_DEV", "UART0")])
            self.assertEqual(pol["name"], "CR")
        SvdManager._register_policies.pop(("TEST_DEV", 0x40001000), None)

        # Compact tool schema includes flash_and_verify & hil_stream(status)
        from mcp_ai_tools import COMPACT_MCP_TOOLS
        by_name = {t["name"]: t for t in COMPACT_MCP_TOOLS}
        self.assertIn("flash_and_verify", by_name["hil_flash"]["inputSchema"]["properties"]["action"]["enum"])
        self.assertIn("status", by_name["hil_stream"]["inputSchema"]["properties"]["action"]["enum"])


if __name__ == '__main__':
    unittest.main(verbosity=2)
