<script setup lang="ts">
import { ref, computed, onUnmounted, onDeactivated } from 'vue';
import { safeInvoke } from '../utils/ipc';
import { usePersistentState } from '../composables/usePersistentState';
import ProbeSelect from './common/ProbeSelect.vue';
import SwdClockSelect from './common/SwdClockSelect.vue';
import CpuFreqSelect from './common/CpuFreqSelect.vue';
import EmbeddedDebugPanel from './EmbeddedDebugPanel.vue';
import { t } from '../utils/i18n';

import {
  Play,
  Square,
  Activity,
  FolderOpen,
  FileCode,
  RefreshCw
} from '@lucide/vue';

// SWD Probe State (带有本地持久化记忆)
const selectedProbeId = usePersistentState<string>('hil_mcu_profiler_probe_id', '');
const swdFrequencyHz = usePersistentState<number>('hil_mcu_profiler_swd_freq', 10000000); // 10MHz default


// Function Execution Profiling Record
export interface FunctionProfileItem {
  id: number;
  name: string;
  category: string;
  address?: string;
  size?: number;
  callCount: number;
  lastUs: number;
  minUs: number;
  maxUs: number;
  avgUs: number;
  p95Us: number;
  cpuPercent: number;
  histogram: number[]; // 10 bins of execution time distribution
}

// Global Profiler Settings (带持久化记忆)
const cpuFreqMhz = usePersistentState<number>('hil_mcu_profiler_cpu_freq', 64);
const isProfiling = ref<boolean>(false);
const alertThresholdUs = usePersistentState<number>('hil_mcu_profiler_alert_us', 200);
const embeddedDebugOpen = ref(false);


// Firmware ELF / AXF Symbol Parsing State
const symbolFilePath = ref<string>('');
const isParsingSymbols = ref<boolean>(false);
const parseStatusMsg = ref<string>('');

async function handlePickSymbolFile() {
  try {
    const file: string | null = await safeInvoke('pick_firmware_file', {
      title: t('prof_pick_elf_title')
    });
    if (file) {
      symbolFilePath.value = file;
      await parseSymbolsFromFile(file);
    }
  } catch (err) {
    parseStatusMsg.value = t('prof_err_pick_file', { err: String(err) });
  }
}

async function parseSymbolsFromFile(path: string) {
  isParsingSymbols.value = true;
  parseStatusMsg.value = t('prof_status_parsing');
  try {
    const res: any = await safeInvoke('parse_firmware_functions', {
      filePath: path,
      maxResults: 200
    });

    if (res && res.functions && res.functions.length > 0) {
      // Store function ranges for PC trace address resolution
      functionRanges.value = res.functions.map((fn: any) => ({
        name: fn.name,
        start: fn.raw_address,
        end: fn.raw_address + (fn.size || 4),
        category: fn.category || 'App'
      }));

      // Replace with real parsed functions from firmware
      functionsList.value = res.functions.map((fn: any, idx: number) => {
        const baseUs = 0;
        return {
          id: idx + 1,
          name: fn.name,
          category: fn.category || 'App Code',
          address: fn.address,
          size: fn.size,
          callCount: 0,
          lastUs: baseUs,
          minUs: Number((baseUs * 0.7).toFixed(1)),
          maxUs: Number((baseUs * 3.5).toFixed(1)),
          avgUs: baseUs,
          p95Us: Number((baseUs * 1.8).toFixed(1)),
          cpuPercent: 0,
          histogram: []
        };
      });
      parseStatusMsg.value = t('prof_status_parsed', { count: res.functions.length, name: path.split(/[\/\\]/).pop() || '' });
    } else {
      parseStatusMsg.value = t('prof_status_no_syms');
    }
  } catch (err: any) {
    parseStatusMsg.value = t('prof_err_parse', { err: String(err) });
  } finally {
    isParsingSymbols.value = false;
  }
}

// Profiling functions list
const functionsList = ref<FunctionProfileItem[]>([]);

// Sub-view: 'profiler' (DWT Execution Time Table) vs 'pc_trace' (PC Statistical Trace Stream)
const activeSubView = ref<'profiler' | 'pc_trace'>('pc_trace');

// PC Trace Sampling Mode & Configuration (持久化记忆)
const traceMode = usePersistentState<'burst' | 'continuous'>('hil_mcu_profiler_trace_mode', 'continuous');
const traceDepth = usePersistentState<number>('hil_mcu_profiler_trace_depth', 500);
const maxBufferLimit = usePersistentState<number>('hil_mcu_profiler_max_buffer', 10000);
const isCustomBufferLimit = ref<boolean>(false);
const customBufferInput = ref<number>(maxBufferLimit.value);
const traceCaller = usePersistentState<boolean>('hil_mcu_profiler_trace_caller', false);
traceCaller.value = false;


const isSamplingPc = ref<boolean>(false);
const isContinuousRunning = ref<boolean>(false);
const pcSamplingError = ref<string>('');
const pcSampleRate = ref<number>(0);
const pcSampleDurationMs = ref<number>(0);
const totalCollectedSamplesCount = ref<number>(0); // 累计收集到的总样本数 (含因环形缓冲区滑动淘汰的数量)
const isLoopDetected = ref<boolean>(false);
const loopWarningMsg = ref<string>('');

export interface PcTraceLogItem {
  id: number;
  pcHex: string;
  pcRaw: number;
  lrHex?: string;
  funcName: string;
  callerName?: string;
  category: string;
}

const rawPcTraceList = ref<PcTraceLogItem[]>([]);
const hotspotMap = ref<Record<string, { count: number; name: string; category: string; addr: string; percent: number }>>({});
const hotspotList = computed(() => {
  const list = Object.values(hotspotMap.value);
  list.sort((a, b) => b.count - a.count);
  return list;
});

// Cache of raw parsed functions with address range for binary search
interface FunctionRange {
  name: string;
  start: number;
  end: number;
  category: string;
}
const functionRanges = ref<FunctionRange[]>([]);

function resolveFunctionByPc(pc: number): { name: string; category: string } {
  if (functionRanges.value.length === 0) {
    return { name: `0x${pc.toString(16).toUpperCase()}`, category: 'Unknown' };
  }
  for (const r of functionRanges.value) {
    if (pc >= r.start && pc < r.end) {
      return { name: r.name, category: r.category };
    }
  }
  return { name: `0x${pc.toString(16).toUpperCase()}`, category: 'Other/ROM' };
}

function handleBufferLimitChange(val: string | number) {
  if (val === 'custom') {
    isCustomBufferLimit.value = true;
  } else {
    isCustomBufferLimit.value = false;
    maxBufferLimit.value = Number(val);
  }
}

function handleCustomBufferApply() {
  if (customBufferInput.value && customBufferInput.value >= 100) {
    maxBufferLimit.value = Math.min(200000, Math.max(100, customBufferInput.value));
  }
}

// 统一分析整个当前缓冲区里的样本数据
function analyzeSamplesBuffer() {
  const samples = rawPcTraceList.value;
  const total = samples.length;
  if (total === 0) return;

  const stats: Record<string, { count: number; name: string; category: string; addr: string; percent: number }> = {};
  let consecutiveSame = 0;
  let maxConsecutive = 0;
  let lastPc = -1;

  for (const s of samples) {
    const pc = s.pcRaw;
    if (pc === lastPc) {
      consecutiveSame++;
      if (consecutiveSame > maxConsecutive) maxConsecutive = consecutiveSame;
    } else {
      consecutiveSame = 0;
      lastPc = pc;
    }

    if (!stats[s.funcName]) {
      stats[s.funcName] = {
        count: 0,
        name: s.funcName,
        category: s.category,
        addr: s.pcHex,
        percent: 0
      };
    }
    stats[s.funcName].count++;
  }

  // Calculate percentages
  for (const k in stats) {
    stats[k].percent = Number(((stats[k].count / Math.max(1, total)) * 100).toFixed(1));
  }

  hotspotMap.value = stats;

  // Update functionsList hit stats if symbols were loaded
  if (functionsList.value.length > 0) {
    for (const f of functionsList.value) {
      if (stats[f.name]) {
        f.callCount += stats[f.name].count;
        f.cpuPercent = stats[f.name].percent;
      }
    }
  }

  // Loop/Spinlock detection
  const top = Object.values(stats).sort((a, b) => b.count - a.count)[0];
  if (maxConsecutive >= 25 || (top && top.percent >= 80)) {
    isLoopDetected.value = true;
    loopWarningMsg.value = t('prof_warn_loop', { name: top?.name || 'Unknown', percent: top?.percent || 0, addr: top?.addr || '' });
  } else {
    isLoopDetected.value = false;
  }
}

let continuousTimer: any = null;
let continuousSamplingInFlight = false;
let sampleGlobalCounter = 0;

// 单次突发采样
async function runBurstSampling() {
  if (isSamplingPc.value) return;
  isSamplingPc.value = true;
  pcSamplingError.value = '';
  isLoopDetected.value = false;
  loopWarningMsg.value = '';

  try {
    const res: any = await safeInvoke('pyocd_sample_pc_trace', {
      count: traceDepth.value,
      traceCaller: traceCaller.value,
      probeId: selectedProbeId.value || null,
      targetOverride: null,
      frequency: swdFrequencyHz.value || 10000000
    });

    if (res && res.status === 'success' && res.samples) {
      pcSampleRate.value = res.samples_per_sec || 0;
      pcSampleDurationMs.value = res.duration_ms || 0;

      const items: PcTraceLogItem[] = [];
      sampleGlobalCounter = 0;

      for (const s of res.samples) {
        sampleGlobalCounter++;
        const pc = s.pc;
        const lr = s.lr;
        const resolved = resolveFunctionByPc(pc);
        const resolvedCaller = lr ? resolveFunctionByPc(lr & ~1).name : undefined;

        items.push({
          id: sampleGlobalCounter,
          pcHex: `0x${pc.toString(16).toUpperCase().padStart(8, '0')}`,
          pcRaw: pc,
          lrHex: lr ? `0x${lr.toString(16).toUpperCase().padStart(8, '0')}` : undefined,
          funcName: resolved.name,
          callerName: resolvedCaller,
          category: resolved.category
        });
      }

      totalCollectedSamplesCount.value = items.length;
      rawPcTraceList.value = items;
      analyzeSamplesBuffer();
    } else {
      pcSamplingError.value = res?.message || t('prof_err_pc_fail');
    }
  } catch (err: any) {
    pcSamplingError.value = t('prof_err_pc_exec', { err: String(err) });
  } finally {
    isSamplingPc.value = false;
  }
}

// 持久化写盘与黑匣子异常冻结配置 (记忆)
const isDiskPersistenceEnabled = usePersistentState<boolean>('hil_mcu_profiler_disk_persist', false);
const diskTraceFilePath = usePersistentState<string>('hil_mcu_profiler_disk_filepath', '');
const diskWrittenBytes = ref<number>(0);
const diskWriteError = ref<string>('');
const isAutoFreezeOnException = usePersistentState<boolean>('hil_mcu_profiler_auto_freeze', true);
isAutoFreezeOnException.value = false;
const isReplayMode = ref<boolean>(false); // 是否处于查看离线回放状态
const replayFileName = ref<string>('');


// 选择保存持久化 Trace 文件路径
async function handleChooseDiskTraceFile() {
  try {
    const chosen: any = await safeInvoke('pick_save_trace_file');
    if (chosen) {
      diskTraceFilePath.value = chosen;
      diskWrittenBytes.value = 0;
      diskWriteError.value = '';
    }
  } catch (err: any) {
    diskWriteError.value = t('prof_err_choose_path', { err: String(err) });
  }
}

// 加载离线 .hiltrace 文件进行复盘分析
async function handleLoadOfflineTraceFile() {
  try {
    const chosen: any = await safeInvoke('pick_open_trace_file');
    if (!chosen) return;
    
    // 读取二进制文件并反序列化
    const rawBytes: any = await safeInvoke('read_local_binary_file', { filePath: chosen });
    if (!rawBytes || !rawBytes.length) {
      pcSamplingError.value = t('prof_err_trace_empty');
      return;
    }

    const u8 = new Uint8Array(rawBytes);
    // 检查前4字节 Magic Header "HILT" (0x48, 0x49, 0x4C, 0x54)
    if (u8.length >= 4 && u8[0] === 0x48 && u8[1] === 0x49 && u8[2] === 0x4C && u8[3] === 0x54) {
      const view = new DataView(u8.buffer, u8.byteOffset, u8.byteLength);
      // Header: 16 bytes: [0..3 Magic] [4..7 Version] [8..11 TotalSamples] [12..15 Flags]
      let offset = 16;
      const loadedItems: PcTraceLogItem[] = [];
      let idx = 0;

      while (offset + 8 <= u8.length) {
        idx++;
        const pc = view.getUint32(offset, true);
        const lr = view.getUint32(offset + 4, true);
        offset += 8;

        const resolved = resolveFunctionByPc(pc);
        const resolvedCaller = (lr !== 0 && lr !== 0xFFFFFFFF) ? resolveFunctionByPc(lr & ~1).name : undefined;

        loadedItems.push({
          id: idx,
          pcHex: `0x${pc.toString(16).toUpperCase().padStart(8, '0')}`,
          pcRaw: pc,
          lrHex: (lr !== 0 && lr !== 0xFFFFFFFF) ? `0x${lr.toString(16).toUpperCase().padStart(8, '0')}` : undefined,
          funcName: resolved.name,
          callerName: resolvedCaller,
          category: resolved.category
        });
      }

      rawPcTraceList.value = loadedItems;
      totalCollectedSamplesCount.value = loadedItems.length;
      isReplayMode.value = true;
      replayFileName.value = chosen.split(/[\/\\]/).pop() || chosen;
      analyzeSamplesBuffer();
    } else {
      pcSamplingError.value = t('prof_err_trace_magic');
    }
  } catch (err: any) {
    pcSamplingError.value = t('prof_err_trace_load', { err: String(err) });
  }
}

function exitReplayMode() {
  isReplayMode.value = false;
  replayFileName.value = '';
  rawPcTraceList.value = [];
  hotspotMap.value = {};
}

// 连续采样步进 (按批次拉取并维护 Ring Buffer，若开启落盘则流式追加写入)
async function fetchContinuousBatch() {
  if (!isContinuousRunning.value || continuousSamplingInFlight) return;
  continuousSamplingInFlight = true;

  try {
    const batchCount = Math.min(traceDepth.value, 500);
    const res: any = await safeInvoke('pyocd_sample_pc_trace', {
      count: batchCount,
      traceCaller: traceCaller.value,
      probeId: selectedProbeId.value || null,
      targetOverride: null,
      frequency: swdFrequencyHz.value || 10000000
    });

    if (res && res.status === 'success' && res.samples) {
      pcSampleRate.value = res.samples_per_sec || 0;
      pcSampleDurationMs.value = res.duration_ms || 0;

      const newItems: PcTraceLogItem[] = [];
      // 准备二进制序列化缓冲（每帧 8 字节: 4B PC + 4B LR）
      const binPayload = new Uint8Array(res.samples.length * 8);
      const binView = new DataView(binPayload.buffer);

      for (let i = 0; i < res.samples.length; i++) {
        const s = res.samples[i];
        sampleGlobalCounter++;
        const pc = s.pc;
        const lr = s.lr || 0;
        const resolved = resolveFunctionByPc(pc);
        const resolvedCaller = s.lr ? resolveFunctionByPc(s.lr & ~1).name : undefined;

        // Binary frame
        binView.setUint32(i * 8, pc, true);
        binView.setUint32(i * 8 + 4, lr, true);

        newItems.push({
          id: sampleGlobalCounter,
          pcHex: `0x${pc.toString(16).toUpperCase().padStart(8, '0')}`,
          pcRaw: pc,
          lrHex: s.lr ? `0x${s.lr.toString(16).toUpperCase().padStart(8, '0')}` : undefined,
          funcName: resolved.name,
          callerName: resolvedCaller,
          category: resolved.category
        });
      }

      totalCollectedSamplesCount.value += newItems.length;

      // 若启用落盘且指定了文件路径，异步流式追加写盘
      if (isDiskPersistenceEnabled.value && diskTraceFilePath.value) {
        try {
          const newLen: any = await safeInvoke('append_bytes_to_file', {
            filePath: diskTraceFilePath.value,
            data: Array.from(binPayload)
          });
          if (typeof newLen === 'number') {
            diskWrittenBytes.value = newLen;
          }
        } catch (wErr: any) {
          diskWriteError.value = t('prof_err_disk_write', { err: String(wErr) });
        }
      }

      // 追加到内存环形缓冲区，根据 maxBufferLimit 截断
      const currentList = rawPcTraceList.value;
      const combined = currentList.concat(newItems);
      const limit = maxBufferLimit.value || 10000;
      if (combined.length > limit) {
        rawPcTraceList.value = combined.slice(combined.length - limit);
      } else {
        rawPcTraceList.value = combined;
      }

      // 异常现场自动冻结触发器 (HardFault / Exception / Crash)
      if (isAutoFreezeOnException.value && res.exception_detected) {
        isLoopDetected.value = true;
        loopWarningMsg.value = t('prof_warn_exception_freeze', { desc: res.exception_desc || t('prof_default_exc_desc') });
        // 自动停止采样并冻结分析现场
        toggleContinuousSampling();
        return;
      }
    } else if (res && res.message) {
      pcSamplingError.value = res.message;
    }
  } catch (err: any) {
    pcSamplingError.value = t('prof_err_cont_fail', { err: String(err) });
    isContinuousRunning.value = false;
    if (continuousTimer) clearInterval(continuousTimer);
    continuousTimer = null;
  } finally {
    continuousSamplingInFlight = false;
  }
}

// 启动或停止连续采样
async function toggleContinuousSampling() {
  if (isContinuousRunning.value) {
    // 停止采样并汇总分析
    isContinuousRunning.value = false;
    if (continuousTimer) {
      clearInterval(continuousTimer);
      continuousTimer = null;
    }
    analyzeSamplesBuffer();
  } else {
    // 启动采样
    isReplayMode.value = false;
    isContinuousRunning.value = true;
    pcSamplingError.value = '';
    isLoopDetected.value = false;
    loopWarningMsg.value = '';
    rawPcTraceList.value = [];
    totalCollectedSamplesCount.value = 0;
    sampleGlobalCounter = 0;
    hotspotMap.value = {};
    diskWriteError.value = '';

    // 若启用了写盘且尚未选择路径，自动分配默认日志文件
    if (isDiskPersistenceEnabled.value && !diskTraceFilePath.value) {
      const timestamp = Math.floor(Date.now() / 1000);
      diskTraceFilePath.value = `hil_trace_${timestamp}.hiltrace`;
    }

    // 若启用了写盘，写入 16 字节 Magic Header
    if (isDiskPersistenceEnabled.value && diskTraceFilePath.value) {
      const header = new Uint8Array(16);
      header[0] = 0x48; // 'H'
      header[1] = 0x49; // 'I'
      header[2] = 0x4C; // 'L'
      header[3] = 0x54; // 'T'
      const hView = new DataView(header.buffer);
      hView.setUint32(4, 1, true); // Version 1
      hView.setUint32(8, 0, true);
      hView.setUint32(12, traceCaller.value ? 1 : 0, true);
      try {
        await safeInvoke('save_bytes_to_file', {
          filePath: diskTraceFilePath.value,
          data: Array.from(header)
        });
        diskWrittenBytes.value = 16;
      } catch (err: any) {
        diskWriteError.value = t('prof_err_create_trace', { err: String(err) });
      }
    }

    fetchContinuousBatch();
    continuousTimer = setInterval(() => {
      fetchContinuousBatch();
    }, 150);
  }
}

function handleMainPcSamplingAction() {
  if (traceMode.value === 'burst') {
    runBurstSampling();
  } else {
    toggleContinuousSampling();
  }
}

// Active Selected function for detailed histogram view
const selectedFunctionId = ref<number>(1);
const selectedFunction = computed(() => {
  return functionsList.value.find(f => f.id === selectedFunctionId.value) || functionsList.value[0];
});

// Overall CPU Load


let timer: any = null;

// Start / Stop Hardware DWT Profiling
async function toggleProfiling() {
  parseStatusMsg.value = t('prof_msg_no_dwt_entry');
}

function resetStatistics() {
  for (const item of functionsList.value) {
    item.callCount = 0;
    item.maxUs = item.avgUs;
    item.minUs = item.avgUs;
  }
}

onDeactivated(() => {
  if (continuousTimer) {
    clearInterval(continuousTimer);
    continuousTimer = null;
  }
  if (isContinuousRunning.value) {
    isContinuousRunning.value = false;
    parseStatusMsg.value = t('prof_msg_paused_on_leave');
  }
});

onUnmounted(() => {
  if (timer) clearInterval(timer);
  if (continuousTimer) clearInterval(continuousTimer);
});
</script>

<template>
  <EmbeddedDebugPanel v-if="embeddedDebugOpen" @close="embeddedDebugOpen = false" />
  <div class="h-full flex flex-col bg-zinc-950 text-zinc-100 font-sans select-none overflow-hidden">
    <!-- Header Controls Toolbar -->
    <div class="bg-zinc-900 border-b border-zinc-800 p-3 flex items-center justify-between gap-3 shrink-0">
      <button @click="embeddedDebugOpen = true" class="px-2 py-1 bg-sky-900 rounded text-xs">{{ t('ca_btn_embedded') }}</button>
      <div class="flex items-center gap-2.5">
        <div class="p-1.5 rounded bg-amber-950/60 border border-amber-800/40 text-amber-400">
          <Activity class="w-4 h-4" />
        </div>
        <div>
          <span class="font-bold text-xs text-zinc-100 font-sans">{{ t('prof_title') }}</span>
          <p class="text-[10.5px] text-zinc-400 font-sans">
            {{ t('prof_subtitle') }}
          </p>
        </div>
      </div>

      <!-- Controls -->
      <div class="flex items-center gap-3">
        <!-- SWD Probe Selector & Clock -->
        <div class="flex items-center gap-1.5 bg-zinc-950 border border-zinc-800 rounded px-1.5 py-0.5">
          <ProbeSelect v-model="selectedProbeId" max-width="160px" />
          <span class="text-zinc-700">|</span>
          <SwdClockSelect v-model="swdFrequencyHz" />
        </div>

        <!-- CPU Frequency Input & Custom Input -->
        <CpuFreqSelect v-model="cpuFreqMhz" />

        <!-- Import ELF / AXF Symbol Button -->
        <div class="flex items-center gap-1.5">
          <button
            @click="handlePickSymbolFile"
            :disabled="isParsingSymbols"
            class="flex items-center gap-1 px-2.5 py-1 bg-zinc-900 hover:bg-zinc-800 text-purple-300 border border-purple-800/60 rounded text-xs transition-colors"
            :title="t('prof_btn_import_title')"
          >
            <FolderOpen class="w-3.5 h-3.5 text-purple-400" />
            <span>{{ isParsingSymbols ? t('prof_btn_parsing') : t('prof_btn_import') }}</span>
          </button>
        </div>

        <!-- Alert Threshold -->
        <div class="flex items-center gap-1.5 bg-zinc-950 border border-zinc-800 rounded px-2 py-1 text-xs font-mono">
          <span class="text-zinc-500">{{ t('prof_threshold_label') }}</span>
          <input
            type="number"
            v-model.number="alertThresholdUs"
            class="w-14 bg-transparent text-rose-400 font-bold outline-none"
          />
          <span class="text-zinc-500">µs</span>
        </div>

        <button
          @click="resetStatistics"
          class="px-2.5 py-1 bg-zinc-800 hover:bg-zinc-700 text-zinc-300 border border-zinc-700 rounded text-xs transition-colors"
        >
          {{ t('prof_btn_reset_stats') }}
        </button>

        <button
          @click="toggleProfiling"
          :disabled="true"
          :title="t('prof_btn_fn_unavail')"
          class="flex items-center gap-1.5 px-3 py-1.5 rounded text-xs font-semibold shadow-sm transition-all"
          :class="isProfiling ? 'bg-rose-600 hover:bg-rose-500 text-zinc-100 animate-pulse' : 'bg-emerald-600 hover:bg-emerald-500 text-zinc-950'"
        >
          <component :is="isProfiling ? Square : Play" class="w-3.5 h-3.5 fill-current" />
          <span>{{ t('prof_btn_fn_unavail') }}</span>
        </button>
      </div>
    </div>

    <!-- Firmware Symbol Parse Status Notice -->
    <div
      v-if="parseStatusMsg"
      class="bg-purple-950/40 border-b border-purple-800/50 px-4 py-1.5 text-xs text-purple-300 flex items-center justify-between"
    >
      <div class="flex items-center gap-2">
        <FileCode class="w-4 h-4 text-purple-400 shrink-0" />
        <span>{{ parseStatusMsg }}</span>
      </div>
      <button @click="parseStatusMsg = ''" class="text-zinc-500 hover:text-zinc-300 text-xs">✕</button>
    </div>

    <!-- Live Performance Dashboard Cards -->
    <div class="bg-zinc-900/40 border-b border-zinc-800 p-3 grid grid-cols-4 gap-3 shrink-0">
      <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
        <div class="text-[11px] text-zinc-400">{{ t('prof_card_cpu_load') }}</div>
        <div class="text-xl font-bold font-mono text-emerald-400 mt-1 flex items-baseline gap-2">
          <span>{{ t('prof_not_measured') }}</span>
          <span class="text-[10px] text-zinc-500 font-normal">{{ t('prof_based_on_mhz', { mhz: cpuFreqMhz }) }}</span>
        </div>
      </div>

      <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
        <div class="text-[11px] text-zinc-400">{{ t('prof_card_dwt_res') }}</div>
        <div class="text-xl font-bold font-mono text-cyan-400 mt-1">
          {{ (1000 / cpuFreqMhz).toFixed(1) }} ns
        </div>
      </div>

      <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
        <div class="text-[11px] text-zinc-400">{{ t('prof_card_active_fns') }}</div>
        <div class="text-xl font-bold font-mono text-amber-400 mt-1">
          {{ t('prof_symbols_count', { count: functionsList.length }) }}
        </div>
      </div>

      <div class="p-3 bg-zinc-900 border border-zinc-800 rounded-lg">
        <div class="text-[11px] text-zinc-400">{{ t('prof_card_jitter') }}</div>
        <div class="text-xl font-bold font-mono text-rose-400 mt-1 flex items-baseline gap-1.5">
          <span>{{ t('prof_not_measured') }}</span>
          <span class="text-[10px] text-zinc-500 font-normal">&gt;{{ alertThresholdUs }}µs</span>
        </div>
      </div>
    </div>

    <!-- View Sub-tabs Switcher Bar -->
    <div class="bg-zinc-900 border-b border-zinc-800 px-4 py-1.5 flex items-center justify-between gap-4 text-xs">
      <div class="flex items-center gap-1 bg-zinc-950 p-0.5 rounded border border-zinc-800">
        <button
          @click="activeSubView = 'pc_trace'"
          class="flex items-center gap-1.5 px-3 py-1 rounded transition-all font-semibold"
          :class="activeSubView === 'pc_trace' ? 'bg-amber-950 text-amber-300 border border-amber-800/80 shadow-xs' : 'text-zinc-400 hover:text-zinc-200'"
        >
          <Activity class="w-3.5 h-3.5 text-amber-400" />
          <span>{{ t('prof_tab_pc_trace') }}</span>
        </button>
        <button
          @click="activeSubView = 'profiler'"
          class="flex items-center gap-1.5 px-3 py-1 rounded transition-all font-semibold"
          :class="activeSubView === 'profiler' ? 'bg-cyan-950 text-cyan-300 border border-cyan-800/80 shadow-xs' : 'text-zinc-400 hover:text-zinc-200'"
        >
          <Gauge class="w-3.5 h-3.5 text-cyan-400" />
          <span>{{ t('prof_tab_dwt') }}</span>
        </button>
      </div>

      <!-- Quick PC Trace Controls -->
      <div v-if="activeSubView === 'pc_trace'" class="flex items-center gap-2.5">
        <!-- Mode Switch: Burst vs Continuous -->
        <div class="flex items-center gap-1 bg-zinc-950 border border-zinc-800 rounded px-1.5 py-0.5">
          <span class="text-zinc-500 text-[11px]">{{ t('prof_mode_label') }}</span>
          <select
            v-model="traceMode"
            :disabled="isContinuousRunning"
            class="bg-transparent text-amber-300 font-bold text-xs outline-none cursor-pointer"
            :title="t('prof_mode_title')"
          >
            <option value="continuous">{{ t('prof_mode_cont') }}</option>
            <option value="burst">{{ t('prof_mode_burst') }}</option>
          </select>
        </div>

        <!-- Buffer Limit (Ring Buffer Size) -->
        <div v-if="traceMode === 'continuous'" class="flex items-center gap-1 bg-zinc-950 border border-zinc-800 rounded px-1.5 py-0.5">
          <span class="text-zinc-500 text-[11px]" :title="t('prof_ring_limit_title')">{{ t('prof_ring_limit_label') }}</span>
          <select
            :value="isCustomBufferLimit ? 'custom' : maxBufferLimit"
            @change="(e: any) => handleBufferLimitChange(e.target.value)"
            :disabled="isContinuousRunning"
            class="bg-transparent text-cyan-300 text-xs font-mono outline-none cursor-pointer"
          >
            <option :value="2000">{{ t('prof_pts_2k') }}</option>
            <option :value="5000">{{ t('prof_pts_5k') }}</option>
            <option :value="10000">{{ t('prof_pts_10k') }}</option>
            <option :value="30000">{{ t('prof_pts_30k') }}</option>
            <option :value="50000">{{ t('prof_pts_50k') }}</option>
            <option value="custom">{{ t('prof_pts_custom') }}</option>
          </select>
          <input
            v-if="isCustomBufferLimit"
            v-model.number="customBufferInput"
            type="number"
            :disabled="isContinuousRunning"
            :placeholder="t('prof_pts_placeholder')"
            @keyup.enter="handleCustomBufferApply"
            @blur="handleCustomBufferApply"
            class="w-16 bg-zinc-900 border border-cyan-500/80 rounded px-1 text-cyan-300 font-bold text-xs outline-none text-center"
            :title="t('prof_pts_custom_title')"
          />
        </div>

        <!-- Trace Depth / Batch Size -->
        <div v-if="traceMode === 'burst'" class="flex items-center gap-1 bg-zinc-950 border border-zinc-800 rounded px-1.5 py-0.5">
          <span class="text-zinc-500 text-[11px]">{{ t('prof_depth_label') }}</span>
          <select
            v-model.number="traceDepth"
            class="bg-transparent text-zinc-200 font-mono outline-none text-xs"
          >
            <option :value="100">{{ t('prof_depth_100') }}</option>
            <option :value="500">{{ t('prof_depth_500') }}</option>
            <option :value="1000">{{ t('prof_depth_1000') }}</option>
            <option :value="2000">{{ t('prof_depth_2000') }}</option>
          </select>
        </div>

        <!-- Fast PC Only vs PC + Caller -->
        <label class="flex items-center gap-1.5 text-zinc-300 cursor-pointer text-xs" :title="t('prof_lr_title')">
          <input type="checkbox" v-model="traceCaller" disabled :title="t('prof_lr_title')" class="accent-amber-500 rounded cursor-pointer" />
          <span>{{ t('prof_lr_label') }}</span>
        </label>

        <!-- Stream to Disk Toggle -->
        <div class="flex items-center gap-1.5 pl-1 border-l border-zinc-800">
          <label class="flex items-center gap-1.5 text-xs cursor-pointer" :class="isDiskPersistenceEnabled ? 'text-amber-300 font-semibold' : 'text-zinc-400'" :title="t('prof_disk_title')">
            <input type="checkbox" v-model="isDiskPersistenceEnabled" :disabled="isContinuousRunning" class="accent-amber-500 rounded cursor-pointer" />
            <span>{{ t('prof_disk_label') }}</span>
          </label>
          <button
            v-if="isDiskPersistenceEnabled"
            @click="handleChooseDiskTraceFile"
            :disabled="isContinuousRunning"
            class="px-1.5 py-0.5 rounded bg-zinc-800 hover:bg-zinc-700 text-zinc-300 border border-zinc-700 text-[11px]"
          >
            {{ diskTraceFilePath ? t('prof_disk_path_set') : t('prof_disk_path_pick') }}
          </button>
        </div>

        <!-- Auto-Freeze on Exception Toggle -->
        <label class="flex items-center gap-1.5 text-xs text-rose-300 cursor-pointer" :title="t('prof_freeze_title')">
          <input type="checkbox" v-model="isAutoFreezeOnException" disabled :title="t('prof_freeze_title')" class="accent-rose-500 rounded cursor-pointer" />
          <span>{{ t('prof_freeze_label') }}</span>
        </label>

        <!-- Load Offline Trace File -->
        <button
          @click="handleLoadOfflineTraceFile"
          :disabled="isContinuousRunning"
          class="flex items-center gap-1 px-2 py-1 rounded bg-zinc-900 hover:bg-zinc-800 text-purple-300 border border-purple-800/60 text-xs transition-colors"
          :title="t('prof_open_offline_title')"
        >
          <FolderOpen class="w-3.5 h-3.5 text-purple-400" />
          <span>{{ t('prof_open_offline') }}</span>
        </button>

        <!-- Main Trigger Button -->
        <button
          @click="handleMainPcSamplingAction"
          :disabled="isSamplingPc && traceMode === 'burst'"
          class="flex items-center gap-1.5 px-3 py-1 rounded text-xs font-semibold transition-all shadow-xs"
          :class="isContinuousRunning ? 'bg-rose-600 hover:bg-rose-500 text-zinc-100 animate-pulse' : 'bg-amber-600 hover:bg-amber-500 text-zinc-950 disabled:opacity-50'"
        >
          <component :is="isContinuousRunning ? Square : isSamplingPc ? RefreshCw : Play" class="w-3.5 h-3.5" :class="{ 'animate-spin': isSamplingPc && traceMode === 'burst', 'fill-current': isContinuousRunning }" />
          <span>
            {{ isContinuousRunning ? t('prof_btn_stop_cont') : (traceMode === 'burst' ? (isSamplingPc ? t('prof_btn_burst_busy') : t('prof_btn_burst_start')) : t('prof_btn_cont_start')) }}
          </span>
        </button>
      </div>
    </div>

    <!-- Replay Mode Banner -->
    <div
      v-if="isReplayMode"
      class="bg-purple-950/70 border-b border-purple-800 text-purple-200 px-4 py-1.5 text-xs flex items-center justify-between font-mono"
    >
      <div class="flex items-center gap-2">
        <span>{{ t('prof_replay_banner') }}</span>
        <span class="font-bold text-amber-300">{{ replayFileName }}</span>
        <span>{{ t('prof_replay_frames', { count: rawPcTraceList.length }) }}</span>
      </div>
      <button @click="exitReplayMode" class="px-2 py-0.5 rounded bg-purple-900 hover:bg-purple-800 text-purple-100 text-xs border border-purple-700">
        {{ t('prof_btn_exit_replay') }}
      </button>
    </div>

    <!-- Disk Write Error Alert -->
    <div
      v-if="diskWriteError"
      class="bg-rose-950/50 border-b border-rose-800 text-rose-300 px-4 py-1 text-xs flex items-center justify-between font-mono"
    >
      <span>{{ diskWriteError }}</span>
      <button @click="diskWriteError = ''" class="text-rose-400 hover:text-rose-200">✕</button>
    </div>

    <!-- Spinlock / Loop Warning Alert -->
    <div
      v-if="isLoopDetected"
      class="bg-rose-950/70 border-b border-rose-800 text-rose-300 px-4 py-2 text-xs flex items-center justify-between font-mono animate-pulse"
    >
      <div class="flex items-center gap-2">
        <span class="text-base">🚨</span>
        <span class="font-bold">{{ loopWarningMsg }}</span>
      </div>
      <button @click="isLoopDetected = false" class="text-rose-400 hover:text-rose-200">✕</button>
    </div>

    <!-- Error Alert -->
    <div
      v-if="pcSamplingError"
      class="bg-rose-950/50 border-b border-rose-800 text-rose-300 px-4 py-1.5 text-xs flex items-center justify-between font-mono"
    >
      <span>{{ pcSamplingError }}</span>
      <button @click="pcSamplingError = ''" class="text-rose-400 hover:text-rose-200">✕</button>
    </div>

    <!-- PC Trace View (activeSubView === 'pc_trace') -->
    <div v-if="activeSubView === 'pc_trace'" class="flex-1 flex overflow-hidden">
      <!-- Left: Hotspot Functions Ranking -->
      <div class="w-96 border-r border-zinc-800 flex flex-col bg-zinc-950/60 overflow-hidden shrink-0">
        <div class="p-2.5 bg-zinc-900 border-b border-zinc-800 flex items-center justify-between text-xs font-mono">
          <span class="font-bold text-amber-400">{{ t('prof_hotspots_title') }}</span>
          <span class="text-[10px] text-zinc-500">{{ t('prof_hotspots_count', { count: hotspotList.length }) }}</span>
        </div>

        <div class="flex-1 overflow-y-auto p-2 space-y-2">
          <div v-if="hotspotList.length === 0" class="h-full flex flex-col items-center justify-center text-zinc-600 text-xs p-6 text-center">
            <span>{{ t('prof_no_samples') }}</span>
            <span class="text-[11px] text-zinc-500 mt-1">{{ t('prof_no_samples_hint') }}</span>
          </div>

          <div
            v-for="h in hotspotList"
            :key="h.name"
            class="p-2.5 rounded-lg border border-zinc-800 bg-zinc-900/60 hover:bg-zinc-850 transition"
          >
            <div class="flex items-center justify-between text-xs mb-1">
              <span class="font-bold text-zinc-200 truncate font-mono max-w-[200px]" :title="h.name">{{ h.name }}</span>
              <span class="font-bold font-mono text-amber-400">{{ h.percent }}%</span>
            </div>
            <!-- Progress Bar -->
            <div class="w-full bg-zinc-950 rounded-full h-1.5 overflow-hidden mb-1.5 border border-zinc-800">
              <div
                class="h-full rounded-full transition-all"
                :class="h.percent > 50 ? 'bg-rose-500' : h.percent > 20 ? 'bg-amber-400' : 'bg-cyan-500'"
                :style="{ width: `${h.percent}%` }"
              ></div>
            </div>
            <div class="flex items-center justify-between text-[10px] text-zinc-500 font-mono">
              <span>{{ t('prof_addr_label', { addr: h.addr }) }}</span>
              <span>{{ t('prof_hits_label', { count: h.count }) }}</span>
            </div>
          </div>
        </div>
      </div>

      <!-- Right: Detailed PC Waterfall Stream / Caller -->
      <div class="flex-1 flex flex-col overflow-hidden bg-zinc-950">
        <div class="p-2.5 bg-zinc-900 border-b border-zinc-800 flex items-center justify-between text-xs font-mono">
          <div class="flex items-center gap-3">
            <span class="font-bold text-zinc-200">{{ t('prof_raw_stream_title') }}</span>
            <span v-if="pcSampleRate > 0" class="text-[10px] text-emerald-400">
              {{ t('prof_rate_info', { rate: pcSampleRate, ms: pcSampleDurationMs }) }}
            </span>
          </div>
          <div class="flex items-center gap-2 text-[10px] text-zinc-400">
            <span v-if="isDiskPersistenceEnabled && diskWrittenBytes > 0" class="text-emerald-400 font-mono">
              {{ t('prof_disk_written', { mb: (diskWrittenBytes / (1024 * 1024)).toFixed(2) }) }}
            </span>
            <span v-if="isContinuousRunning" class="text-amber-400 flex items-center gap-1">
              <span class="w-2 h-2 rounded-full bg-rose-500 animate-ping"></span>
              {{ t('prof_sampling_count', { count: totalCollectedSamplesCount }) }}
            </span>
            <span>{{ t('prof_buffer_status', { curr: rawPcTraceList.length, max: maxBufferLimit }) }}</span>
          </div>
        </div>

        <div class="flex-1 overflow-y-auto font-mono text-xs p-2">
          <div v-if="rawPcTraceList.length === 0" class="h-full flex items-center justify-center text-zinc-600 text-xs">
            {{ t('prof_no_raw_samples') }}
          </div>
          <table v-else class="w-full text-left border-collapse">
            <thead class="text-zinc-500 text-[10.5px] border-b border-zinc-800 sticky top-0 bg-zinc-950">
              <tr>
                <th class="p-1.5 w-14">#</th>
                <th class="p-1.5 w-28">{{ t('prof_col_pc') }}</th>
                <th class="p-1.5">{{ t('prof_col_fn') }}</th>
                <th v-if="traceCaller" class="p-1.5 w-28">{{ t('prof_col_lr') }}</th>
                <th v-if="traceCaller" class="p-1.5">{{ t('prof_col_caller') }}</th>
                <th class="p-1.5 w-20">{{ t('prof_col_cat') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="item in rawPcTraceList"
                :key="item.id"
                class="hover:bg-zinc-900 border-b border-zinc-800/40 text-[11px]"
              >
                <td class="p-1.5 text-zinc-600">{{ item.id }}</td>
                <td class="p-1.5 text-cyan-400 font-bold">{{ item.pcHex }}</td>
                <td class="p-1.5 text-zinc-200 font-semibold">{{ item.funcName }}</td>
                <td v-if="traceCaller" class="p-1.5 text-amber-400">{{ item.lrHex || 'N/A' }}</td>
                <td v-if="traceCaller" class="p-1.5 text-purple-300">{{ item.callerName || 'Top / ISR' }}</td>
                <td class="p-1.5">
                  <span class="text-[9px] px-1.5 py-0.2 rounded border bg-zinc-900 border-zinc-800 text-zinc-400">
                    {{ item.category }}
                  </span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </div>

    <!-- Main Workspace (Functions Table + Histogram Chart) (activeSubView === 'profiler') -->
    <div v-if="activeSubView === 'profiler'" class="flex-1 flex overflow-hidden">
      <!-- Left: Function Performance Table -->
      <div class="flex-1 flex flex-col border-r border-zinc-800 overflow-hidden">
        <div class="p-2.5 bg-zinc-900 border-b border-zinc-800 flex items-center justify-between text-xs">
          <span class="font-bold text-zinc-200">{{ t('prof_dwt_list_title') }}</span>
          <span class="text-[11px] text-zinc-500">{{ t('prof_dwt_list_hint') }}</span>
        </div>

        <div class="flex-1 overflow-y-auto">
          <table class="w-full text-left text-xs border-collapse">
            <thead class="bg-zinc-900/90 text-zinc-400 text-[11px] font-mono sticky top-0 border-b border-zinc-800 select-none">
              <tr>
                <th class="p-2">{{ t('prof_dwt_col_fn') }}</th>
                <th class="p-2">{{ t('prof_col_cat') }}</th>
                <th class="p-2 text-right">{{ t('prof_dwt_col_calls') }}</th>
                <th class="p-2 text-right">{{ t('prof_dwt_col_curr') }}</th>
                <th class="p-2 text-right">{{ t('prof_dwt_col_min') }}</th>
                <th class="p-2 text-right">{{ t('prof_dwt_col_max') }}</th>
                <th class="p-2 text-right">{{ t('prof_dwt_col_avg') }}</th>
                <th class="p-2 text-right">P95 (µs)</th>
                <th class="p-2 text-right w-24">{{ t('prof_dwt_col_cpu') }}</th>
              </tr>
            </thead>
            <tbody class="font-mono text-[11.5px] divide-y divide-zinc-900">
              <tr
                v-for="item in functionsList"
                :key="item.id"
                @click="selectedFunctionId = item.id"
                class="hover:bg-zinc-800/60 cursor-pointer transition-colors"
                :class="selectedFunctionId === item.id ? 'bg-amber-950/30 text-amber-200' : ''"
              >
                <td class="p-2 font-sans font-semibold text-zinc-200 flex items-center gap-1.5">
                  <span
                    v-if="item.maxUs > alertThresholdUs"
                    class="w-1.5 h-1.5 rounded-full bg-rose-500 animate-ping"
                    :title="t('prof_dwt_jitter_title')"
                  ></span>
                  <span>{{ item.name }}</span>
                </td>
                <td class="p-2 text-zinc-400 font-sans">
                  <span class="px-1.5 py-0.5 rounded text-[10px] bg-zinc-800 text-zinc-400 border border-zinc-700/60">
                    {{ item.category }}
                  </span>
                </td>
                <td class="p-2 text-right text-zinc-400">—</td>
                <td class="p-2 text-right text-cyan-400">—</td>
                <td class="p-2 text-right text-zinc-500">—</td>
                <td class="p-2 text-right" :class="item.maxUs > alertThresholdUs ? 'text-rose-400 font-bold' : 'text-zinc-200'">
                  —
                </td>
                <td class="p-2 text-right text-zinc-300">—</td>
                <td class="p-2 text-right text-amber-400">—</td>
                <td class="p-2 text-right">
                  <div class="flex items-center justify-end gap-1.5">
                    <div class="w-12 bg-zinc-800 h-1.5 rounded-full overflow-hidden">
                      <div class="bg-emerald-500 h-full" :style="{ width: `${Math.min(100, item.cpuPercent)}%` }"></div>
                    </div>
                    <span class="text-zinc-400 text-[10.5px] w-8 text-right">—%</span>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <!-- Right: Detailed Histogram & Distribution Panel -->
      <div v-if="selectedFunction" class="w-80 border-l border-zinc-800 bg-zinc-900/40 p-4 flex flex-col shrink-0 text-xs overflow-y-auto">
        <div class="font-bold text-xs text-zinc-200 pb-2 border-b border-zinc-800 flex items-center justify-between">
          <span>{{ t('prof_hist_title') }}</span>
          <span class="text-amber-400 font-mono">{{ selectedFunction.name }}</span>
        </div>

        <!-- Metric Details -->
        <div class="grid grid-cols-2 gap-2 my-3 font-mono text-[11px]">
          <div class="p-2 bg-zinc-900 border border-zinc-800 rounded">
            <span class="text-zinc-500 block text-[10px]">{{ t('prof_hist_min') }}</span>
            <span class="text-emerald-400 font-bold text-sm">— µs</span>
          </div>
          <div class="p-2 bg-zinc-900 border border-zinc-800 rounded">
            <span class="text-zinc-500 block text-[10px]">{{ t('prof_hist_max') }}</span>
            <span class="text-rose-400 font-bold text-sm">— µs</span>
          </div>
          <div class="p-2 bg-zinc-900 border border-zinc-800 rounded">
            <span class="text-zinc-500 block text-[10px]">{{ t('prof_hist_avg') }}</span>
            <span class="text-cyan-400 font-bold text-sm">— µs</span>
          </div>
          <div class="p-2 bg-zinc-900 border border-zinc-800 rounded">
            <span class="text-zinc-500 block text-[10px]">{{ t('prof_hist_p95') }}</span>
            <span class="text-amber-400 font-bold text-sm">— µs</span>
          </div>
        </div>

        <!-- Histogram Bars Visualization -->
        <div class="flex-1 flex flex-col justify-end pt-4 border-t border-zinc-800">
          <div class="text-[11px] text-zinc-400 font-sans mb-3 flex items-center justify-between">
            <span>{{ t('prof_hist_dist') }}</span>
            <span class="text-zinc-500 font-mono text-[10px]">{{ t('prof_hist_bins') }}</span>
          </div>

          <div class="h-44 flex items-end gap-1.5 bg-zinc-950 p-2.5 rounded-lg border border-zinc-800/80">
            <div
              v-for="(count, bIdx) in selectedFunction.histogram"
              :key="bIdx"
              class="flex-1 flex flex-col items-center justify-end h-full group relative"
            >
              <!-- Bar -->
              <div
                class="w-full bg-cyan-600/70 hover:bg-cyan-400 rounded-t transition-all"
                :style="{ height: `${Math.max(4, (count / Math.max(...selectedFunction.histogram)) * 100)}%` }"
              ></div>

              <!-- Tooltip -->
              <div class="opacity-0 group-hover:opacity-100 absolute -top-8 bg-zinc-800 text-zinc-200 text-[10px] px-1.5 py-0.5 rounded shadow pointer-events-none transition-opacity font-mono z-10 whitespace-nowrap">
                {{ t('prof_hist_count_unit', { count }) }}
              </div>
            </div>
          </div>

          <div class="flex justify-between text-[10px] font-mono text-zinc-500 mt-1">
            <span>—µs</span>
            <span>—µs</span>
            <span>—µs</span>
          </div>
        </div>

        <!-- Optimization Suggestion -->
        <div class="mt-4 p-2.5 bg-zinc-900 border border-zinc-800 rounded-lg text-[11px] text-zinc-400 leading-relaxed font-sans">
          <span class="text-amber-400 font-semibold block mb-0.5">{{ t('prof_opt_title') }}</span>
          <span v-if="selectedFunction.maxUs > alertThresholdUs">
            {{ t('prof_opt_over_thresh', { us: alertThresholdUs }) }}
          </span>
          <span v-else>
            {{ t('prof_opt_no_data') }}
          </span>
        </div>
      </div>
    </div>
  </div>
</template>
