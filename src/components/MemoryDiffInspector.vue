<script setup lang="ts">
import { ref, computed, onMounted } from 'vue';
import { safeInvoke } from '../utils/ipc';
import { notifyWarn } from '../utils/notify';
import { t } from '../utils/i18n';
import { readMemoryRange } from '../utils/memorySnapshot';
import { parseHexUint } from '../utils/hardwareContracts';
import type { ProbeInfo } from '../types';
import {
  Download,
  RefreshCw,
  ChevronUp,
  ChevronDown,
  Layers,
  FolderOpen
} from '@lucide/vue';

const props = defineProps<{
  initialAddress?: string;
  isConnected: boolean;
}>();

// SWD Probe State
const probes = ref<ProbeInfo[]>([]);
const selectedProbeId = ref<string>('');
const isScanningProbes = ref<boolean>(false);

function formatProbeLabel(p: ProbeInfo): string {
  const typeLabel = p.probe_type === 'jlink' || p.description.toLowerCase().includes('jlink') || p.description.toLowerCase().includes('j-link')
    ? '🔗 [J-Link]' : (p.probe_type === 'daplink' || p.description.toLowerCase().includes('dap') || p.description.toLowerCase().includes('cmsis')
    ? '⚡ [CMSIS-DAP]' : '🔌 [Probe]');
  return `${typeLabel} ${p.product_name || p.description} (SN: ${p.unique_id})`;
}

async function scanProbes() {
  isScanningProbes.value = true;
  try {
    const list: ProbeInfo[] = await safeInvoke('pyocd_list_probes');
    probes.value = list;
    if (list.length > 0 && !selectedProbeId.value) {
      selectedProbeId.value = list[0].unique_id;
    }
  } catch (err) {
    console.warn('Scan probes failed in MemoryDiffInspector:', err);
  } finally {
    isScanningProbes.value = false;
  }
}

onMounted(() => {
  scanProbes();
});

// Target parameters
const dumpAddressHex = ref<string>(props.initialAddress || '0x02000000');
const dumpLengthBytes = ref<number>(4096);
const isLoading = ref<boolean>(false);
const statusMsg = ref<string>('');
const statusType = ref<'info' | 'success' | 'error'>('info');

// Data sources
const snapshotAName = ref<string>(t('md_snap_a_default'));
const snapshotBName = ref<string>(t('md_snap_b_default'));
const bufferA = ref<number[]>([]);
const bufferB = ref<number[]>([]);
const snapshotTarget = ref<{ address: number; count: number; probeId: string } | null>(null);
const localFilePath = ref<string>('');

// Quick length presets
const lengthPresets = computed(() => [
  { label: '1 KB', val: 1024 },
  { label: t('md_preset_4k_sector'), val: 4096 },
  { label: '16 KB', val: 16384 },
  { label: '64 KB (Block)', val: 65536 },
  { label: '128 KB', val: 131072 }
]);

// Calculated Diffs
interface DiffRow {
  offset: number;
  addrHex: string;
  bytesA: number[];
  bytesB: number[];
  hasDiff: boolean;
  diffCount: number;
}

const diffRows = computed<DiffRow[]>(() => {
  const maxLen = Math.max(bufferA.value.length, bufferB.value.length);
  if (maxLen === 0) return [];

  const rows: DiffRow[] = [];
  const baseAddr = snapshotTarget.value?.address ?? 0;

  for (let i = 0; i < maxLen; i += 16) {
    const chunkA = bufferA.value.slice(i, i + 16);
    const chunkB = bufferB.value.slice(i, i + 16);

    // Pad to 16
    while (chunkA.length < 16) chunkA.push(0xFF);
    while (chunkB.length < 16) chunkB.push(0xFF);

    let diffCount = 0;
    for (let b = 0; b < 16; b++) {
      if (i + b < maxLen && (i + b >= bufferA.value.length || i + b >= bufferB.value.length || chunkA[b] !== chunkB[b])) diffCount++;
    }

    rows.push({
      offset: i,
      addrHex: '0x' + (baseAddr + i).toString(16).toUpperCase().padStart(8, '0'),
      bytesA: chunkA,
      bytesB: chunkB,
      hasDiff: diffCount > 0,
      diffCount
    });
  }

  return rows;
});

const totalDiffBytes = computed<number>(() => {
  let count = 0;
  const len = Math.min(bufferA.value.length, bufferB.value.length);
  for (let i = 0; i < len; i++) {
    if (bufferA.value[i] !== bufferB.value[i]) count++;
  }
  count += Math.abs(bufferA.value.length - bufferB.value.length);
  return count;
});

// Difference indices for navigation
const currentDiffIndex = ref<number>(-1);
const diffRowIndices = computed<number[]>(() => {
  const list: number[] = [];
  diffRows.value.forEach((r, idx) => {
    if (r.hasDiff) list.push(idx);
  });
  return list;
});

function navigateDiff(direction: 'prev' | 'next') {
  if (diffRowIndices.value.length === 0) return;
  if (direction === 'next') {
    currentDiffIndex.value = (currentDiffIndex.value + 1) % diffRowIndices.value.length;
  } else {
    currentDiffIndex.value = (currentDiffIndex.value - 1 + diffRowIndices.value.length) % diffRowIndices.value.length;
  }
  const targetRow = diffRowIndices.value[currentDiffIndex.value];
  const el = document.getElementById(`diff-row-${targetRow}`);
  if (el) {
    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }
}

// 1. Capture Snapshot A
async function captureSnapshotA() {
  if (isLoading.value) return;
  isLoading.value = true;
  statusMsg.value = t('md_status_reading_a');
  statusType.value = 'info';
  try {
    const target = { address: parseHexUint(dumpAddressHex.value), count: Number(dumpLengthBytes.value), probeId: selectedProbeId.value };
    const bytes = await readMemoryRange(safeInvoke, target.address, target.count, target.probeId);
    snapshotTarget.value = target;
    bufferA.value = bytes;
    bufferB.value = [];
    snapshotAName.value = t('md_snap_a_label', { time: new Date().toLocaleTimeString(), bytes: bufferA.value.length });
    statusMsg.value = t('md_status_a_ok', { bytes: bufferA.value.length });
    statusType.value = 'success';
  } catch (err: any) {
    statusMsg.value = t('md_status_a_fail', { err: String(err) });
    statusType.value = 'error';
  } finally {
    isLoading.value = false;
  }
}

// 2. Capture Snapshot B
async function captureSnapshotB() {
  if (isLoading.value) return;
  isLoading.value = true;
  statusMsg.value = t('md_status_reading_b');
  statusType.value = 'info';
  try {
    const target = snapshotTarget.value;
    if (!target || target.address !== parseHexUint(dumpAddressHex.value) || target.count !== Number(dumpLengthBytes.value) || target.probeId !== selectedProbeId.value) {
      throw new Error(t('md_err_target_changed'));
    }
    bufferB.value = await readMemoryRange(safeInvoke, target.address, target.count, target.probeId);
    snapshotBName.value = t('md_snap_b_label', { time: new Date().toLocaleTimeString(), bytes: bufferB.value.length });
    statusMsg.value = t('md_status_b_ok', { bytes: bufferB.value.length });
    statusType.value = 'success';
  } catch (err: any) {
    statusMsg.value = t('md_status_b_fail', { err: String(err) });
    statusType.value = 'error';
  } finally {
    isLoading.value = false;
  }
}

// 3. Load Local File for Source B
async function pickLocalFile() {
  if (isLoading.value) return;
  isLoading.value = true;
  try {
    const target = snapshotTarget.value;
    if (!target) throw new Error(t('md_err_need_snap_a'));
    const selected: string | null = await safeInvoke('pick_firmware_file', {
      title: t('md_pick_file_title')
    });
    if (!selected) return;
    localFilePath.value = selected;
    statusMsg.value = t('md_status_loading_file', { file: selected });
    const bytes: number[] = await safeInvoke('read_memory_image', { filePath: selected, address: '0x' + target.address.toString(16), count: target.count });
    bufferB.value = bytes;
    snapshotBName.value = t('md_local_file_label', { name: selected.split(/[\\/]/).pop() || '', bytes: bufferB.value.length });
    statusMsg.value = t('md_status_file_ok', { bytes: bufferB.value.length });
    statusType.value = 'success';
  } catch (err: any) {
    statusMsg.value = t('md_status_file_fail', { err: String(err) });
    statusType.value = 'error';
  } finally {
    isLoading.value = false;
  }
}

// 4. Dump Buffer A to local disk
async function dumpBufferAToDisk() {
  if (bufferA.value.length === 0) {
    notifyWarn(t('md_warn_snap_a_empty'));
    return;
  }
  try {
    const defaultName = `dump_${dumpAddressHex.value}_${Date.now()}.bin`;
    const blob = new Blob([new Uint8Array(bufferA.value)], { type: 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = defaultName;
    a.click();
    URL.revokeObjectURL(url);
    statusMsg.value = t('md_status_dump_ok', { file: defaultName });
    statusType.value = 'success';
  } catch (err: any) {
    statusMsg.value = t('md_status_dump_fail', { err: String(err) });
    statusType.value = 'error';
  }
}

// Helper to format visible ascii
function toAscii(b: number): string {
  if (b >= 32 && b <= 126) return String.fromCharCode(b);
  return '.';
}
</script>

<template>
  <div class="h-full flex flex-col bg-zinc-950 text-zinc-100 font-mono text-xs select-none overflow-hidden">
    <!-- Top Configuration Header -->
    <div class="bg-zinc-900 border-b border-zinc-800 p-3 flex items-center justify-between gap-3 shrink-0">
      <div class="flex items-center gap-2">
        <div class="p-1.5 rounded bg-cyan-950/60 border border-cyan-800/40 text-cyan-400">
          <Layers class="w-4 h-4" />
        </div>
        <div>
          <span class="font-bold text-zinc-100 font-sans">{{ t('md_title') }}</span>
          <p class="text-[10.5px] text-zinc-400 font-sans">
            {{ t('md_subtitle') }}
          </p>
        </div>
      </div>

      <!-- Controls -->
      <div class="flex items-center gap-2">
        <!-- SWD Probe Selector -->
        <div class="flex items-center gap-1 bg-zinc-950 border border-zinc-800 rounded px-1.5 py-0.5">
          <select
            v-model="selectedProbeId"
            class="bg-transparent text-xs text-zinc-300 font-mono outline-none cursor-pointer max-w-[190px] truncate"
            :title="t('probe_select_title')"
          >
            <option value="">{{ probes.length === 0 ? t('probe_none_detected') : t('probe_default_auto') }}</option>
            <option v-for="p in probes" :key="p.unique_id" :value="p.unique_id">
              {{ formatProbeLabel(p) }}
            </option>
          </select>
          <button
            @click="scanProbes"
            :disabled="isScanningProbes"
            class="p-1 hover:bg-zinc-800 rounded text-zinc-400 hover:text-zinc-200"
            :title="t('probe_refresh_title')"
          >
            <RefreshCw class="w-3 h-3" :class="{ 'animate-spin': isScanningProbes }" />
          </button>
        </div>

        <!-- Address & Length Input -->
        <div class="flex items-center gap-1.5 bg-zinc-950 border border-zinc-800 rounded px-2 py-1">
          <span class="text-zinc-500">{{ t('md_start_addr') }}</span>
          <input
            v-model="dumpAddressHex"
            class="bg-transparent text-cyan-400 w-24 outline-none font-bold"
            placeholder="0x02000000"
          />
        </div>

        <div class="flex items-center gap-1.5 bg-zinc-950 border border-zinc-800 rounded px-2 py-1">
          <span class="text-zinc-500">{{ t('md_size') }}</span>
          <select
            v-model.number="dumpLengthBytes"
            class="bg-transparent text-zinc-200 outline-none cursor-pointer"
          >
            <option v-for="p in lengthPresets" :key="p.val" :value="p.val">
              {{ p.label }}
            </option>
          </select>
        </div>

        <div class="h-4 w-[1px] bg-zinc-800 mx-1"></div>

        <!-- Mode Buttons -->
        <button
          @click="captureSnapshotA"
          :disabled="isLoading"
          class="flex items-center gap-1.5 px-3 py-1.5 bg-cyan-950 hover:bg-cyan-900 text-cyan-300 border border-cyan-800 rounded transition-colors disabled:opacity-50"
        >
          <RefreshCw class="w-3.5 h-3.5" :class="{ 'animate-spin': isLoading }" />
          <span>{{ t('md_btn_cap_a') }}</span>
        </button>

        <button
          @click="captureSnapshotB"
          :disabled="isLoading"
          class="flex items-center gap-1.5 px-3 py-1.5 bg-emerald-950 hover:bg-emerald-900 text-emerald-300 border border-emerald-800 rounded transition-colors disabled:opacity-50"
        >
          <RefreshCw class="w-3.5 h-3.5" :class="{ 'animate-spin': isLoading }" />
          <span>{{ t('md_btn_cap_b') }}</span>
        </button>

        <button
          @click="pickLocalFile"
          class="flex items-center gap-1.5 px-3 py-1.5 bg-purple-950 hover:bg-purple-900 text-purple-300 border border-purple-800 rounded transition-colors"
          :title="t('md_btn_pick_file_title')"
        >
          <FolderOpen class="w-3.5 h-3.5" />
          <span>{{ t('md_btn_pick_file') }}</span>
        </button>

        <button
          @click="dumpBufferAToDisk"
          :disabled="bufferA.length === 0"
          class="flex items-center gap-1.5 px-3 py-1.5 bg-zinc-800 hover:bg-zinc-700 text-zinc-200 border border-zinc-700 rounded transition-colors disabled:opacity-50"
        >
          <Download class="w-3.5 h-3.5 text-cyan-400" />
          <span>{{ t('md_btn_dump_a') }}</span>
        </button>
      </div>
    </div>

    <!-- Status & Diff Summary Bar -->
    <div class="bg-zinc-900/60 border-b border-zinc-800 px-4 py-1.5 flex items-center justify-between text-xs font-sans shrink-0">
      <div class="flex items-center gap-3">
        <span
          :class="[
            statusType === 'info' ? 'text-zinc-400' : '',
            statusType === 'success' ? 'text-emerald-400 font-semibold' : '',
            statusType === 'error' ? 'text-rose-400 font-semibold' : ''
          ]"
        >
          {{ statusMsg || t('md_status_idle') }}
        </span>
      </div>

      <div class="flex items-center gap-3 font-mono">
        <span class="text-zinc-400">
          {{ t('md_diff_bytes') }} <strong :class="totalDiffBytes > 0 ? 'text-amber-400 font-bold' : 'text-emerald-400'">{{ totalDiffBytes }}</strong> / {{ Math.max(bufferA.length, bufferB.length) }}
        </span>
        <span class="text-zinc-500">|</span>
        <span class="text-zinc-400">
          {{ t('md_diff_rows_prefix') }} <strong class="text-amber-400">{{ diffRowIndices.length }}</strong> {{ t('md_diff_rows_unit') }}
        </span>

        <!-- Diff Navigator -->
        <div class="flex items-center gap-1 pl-2 border-l border-zinc-800">
          <button
            @click="navigateDiff('prev')"
            :disabled="diffRowIndices.length === 0"
            class="p-1 hover:bg-zinc-800 rounded text-zinc-400 hover:text-zinc-200 disabled:opacity-30"
            :title="t('md_prev_diff')"
          >
            <ChevronUp class="w-3.5 h-3.5" />
          </button>
          <span class="text-[11px] text-zinc-500">
            {{ diffRowIndices.length > 0 && currentDiffIndex >= 0 ? `${currentDiffIndex + 1}/${diffRowIndices.length}` : '-' }}
          </span>
          <button
            @click="navigateDiff('next')"
            :disabled="diffRowIndices.length === 0"
            class="p-1 hover:bg-zinc-800 rounded text-zinc-400 hover:text-zinc-200 disabled:opacity-30"
            :title="t('md_next_diff')"
          >
            <ChevronDown class="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Main Dual-Pane Hex Diff Table -->
    <div class="flex-1 flex flex-col overflow-hidden">
      <!-- Table Headers -->
      <div class="bg-zinc-900 border-b border-zinc-800 flex items-center text-[11px] text-zinc-400 font-mono py-1 select-none shrink-0">
        <div class="w-24 text-center text-zinc-500 shrink-0">{{ t('md_base_addr') }}</div>
        <div class="flex-1 border-r border-zinc-800 px-3 flex items-center justify-between">
          <span class="text-cyan-400 font-bold font-sans">{{ snapshotAName }}</span>
          <span class="text-zinc-500">00 01 02 03 04 05 06 07 | 08 09 0A 0B 0C 0D 0E 0F  ASCII</span>
        </div>
        <div class="flex-1 px-3 flex items-center justify-between">
          <span class="text-emerald-400 font-bold font-sans">{{ snapshotBName }}</span>
          <span class="text-zinc-500">00 01 02 03 04 05 06 07 | 08 09 0A 0B 0C 0D 0E 0F  ASCII</span>
        </div>
      </div>

      <!-- Scrollable Diff Rows -->
      <div class="flex-1 overflow-y-auto divide-y divide-zinc-900">
        <template v-if="diffRows.length > 0">
          <div
            v-for="(row, rIdx) in diffRows"
            :id="`diff-row-${rIdx}`"
            :key="row.offset"
            class="flex items-center text-[11.5px] hover:bg-zinc-900/80 transition-colors py-0.5"
            :class="row.hasDiff ? 'bg-amber-950/20' : ''"
          >
            <!-- Offset -->
            <div
              class="w-24 text-center shrink-0 font-mono select-none"
              :class="row.hasDiff ? 'text-amber-400 font-bold' : 'text-zinc-500'"
            >
              {{ row.addrHex }}
            </div>

            <!-- Pane Left: Source A -->
            <div class="flex-1 border-r border-zinc-800 px-3 flex items-center justify-between">
              <div class="flex items-center gap-1.5 font-mono">
                <template v-for="(b, bIdx) in row.bytesA" :key="`a-${bIdx}`">
                  <span
                    class="rounded px-0.5 transition-all text-center w-5"
                    :class="[
                      b !== row.bytesB[bIdx] ? 'bg-amber-500 text-zinc-950 font-extrabold shadow-xs' : 'text-zinc-300',
                      b === 0xFF && b === row.bytesB[bIdx] ? 'text-zinc-600' : ''
                    ]"
                  >
                    {{ b.toString(16).padStart(2, '0').toUpperCase() }}
                  </span>
                  <span v-if="bIdx === 7" class="text-zinc-700 mx-0.5">|</span>
                </template>
              </div>

              <!-- ASCII A -->
              <div class="text-zinc-500 text-[10.5px] tracking-widest pl-2">
                {{ row.bytesA.map(toAscii).join('') }}
              </div>
            </div>

            <!-- Pane Right: Source B -->
            <div class="flex-1 px-3 flex items-center justify-between">
              <div class="flex items-center gap-1.5 font-mono">
                <template v-for="(b, bIdx) in row.bytesB" :key="`b-${bIdx}`">
                  <span
                    class="rounded px-0.5 transition-all text-center w-5"
                    :class="[
                      b !== row.bytesA[bIdx] ? 'bg-amber-500 text-zinc-950 font-extrabold shadow-xs' : 'text-zinc-300',
                      b === 0xFF && b === row.bytesA[bIdx] ? 'text-zinc-600' : ''
                    ]"
                  >
                    {{ b.toString(16).padStart(2, '0').toUpperCase() }}
                  </span>
                  <span v-if="bIdx === 7" class="text-zinc-700 mx-0.5">|</span>
                </template>
              </div>

              <!-- ASCII B -->
              <div class="text-zinc-500 text-[10.5px] tracking-widest pl-2">
                {{ row.bytesB.map(toAscii).join('') }}
              </div>
            </div>
          </div>
        </template>

        <div v-else class="h-64 flex flex-col items-center justify-center text-zinc-600">
          <Layers class="w-8 h-8 mb-2 stroke-1" />
          <p>{{ t('md_empty_hint') }}</p>
        </div>
      </div>
    </div>
  </div>
</template>
