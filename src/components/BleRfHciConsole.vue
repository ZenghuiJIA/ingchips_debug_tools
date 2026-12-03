<script setup lang="ts">
defineOptions({ name: 'BleRfHciConsole' });
import { ref, computed, onMounted, onUnmounted, onActivated, onDeactivated } from 'vue';
import { buildDtmCommand, DTM_TEST_END, H4Decoder } from '../utils/bleProtocol';
import { safeInvoke, isTauri } from '../utils/ipc';
import { notifyWarn } from '../utils/notify';
import { t } from '../utils/i18n';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { SerialRxPayload, PortInfo } from '../types';
import {
  Radio,
  Play,
  Square,
  Download,
  Filter
} from '@lucide/vue';

// --- H4 / HCI Packet Types ---
export interface HciPacket {
  id: number;
  timestamp: string;
  type: 'CMD' | 'EVT' | 'ACL' | 'ISO' | 'RAW';
  typeByte: number;
  opcodeOrEvent: string;
  length: number;
  summary: string;
  rawHex: string;
  rawBytes: number[];
  fields: Array<{ name: string; value: string }>;
}

import { usePersistentState } from '../composables/usePersistentState';
import BaudrateSelect from './common/BaudrateSelect.vue';

// Available Ports & Baud (持久化记忆)
const availablePorts = ref<PortInfo[]>([]);
const selectedPort = usePersistentState<string>('hil_ble_port', '');
const selectedBaud = usePersistentState<number>('hil_ble_baud', 115200);
const isPortOpen = ref<boolean>(false);
const isViewActive = ref<boolean>(true);


// Active Tab: 'dtm' (Direct Test Mode) | 'hci_trace' (Packet Inspector)
const activeSubTab = ref<'dtm' | 'hci_trace'>('dtm');

// --- DTM RF Test State ---
const dtmMode = ref<'tx' | 'rx'>('tx');
const dtmChannel = ref<number>(0); // 0 ~ 39 (2402 ~ 2480 MHz)
const dtmPhy = ref<'1M' | '2M' | 'coded_s8' | 'coded_s2'>('1M');
const dtmPayloadType = ref<'prbs9' | '1010' | '1111' | 'single_carrier'>('prbs9');
const dtmPacketLength = ref<number>(37); // 0 ~ 255
const isDtmRunning = ref<boolean>(false);
const dtmBusy = ref(false);
const dtmResultValid = ref(false);
const h4 = new H4Decoder();
let dtmBuffer: number[] = [];
let pendingDtm: { resolve: (word: number) => void; reject: (err: Error) => void; timer: ReturnType<typeof setTimeout> } | null = null;
let dtmPort = '';
let unlistenDisconnect: UnlistenFn | null = null;

function receiveDtm(data: number[]) {
  if (dtmBuffer.length > 4096) dtmBuffer = [];
  for (let i = 0; i < data.length; i++) {
    dtmBuffer.push(data[i]!);
  }
  let offset = 0;
  while (offset + 1 < dtmBuffer.length) {
    const word = (dtmBuffer[offset]! << 8) | dtmBuffer[offset + 1]!;
    offset += 2;
    if (pendingDtm) {
      clearTimeout(pendingDtm.timer);
      pendingDtm.resolve(word);
      pendingDtm = null;
    }
  }
  if (offset > 0) dtmBuffer = offset >= dtmBuffer.length ? [] : dtmBuffer.slice(offset);
}

function sendDtm(data: number[]): Promise<number> {
  if (pendingDtm) return Promise.reject(new Error(t('ble_err_pending_dtm')));
  dtmBuffer = [];
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      pendingDtm = null;
      reject(new Error(t('ble_err_dtm_timeout')));
    }, 3000);
    pendingDtm = { resolve, reject, timer };
    safeInvoke('send_serial_data', { data, portName: dtmPort }).catch(err => {
      if (pendingDtm?.timer === timer) {
        clearTimeout(timer);
        pendingDtm = null;
        reject(new Error(String(err)));
      }
    });
  });
}
const dtmLogs = ref<Array<{ time: string; text: string; status: 'info' | 'success' | 'error' }>>([]);

// Rx Statistics
const rxPacketsCount = ref<number>(0);
const rxExpectedPackets = ref<number>(100);
const rxPerRate = computed(() => {
  if (!dtmResultValid.value || rxExpectedPackets.value <= 0) return '--';
  const lost = Math.max(0, rxExpectedPackets.value - rxPacketsCount.value);
  return Number(((lost / rxExpectedPackets.value) * 100).toFixed(1));
});

// --- HCI Packet Inspector State ---
const hciPackets = ref<HciPacket[]>([]);
const selectedPacketId = ref<number | null>(null);
const filterType = ref<string>('ALL');
const filterKeyword = ref<string>('');
let nextHciId = 1;
let unlistenRx: UnlistenFn | null = null;

// Channels definition with frequency
const channelsList = Array.from({ length: 40 }, (_, i) => ({
  ch: i,
  freq: 2402 + i * 2,
  isAdv: i === 0 || i === 12 || i === 39
}));

// Filtered HCI Packets
const filteredHciPackets = computed(() => {
  return hciPackets.value.filter(p => {
    if (filterType.value !== 'ALL' && p.type !== filterType.value) return false;
    if (filterKeyword.value.trim()) {
      const q = filterKeyword.value.trim().toLowerCase();
      return p.opcodeOrEvent.toLowerCase().includes(q) || p.summary.toLowerCase().includes(q) || p.rawHex.toLowerCase().includes(q);
    }
    return true;
  });
});

const selectedPacket = computed(() => {
  return hciPackets.value.find(p => p.id === selectedPacketId.value) || null;
});

function addDtmLog(text: string, status: 'info' | 'success' | 'error' = 'info') {
  const time = new Date().toTimeString().split(' ')[0];
  dtmLogs.value.unshift({ time, text, status });
  if (dtmLogs.value.length > 100) dtmLogs.value.pop();
}

async function loadPorts() {
  try {
    const list: PortInfo[] = await safeInvoke('list_serial_ports');
    availablePorts.value = list;
    if (list.length > 0 && !selectedPort.value) {
      selectedPort.value = list[0].port_name;
    }
  } catch (e) {
    console.warn('Failed to load ports in BLE console:', e);
  }
}

async function ensurePortOpen() {
  if (!selectedPort.value) throw new Error(t('ble_err_select_port'));
  await safeInvoke('open_serial_port', { portName: selectedPort.value, baudRate: Number(selectedBaud.value) });
  isPortOpen.value = true;
}

async function togglePortConnection() {
  if (dtmBusy.value || isDtmRunning.value) {
    addDtmLog(t('ble_err_stop_dtm_first'), 'error');
    return;
  }
  if (!selectedPort.value) return;
  if (isPortOpen.value) {
    try {
      await safeInvoke('close_serial_port', { portName: selectedPort.value });
      isPortOpen.value = false;
      addDtmLog(t('ble_log_port_closed', { port: selectedPort.value }), 'info');
    } catch (e: any) {
      addDtmLog(t('ble_log_close_fail', { err: String(e) }), 'error');
    }
  } else {
    try {
      await safeInvoke('open_serial_port', {
        portName: selectedPort.value,
        baudRate: Number(selectedBaud.value) || 115200
      });
      isPortOpen.value = true;
      addDtmLog(t('ble_log_port_opened', { port: selectedPort.value, baud: selectedBaud.value }), 'success');
    } catch (e: any) {
      addDtmLog(t('ble_log_open_fail', { err: String(e) }), 'error');
    }
  }
}

// Legacy two-wire DTM (1M, 0~63 bytes), command completion is acknowledged by the target.
async function startDtmTest() {
  if (dtmBusy.value || isDtmRunning.value) return;
  dtmBusy.value = true;
  dtmResultValid.value = false;
  try {
    const data = buildDtmCommand(dtmMode.value, Number(dtmChannel.value), Number(dtmPacketLength.value), dtmPayloadType.value, dtmPhy.value);
    await ensurePortOpen();
    dtmPort = selectedPort.value;
    rxPacketsCount.value = 0;
    isDtmRunning.value = true; // Until acknowledged otherwise, treat the target as potentially active.
    const response = await sendDtm(data);
    if (response !== 0) {
      isDtmRunning.value = false;
      throw new Error(t('ble_err_dtm_rejected'));
    }
    addDtmLog(t('ble_log_dtm_started'), 'success');
  } catch (err) {
    addDtmLog(String(err), 'error');
  } finally {
    dtmBusy.value = false;
  }
}

async function stopDtmTest() {
  if (dtmBusy.value) return;
  dtmBusy.value = true;
  try {
    dtmPort = dtmPort || selectedPort.value;
    const response = await sendDtm(DTM_TEST_END);
    if (!(response & 0x8000)) throw new Error(t('ble_err_dtm_end_invalid'));
    rxPacketsCount.value = response & 0x7fff;
    dtmResultValid.value = true;
    isDtmRunning.value = false;
    addDtmLog(t('ble_log_dtm_stopped', { count: rxPacketsCount.value }), 'success');
  } catch (err) {
    addDtmLog(String(err), 'error');
  } finally {
    dtmBusy.value = false;
  }
}

// HCI Packet Parser (H4 framing)
function parseHciChunk(bytes: Uint8Array) {
  if (bytes.length === 0) return;
  const time = new Date().toTimeString().split(' ')[0] + '.' + new Date().getMilliseconds().toString().padStart(3, '0');
  const typeByte = bytes[0];
  const hexStr = Array.from(bytes).map(b => b.toString(16).padStart(2, '0').toUpperCase()).join(' ');

  let type: HciPacket['type'] = 'RAW';
  let opcodeOrEvent = 'RAW_DATA';
  let summary = t('ble_pkt_raw_summary', { len: bytes.length });
  const fields: HciPacket['fields'] = [];

  if (typeByte === 0x01 && bytes.length >= 4) {
    type = 'CMD';
    const ocf = bytes[1] | ((bytes[2] & 3) << 8);
    const ogf = bytes[2] >> 2;
    opcodeOrEvent = `HCI_CMD (OGF:0x${ogf.toString(16)}, OCF:0x${ocf.toString(16)})`;
    summary = t('ble_pkt_cmd_summary', { len: bytes[3] });
    fields.push({ name: 'Type Indicator', value: '0x01 (HCI Command)' });
    fields.push({ name: 'Opcode', value: `0x${((bytes[2] << 8) | bytes[1]).toString(16).toUpperCase()}` });
    fields.push({ name: 'Parameter Length', value: `${bytes[3]} Bytes` });
  } else if (typeByte === 0x04 && bytes.length >= 3) {
    type = 'EVT';
    const evtCode = bytes[1];
    const paramLen = bytes[2];
    if (evtCode === 0x3E && bytes.length >= 4) {
      const subEvent = bytes[3];
      opcodeOrEvent = `LE_META (Sub:0x${subEvent ? subEvent.toString(16).padStart(2, '0') : '00'})`;
      if (subEvent === 0x02) {
        opcodeOrEvent = 'LE_Advertising_Report';
        summary = t('ble_pkt_adv_summary', { len: paramLen });
      } else if (subEvent === 0x0D) {
        opcodeOrEvent = 'LE_Extended_Advertising_Report';
        summary = t('ble_pkt_ext_adv_summary', { len: paramLen });
      } else {
        summary = `LE Meta Event (Sub: 0x${subEvent.toString(16)})`;
      }
    } else if (evtCode === 0x0E) {
      opcodeOrEvent = 'Command_Complete';
      summary = t('ble_pkt_cmd_complete');
    } else {
      opcodeOrEvent = `HCI_EVT_0x${evtCode.toString(16).toUpperCase()}`;
      summary = t('ble_pkt_evt_summary', { len: paramLen });
    }
    fields.push({ name: 'Type Indicator', value: '0x04 (HCI Event)' });
    fields.push({ name: 'Event Code', value: `0x${evtCode.toString(16).toUpperCase()}` });
    fields.push({ name: 'Parameter Length', value: `${paramLen} Bytes` });
  } else if (typeByte === 0x02) {
    type = 'ACL';
    opcodeOrEvent = 'HCI_ACL_Data';
    summary = t('ble_pkt_acl_summary', { len: bytes.length - 1 });
  }

  const packet: HciPacket = {
    id: nextHciId++,
    timestamp: time,
    type,
    typeByte,
    opcodeOrEvent,
    length: bytes.length,
    summary,
    rawHex: hexStr,
    rawBytes: Array.from(bytes),
    fields
  };

  hciPackets.value.unshift(packet);
  if (hciPackets.value.length > 500) hciPackets.value.pop();


}

function clearPackets() {
  hciPackets.value = [];
  selectedPacketId.value = null;
}

// Export PCAP file helper
function exportPcap() {
  if (hciPackets.value.length === 0) {
    notifyWarn(t('ble_warn_no_hci'));
    return;
  }
  const text = hciPackets.value.map(p => `[${p.timestamp}] [${p.type}] ${p.opcodeOrEvent}: ${p.rawHex}`).join('\n');
  const blob = new Blob([text], { type: 'text/plain' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = `hci_trace_${Date.now()}.txt`;
  a.click();
  URL.revokeObjectURL(url);
}

onMounted(async () => {
  await loadPorts();

  if (isTauri()) {
    try {
      unlistenDisconnect = await listen<{ port: string }>('serial-disconnected', event => {
        if (event.payload.port !== selectedPort.value) return;
        isPortOpen.value = false;
        if (pendingDtm) {
          clearTimeout(pendingDtm.timer);
          pendingDtm.reject(new Error(t('ble_err_port_disconnected')));
          pendingDtm = null;
        }
        h4.reset();
        dtmBuffer = [];
        dtmResultValid.value = false;
      });
      unlistenRx = await listen<SerialRxPayload>('serial-rx', (event) => {
        if (!isViewActive.value && !isDtmRunning.value && !pendingDtm) return;
        if (selectedPort.value && event.payload.port === selectedPort.value) {
          if (isDtmRunning.value || pendingDtm || activeSubTab.value === 'dtm') receiveDtm(event.payload.data);
          else for (const frame of h4.push(new Uint8Array(event.payload.data))) parseHciChunk(frame);
        }
      });
    } catch (e) {
      console.warn('Failed to attach serial rx listener:', e);
    }
  }
});

onActivated(() => {
  isViewActive.value = true;
});

onDeactivated(() => {
  isViewActive.value = false;
  h4.reset();
});

onUnmounted(() => {
  if (unlistenRx) unlistenRx();
  if (unlistenDisconnect) unlistenDisconnect();
  if (pendingDtm) {
    clearTimeout(pendingDtm.timer);
    pendingDtm.reject(new Error(t('ble_err_page_closed')));
    pendingDtm = null;
  }
});
</script>

<template>
  <div class="h-full flex flex-col bg-zinc-950 text-zinc-100 font-sans select-none overflow-hidden">
    <!-- Header Controls Toolbar -->
    <div class="bg-zinc-900 border-b border-zinc-800 p-3 flex items-center justify-between gap-3 shrink-0">
      <div class="flex items-center gap-2.5">
        <div class="p-1.5 rounded bg-blue-950/60 border border-blue-800/40 text-blue-400">
          <Radio class="w-4 h-4" />
        </div>
        <div>
          <span class="font-bold text-xs text-zinc-100 font-sans">{{ t('ble_title') }}</span>
          <p class="text-[10.5px] text-zinc-400 font-sans">
            {{ t('ble_subtitle') }}
          </p>
        </div>
      </div>

      <!-- Port Selector & Sub-tab Switcher -->
      <div class="flex items-center gap-2">
        <div class="flex items-center gap-1.5 bg-zinc-950 border border-zinc-800 rounded px-2 py-1 text-xs">
          <span class="text-zinc-500 font-mono">{{ t('ble_port_label') }}</span>
          <select
            v-model="selectedPort"
          :disabled="isPortOpen || isDtmRunning || dtmBusy"
            class="bg-transparent text-emerald-400 font-mono outline-none cursor-pointer"
          >
            <option v-for="p in availablePorts" :key="p.port_name" :value="p.port_name">
              {{ p.port_name }}
            </option>
          </select>
        </div>

        <BaudrateSelect v-model="selectedBaud" :label="t('ble_baud_label')" />

        <button
          @click="togglePortConnection"
          class="px-2.5 py-1 rounded text-xs font-semibold border transition-colors cursor-pointer"
          :class="isPortOpen ? 'bg-rose-950/70 border-rose-800 text-rose-300 hover:bg-rose-900/80' : 'bg-emerald-950/70 border-emerald-800 text-emerald-300 hover:bg-emerald-900/80'"
        >
          {{ isPortOpen ? t('ble_btn_disconnect') : t('ble_btn_connect') }}
        </button>

        <div class="flex items-center bg-zinc-950 border border-zinc-800 rounded p-0.5 text-xs">
          <button
            @click="activeSubTab = 'dtm'"
            class="px-3 py-1 rounded transition-colors font-medium"
            :class="activeSubTab === 'dtm' ? 'bg-zinc-800 text-blue-400 font-bold' : 'text-zinc-400 hover:text-zinc-200'"
          >
            {{ t('ble_tab_dtm') }}
          </button>
          <button
            @click="activeSubTab = 'hci_trace'"
            class="px-3 py-1 rounded transition-colors font-medium flex items-center gap-1.5"
            :class="activeSubTab === 'hci_trace' ? 'bg-zinc-800 text-cyan-400 font-bold' : 'text-zinc-400 hover:text-zinc-200'"
          >
            <span>{{ t('ble_tab_hci') }}</span>
            <span class="text-[10px] px-1 py-0.2 rounded-full bg-cyan-950 text-cyan-300 font-mono">{{ hciPackets.length }}</span>
          </button>
        </div>
      </div>
    </div>

    <!-- Tab 1: RF DTM Console View -->
    <div v-if="activeSubTab === 'dtm'" class="flex-1 flex overflow-hidden">
      <!-- Left: Test Parameters Configuration -->
      <div class="w-80 border-r border-zinc-800 bg-zinc-900/40 p-4 space-y-4 overflow-y-auto shrink-0 text-xs">
        <div>
          <label class="block text-zinc-400 text-[11px] mb-1 font-medium">{{ t('ble_mode_label') }}</label>
          <div class="grid grid-cols-2 gap-2">
            <button
              @click="dtmMode = 'tx'"
              class="py-1.5 rounded font-bold border transition-colors"
              :class="dtmMode === 'tx' ? 'bg-blue-600 text-zinc-950 border-blue-500' : 'bg-zinc-900 text-zinc-400 border-zinc-800 hover:bg-zinc-800'"
            >
              {{ t('ble_mode_tx') }}
            </button>
            <button
              @click="dtmMode = 'rx'"
              class="py-1.5 rounded font-bold border transition-colors"
              :class="dtmMode === 'rx' ? 'bg-emerald-600 text-zinc-950 border-emerald-500' : 'bg-zinc-900 text-zinc-400 border-zinc-800 hover:bg-zinc-800'"
            >
              {{ t('ble_mode_rx') }}
            </button>
          </div>
        </div>

        <div>
          <div class="flex items-center justify-between text-zinc-400 text-[11px] mb-1">
            <span class="font-medium">{{ t('ble_channel_label') }}</span>
            <span class="font-mono text-cyan-400">CH {{ dtmChannel }} ({{ 2402 + dtmChannel * 2 }} MHz)</span>
          </div>
          <select
            v-model.number="dtmChannel"
            :disabled="isDtmRunning || dtmBusy"
            class="w-full bg-zinc-950 border border-zinc-800 rounded px-2.5 py-1.5 text-zinc-200 outline-none font-mono"
          >
            <option v-for="ch in channelsList" :key="ch.ch" :value="ch.ch">
              CH {{ ch.ch }} - {{ ch.freq }} MHz {{ ch.isAdv ? t('ble_adv_badge') : '' }}
            </option>
          </select>
        </div>

        <div>
          <label class="block text-zinc-400 text-[11px] mb-1 font-medium">{{ t('ble_phy_label') }}</label>
          <select
            v-model="dtmPhy"
                :disabled="isDtmRunning || dtmBusy"
            class="w-full bg-zinc-950 border border-zinc-800 rounded px-2.5 py-1.5 text-zinc-200 outline-none"
          >
            <option value="1M">{{ t('ble_phy_1m') }}</option>
            <option disabled value="2M">{{ t('ble_phy_2m') }}</option>
            <option disabled value="coded_s8">{{ t('ble_phy_coded_s8') }}</option>
            <option disabled value="coded_s2">LE Coded (S=2, 500kbps)</option>
          </select>
        </div>

        <template v-if="dtmMode === 'tx'">
          <div>
            <label class="block text-zinc-400 text-[11px] mb-1 font-medium">{{ t('ble_payload_label') }}</label>
            <select
              v-model="dtmPayloadType"
              :disabled="isDtmRunning || dtmBusy"
              class="w-full bg-zinc-950 border border-zinc-800 rounded px-2.5 py-1.5 text-zinc-200 outline-none"
            >
              <option value="prbs9">{{ t('ble_payload_prbs9') }}</option>
              <option value="1010">{{ t('ble_payload_1010') }}</option>
              <option value="1111">{{ t('ble_payload_1111') }}</option>
              <option disabled value="single_carrier">{{ t('ble_payload_cw') }}</option>
            </select>
          </div>

          <div>
            <div class="flex items-center justify-between text-zinc-400 text-[11px] mb-1">
              <span class="font-medium">{{ t('ble_pkt_len_label') }}</span>
              <span class="font-mono text-emerald-400">{{ dtmPacketLength }} B</span>
            </div>
            <input
              type="number"
              v-model.number="dtmPacketLength"
              :disabled="isDtmRunning || dtmBusy"
              min="0"
              max="63"
              class="w-full bg-zinc-950 border border-zinc-800 rounded px-2.5 py-1.5 text-zinc-200 outline-none font-mono"
            />
          </div>
        </template>

        <div class="pt-2">
          <button
            v-if="!isDtmRunning"
            @click="startDtmTest"
            :disabled="dtmBusy || isDtmRunning"
            class="w-full py-2 bg-blue-600 hover:bg-blue-500 text-zinc-950 font-bold rounded shadow-sm transition-all flex items-center justify-center gap-1.5"
          >
            <Play class="w-4 h-4 fill-current" />
            <span>{{ t('ble_btn_start_dtm', { mode: dtmMode.toUpperCase() }) }}</span>
          </button>
          <button
            v-else
            @click="stopDtmTest"
            :disabled="dtmBusy"
            class="w-full py-2 bg-rose-600 hover:bg-rose-500 text-zinc-100 font-bold rounded shadow-sm transition-all flex items-center justify-center gap-1.5 animate-pulse"
          >
            <Square class="w-4 h-4 fill-current" />
            <span>{{ t('ble_btn_stop_dtm') }}</span>
          </button>
        </div>
      </div>

      <!-- Right: Realtime RF Metrics & Execution Log -->
      <div class="flex-1 flex flex-col bg-zinc-950 overflow-hidden">
        <!-- Live Metrics Cards -->
        <div class="p-4 grid grid-cols-3 gap-3 bg-zinc-900/30 border-b border-zinc-800">
          <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
            <div class="text-[11px] text-zinc-400">{{ t('ble_stat_running') }}</div>
            <div class="text-lg font-bold font-mono mt-1" :class="isDtmRunning ? 'text-emerald-400 animate-pulse' : 'text-zinc-500'">
              {{ isDtmRunning ? 'RUNNING' : 'IDLE' }}
            </div>
          </div>
          <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
            <div class="text-[11px] text-zinc-400">{{ t('ble_stat_rx_pkts') }}</div>
            <div class="text-lg font-bold font-mono text-cyan-400 mt-1">{{ rxPacketsCount }}</div>
          </div>
          <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
            <div class="text-[11px] text-zinc-400">{{ t('ble_stat_per') }}</div>
            <div class="text-lg font-bold font-mono text-amber-400 mt-1">{{ rxPerRate }}%</div>
          </div>
        </div>

        <!-- DTM Operation Log -->
        <div class="flex-1 p-3 flex flex-col overflow-hidden">
          <div class="flex items-center justify-between text-xs text-zinc-400 mb-2">
            <span class="font-semibold">{{ t('ble_dtm_log_title') }}</span>
            <button @click="dtmLogs = []" class="text-[11px] text-zinc-500 hover:text-zinc-300">{{ t('common_clear') }}</button>
          </div>
          <div class="flex-1 bg-zinc-900/60 border border-zinc-800 rounded-lg p-3 font-mono text-[11px] overflow-y-auto space-y-1.5">
            <div
              v-for="(log, idx) in dtmLogs"
              :key="idx"
              class="flex items-start gap-2"
            >
              <span class="text-zinc-600">[{{ log.time }}]</span>
              <span
                :class="[
                  log.status === 'info' ? 'text-zinc-300' : '',
                  log.status === 'success' ? 'text-emerald-400' : '',
                  log.status === 'error' ? 'text-rose-400 font-bold' : ''
                ]"
              >
                {{ log.text }}
              </span>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Tab 2: HCI Packet Inspector (Wireshark-like) -->
    <div v-else class="flex-1 flex flex-col overflow-hidden">
      <!-- Filter Bar -->
      <div class="bg-zinc-900/80 border-b border-zinc-800 px-4 py-2 flex items-center justify-between gap-4 text-xs">
        <div class="flex items-center gap-2">
          <Filter class="w-3.5 h-3.5 text-zinc-400" />
          <div class="flex gap-1 bg-zinc-950 border border-zinc-800 rounded p-0.5 text-[11px]">
            <button
              v-for="ft in ['ALL', 'CMD', 'EVT', 'ACL']"
              :key="ft"
              @click="filterType = ft"
              class="px-2 py-0.5 rounded transition-colors"
              :class="filterType === ft ? 'bg-zinc-800 text-cyan-400 font-bold' : 'text-zinc-400 hover:text-zinc-200'"
            >
              {{ ft }}
            </button>
          </div>

          <input
            v-model="filterKeyword"
            class="bg-zinc-950 border border-zinc-800 rounded px-2.5 py-1 text-xs text-zinc-200 outline-none w-64 placeholder:text-zinc-600"
            :placeholder="t('ble_hci_filter_placeholder')"
          />
        </div>

        <div class="flex items-center gap-2">
          <button
            @click="exportPcap"
            class="px-2.5 py-1 bg-zinc-800 hover:bg-zinc-700 text-zinc-200 rounded text-xs flex items-center gap-1 border border-zinc-700 transition-colors"
          >
            <Download class="w-3.5 h-3.5 text-cyan-400" />
            <span>{{ t('ble_btn_export_hci') }}</span>
          </button>
          <button
            @click="clearPackets"
            class="px-2.5 py-1 bg-zinc-800 hover:bg-zinc-700 text-zinc-400 hover:text-zinc-200 rounded text-xs transition-colors"
          >
            {{ t('common_clear') }}
          </button>
        </div>
      </div>

      <!-- Main Packet Inspector: Upper Table + Lower Detail -->
      <div class="flex-1 flex flex-col overflow-hidden divide-y divide-zinc-800">
        <!-- Packets List Table -->
        <div class="flex-1 overflow-y-auto">
          <table class="w-full text-left text-xs border-collapse">
            <thead class="bg-zinc-900 text-zinc-400 text-[11px] font-mono sticky top-0 border-b border-zinc-800">
              <tr>
                <th class="p-2 w-16 text-center">{{ t('ble_col_seq') }}</th>
                <th class="p-2 w-28">{{ t('ble_col_time') }}</th>
                <th class="p-2 w-20">{{ t('ble_col_type') }}</th>
                <th class="p-2 w-48">{{ t('ble_col_evt') }}</th>
                <th class="p-2 w-16">{{ t('ble_col_len') }}</th>
                <th class="p-2">{{ t('ble_col_summary') }}</th>
              </tr>
            </thead>
            <tbody class="font-mono text-[11.5px] divide-y divide-zinc-900">
              <tr
                v-for="pkt in filteredHciPackets"
                :key="pkt.id"
                @click="selectedPacketId = pkt.id"
                class="hover:bg-zinc-800/50 cursor-pointer transition-colors"
                :class="selectedPacketId === pkt.id ? 'bg-cyan-950/40 text-cyan-200 font-semibold' : ''"
              >
                <td class="p-2 text-center text-zinc-500">{{ pkt.id }}</td>
                <td class="p-2 text-zinc-400">{{ pkt.timestamp }}</td>
                <td class="p-2">
                  <span
                    class="px-1.5 py-0.5 rounded text-[10px] font-bold"
                    :class="[
                      pkt.type === 'CMD' ? 'bg-blue-950 text-blue-400 border border-blue-800/50' : '',
                      pkt.type === 'EVT' ? 'bg-emerald-950 text-emerald-400 border border-emerald-800/50' : '',
                      pkt.type === 'ACL' ? 'bg-purple-950 text-purple-400 border border-purple-800/50' : '',
                      pkt.type === 'RAW' ? 'bg-zinc-800 text-zinc-400' : ''
                    ]"
                  >
                    {{ pkt.type }}
                  </span>
                </td>
                <td class="p-2 text-zinc-200 font-sans truncate">{{ pkt.opcodeOrEvent }}</td>
                <td class="p-2 text-zinc-400">{{ pkt.length }}B</td>
                <td class="p-2 text-zinc-400 font-sans truncate">{{ pkt.summary }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <!-- Packet Detail Inspector (Bottom Pane) -->
        <div class="h-48 bg-zinc-950 p-3 flex gap-4 overflow-hidden shrink-0">
          <div v-if="selectedPacket" class="flex-1 flex gap-4 overflow-hidden">
            <!-- Fields Decoded Tree -->
            <div class="w-1/2 border border-zinc-800 rounded p-2.5 overflow-y-auto font-sans text-xs space-y-1.5">
              <div class="font-bold text-zinc-300 pb-1 border-b border-zinc-800 text-[11px]">{{ t('ble_decoded_fields') }}</div>
              <div
                v-for="(f, fIdx) in selectedPacket.fields"
                :key="fIdx"
                class="flex items-center justify-between text-[11.5px]"
              >
                <span class="text-zinc-400">{{ f.name }}:</span>
                <span class="font-mono text-cyan-300">{{ f.value }}</span>
              </div>
            </div>

            <!-- Raw Hex Dump -->
            <div class="flex-1 border border-zinc-800 rounded p-2.5 overflow-y-auto font-mono text-xs">
              <div class="font-bold text-zinc-300 pb-1 border-b border-zinc-800 text-[11px] font-sans">{{ t('ble_raw_hex') }}</div>
              <p class="text-zinc-400 mt-2 leading-relaxed tracking-wider break-all text-[11px]">
                {{ selectedPacket.rawHex }}
              </p>
            </div>
          </div>

          <div v-else class="flex-1 flex items-center justify-center text-zinc-600 text-xs">
            {{ t('ble_select_pkt_hint') }}
          </div>
        </div>
      </div>
    </div>
  </div>
</template>
