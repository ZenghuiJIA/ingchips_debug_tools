<script setup lang="ts">
defineOptions({ name: 'AiCopilot' });
import { ref, onMounted, nextTick } from 'vue';
import { safeInvoke } from '../utils/ipc';
import { parseHardwareIntent } from '../utils/hardwareContracts';
import { t } from '../utils/i18n';
import type { ChatMessage } from '../types';
import {
  Send,
  Wrench,
  CheckCircle2,
  AlertCircle,
  Sparkles,
  RefreshCw,
  Cpu,
  Zap,
  RotateCcw,
  Copy,
  Check,
  Binary,
  Radio,
  Terminal,
  Layers
} from '@lucide/vue';

const messages = ref<ChatMessage[]>([]);
const userInput = ref<string>('');
const isThinking = ref<boolean>(false);
const chatContainer = ref<HTMLElement | null>(null);
const copiedId = ref<string | null>(null);

function copyMessage(id: string, text: string) {
  navigator.clipboard.writeText(text);
  copiedId.value = id;
  setTimeout(() => {
    if (copiedId.value === id) {
      copiedId.value = null;
    }
  }, 2000);
}

function scrollToBottom() {
  nextTick(() => {
    if (chatContainer.value) {
      chatContainer.value.scrollTop = chatContainer.value.scrollHeight;
    }
  });
}

function addMessage(role: 'user' | 'assistant' | 'tool', content: string, tool_call?: any) {
  const msg: ChatMessage = {
    id: Date.now().toString() + Math.random().toString(),
    role,
    content,
    tool_call,
    timestamp: new Date().toTimeString().split(' ')[0]
  };
  messages.value.push(msg);
  scrollToBottom();
}

async function handleSendMessage(customPrompt?: string) {
  const prompt = customPrompt || userInput.value;
  if (!prompt.trim() || isThinking.value) return;

  addMessage('user', prompt);
  if (!customPrompt) userInput.value = '';

  isThinking.value = true;

  try {
    // Check if query matches hardware actions for direct MCP tool execution
    const intent = parseHardwareIntent(prompt);
    if (!intent) {
      addMessage('assistant', t('ai_msg_no_hw_exec'));
      return;
    }
    let probeId: string | null = null;
    let portName: string | null = null;
    if (['fault', 'read', 'write', 'read_core_registers', 'reset_target_swd'].includes(intent.action)) {
      const probes = await safeInvoke<any[]>('pyocd_list_probes');
      if (probes.length !== 1) throw new Error(t('ai_err_single_probe'));
      probeId = probes[0].unique_id;
    }
    if (intent.action === 'reset' || intent.action === 'boot') {
      const ports = await safeInvoke<string[]>('list_active_serial_sessions');
      if (ports.length !== 1) throw new Error(t('ai_err_single_port'));
      portName = ports[0];
    }

    if (intent.action === 'fault') {
      // Execute diagnose_hardfault tool
      addMessage('assistant', t('ai_msg_calling_hf'), {
        name: 'diagnose_hardfault',
        arguments: { target_override: 'cortex_m' },
        status: 'running'
      });

      const res: any = await safeInvoke('pyocd_diagnose_hardfault', {
        probeId,
        targetOverride: 'cortex_m'
      });

      // Update tool card to success
      messages.value[messages.value.length - 1].tool_call = {
        name: 'diagnose_hardfault',
        arguments: { target_override: 'cortex_m' },
        result: res.raw_dump,
        status: 'success'
      };

      // Formulate detailed AI analysis
      let aiAnalysis = t('ai_hf_report_header');
      aiAnalysis += t('ai_hf_pc', { val: res.raw_dump?.core_registers?.PC || 'N/A' });
      aiAnalysis += t('ai_hf_lr', { val: res.raw_dump?.core_registers?.LR || 'N/A' });
      aiAnalysis += t('ai_hf_msp', { val: res.raw_dump?.core_registers?.MSP || 'N/A' });

      const flags = res.raw_dump?.cfsr_decoded?.flags || [];
      if (flags.length > 0) {
        aiAnalysis += t('ai_hf_flags_hdr');
        for (const f of flags) {
          aiAnalysis += `- \`${f}\`\n`;
        }
      }

      if (res.recommendations && res.recommendations.length > 0) {
        aiAnalysis += t('ai_hf_recs_hdr');
        for (const r of res.recommendations) {
          aiAnalysis += `1. ${r}\n`;
        }
      } else {
        aiAnalysis += t('ai_hf_healthy');
      }

      addMessage('assistant', aiAnalysis);

    } else if (intent.action === 'reset') {
      // Execute hardware reset tool
      addMessage('assistant', t('ai_msg_calling_reset'), {
        name: 'hardware_serial_control',
        arguments: { action: 'normal_reset' },
        status: 'running'
      });

      await safeInvoke('execute_reset_sequence', { seqType: 'normal_reset', portName });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'hardware_serial_control',
        arguments: { action: 'normal_reset' },
        result: { status: 'success', duration_ms: 100 },
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_reset_done'));

    } else if (intent.action === 'probes') {
      addMessage('assistant', t('ai_msg_scanning_probes'), {
        name: 'list_probes',
        arguments: {},
        status: 'running'
      });

      const probes: any = await safeInvoke('pyocd_list_probes');

      messages.value[messages.value.length - 1].tool_call = {
        name: 'list_probes',
        arguments: {},
        result: probes,
        status: 'success'
      };

      if (probes.length > 0) {
        addMessage('assistant', t('ai_msg_probes_found', { count: probes.length, desc: probes[0].description, id: probes[0].unique_id }));
      } else {
        addMessage('assistant', t('ai_msg_no_probes'));
      }

    } else if (intent.action === 'boot') {
      addMessage('assistant', t('ai_msg_calling_boot'), {
        name: 'hardware_serial_control',
        arguments: { action: 'bootloader_reset' },
        status: 'running'
      });

      await safeInvoke('execute_reset_sequence', { seqType: 'bootloader_reset', portName });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'hardware_serial_control',
        arguments: { action: 'bootloader_reset' },
        result: { status: 'success', delay_ms: 500 },
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_boot_done'));

    } else if (intent.action === 'read') {
      // Parse address if specified
      const targetAddr = intent.address!;
      const count = 16;

      addMessage('assistant', t('ai_msg_reading_mem', { addr: targetAddr }), {
        name: 'read_memory',
        arguments: { address: targetAddr, count, target_override: 'cortex_m' },
        status: 'running'
      });

      const res: any = await safeInvoke('pyocd_read_memory', {
        address: targetAddr,
        count,
        probeId,
        targetOverride: 'cortex_m'
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'read_memory',
        arguments: { address: targetAddr, count },
        result: res,
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_read_mem_done', { addr: res.address || targetAddr, hex: res.hex_dump || 'N/A', bytes: res.bytes?.join(', ') || '' }));

    } else if (intent.action === 'write') {
      const targetAddr = intent.address!;
      const valStr = intent.value!;

      addMessage('assistant', t('ai_msg_writing_mem', { addr: targetAddr, val: valStr }), {
        name: 'write_memory',
        arguments: { address: targetAddr, value: valStr, target_override: 'cortex_m' },
        status: 'running'
      });

      const res: any = await safeInvoke('pyocd_write_memory', {
        address: targetAddr,
        value: valStr,
        probeId,
        targetOverride: 'cortex_m'
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'write_memory',
        arguments: { address: targetAddr, value: valStr },
        result: res,
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_write_mem_done', { addr: res.address || targetAddr, val: res.value || valStr, status: res.status || 'ok' }));

    } else if (intent.action === 'list_serial_ports') {
      addMessage('assistant', t('ai_msg_scanning_serial'), {
        name: 'list_serial_ports',
        arguments: {},
        status: 'running'
      });

      const ports: any = await safeInvoke('list_serial_ports');

      messages.value[messages.value.length - 1].tool_call = {
        name: 'list_serial_ports',
        arguments: {},
        result: ports,
        status: 'success'
      };

      if (ports && ports.length > 0) {
        let msg = t('ai_msg_serial_found', { count: ports.length });
        for (const p of ports) {
          const dap = p.is_daplink ? t('ai_msg_daplink_vcp') : '';
          const desc = p.usb_info?.description ? ` - ${p.usb_info.description}` : '';
          msg += `- **${p.port_name}**${dap}${desc}\n`;
        }
        addMessage('assistant', msg);
      } else {
        addMessage('assistant', t('ai_msg_no_serial'));
      }

    } else if (intent.action === 'read_serial_data') {
      const activeSessions = await safeInvoke<string[]>('list_active_serial_sessions');
      if (!activeSessions || activeSessions.length === 0) {
        addMessage('assistant', t('ai_msg_no_serial_sess'));
        return;
      }
      const targetPort = intent.port || activeSessions[0];

      addMessage('assistant', t('ai_msg_reading_serial', { port: targetPort }), {
        name: 'read_serial_data',
        arguments: { port_name: targetPort, max_bytes: 50 },
        status: 'running'
      });

      const page: any = await safeInvoke('serial_capture_read', {
        portName: targetPort,
        after: 0,
        limit: 50
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'read_serial_data',
        arguments: { port_name: targetPort },
        result: page,
        status: 'success'
      };

      const events = page?.events || [];
      const rxEvents = events.filter((e: any) => e.direction === 'rx');
      if (rxEvents.length > 0) {
        const lastFew = rxEvents.slice(-10);
        let snippet = lastFew.map((e: any) => `[+${Math.round(e.elapsed_ms)}ms] ${e.data}`).join('\n');
        addMessage('assistant', t('ai_msg_read_serial_done', { port: targetPort, count: rxEvents.length, snippet }));
      } else if (events.length > 0) {
        addMessage('assistant', t('ai_msg_serial_no_rx', { port: targetPort, count: events.length }));
      } else {
        addMessage('assistant', t('ai_msg_serial_empty', { port: targetPort }));
      }

    } else if (intent.action === 'send_serial_data') {
      const activeSessions = await safeInvoke<string[]>('list_active_serial_sessions');
      if (!activeSessions || activeSessions.length === 0) {
        addMessage('assistant', t('ai_msg_no_serial_send'));
        return;
      }
      const targetPort = intent.port || activeSessions[0];
      const payloadStr = intent.data || '';

      addMessage('assistant', t('ai_msg_sending_serial', { port: targetPort }), {
        name: 'send_serial_data',
        arguments: { port_name: targetPort, data: payloadStr },
        status: 'running'
      });

      let rawBytes: number[] = [];
      const hexClean = payloadStr.replace(/0x|\s+|,/g, '');
      if (/^[0-9a-fA-F]+$/.test(hexClean) && hexClean.length % 2 === 0 && payloadStr.includes(' ')) {
        for (let i = 0; i < hexClean.length; i += 2) {
          rawBytes.push(parseInt(hexClean.substr(i, 2), 16));
        }
      } else {
        rawBytes = Array.from(new TextEncoder().encode(payloadStr));
      }

      const sentBytes: any = await safeInvoke('send_serial_data', {
        data: rawBytes,
        portName: targetPort
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'send_serial_data',
        arguments: { port_name: targetPort, data: payloadStr, bytes_count: rawBytes.length },
        result: { bytes_sent: sentBytes ?? rawBytes.length },
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_send_serial_done', { port: targetPort, count: sentBytes ?? rawBytes.length }));

    } else if (intent.action === 'read_core_registers') {
      addMessage('assistant', t('ai_msg_reading_regs'), {
        name: 'read_core_registers',
        arguments: { target_override: 'cortex_m' },
        status: 'running'
      });

      const res: any = await safeInvoke('pyocd_read_registers', {
        probeId,
        targetOverride: 'cortex_m'
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'read_core_registers',
        arguments: { target_override: 'cortex_m' },
        result: res,
        status: 'success'
      };

      let table = t('ai_regs_header');
      const regs = res?.registers || res || {};
      const pairs = [
        ['R0', 'R1'], ['R2', 'R3'], ['R4', 'R5'], ['R6', 'R7'],
        ['R8', 'R9'], ['R10', 'R11'], ['R12', 'SP (R13)'],
        ['LR (R14)', 'PC (R15)'], ['xPSR', 'MSP'], ['PSP', 'PRIMASK']
      ];
      for (const [k1, k2] of pairs) {
        const val1 = regs[k1] ?? regs[k1.split(' ')[0]] ?? '-';
        const val2 = regs[k2] ?? regs[k2.split(' ')[0]] ?? '-';
        table += `| \`${k1}\` | \`${typeof val1 === 'number' ? '0x' + val1.toString(16).padStart(8, '0') : val1}\` | \`${k2}\` | \`${typeof val2 === 'number' ? '0x' + val2.toString(16).padStart(8, '0') : val2}\` |\n`;
      }
      addMessage('assistant', table);

    } else if (intent.action === 'reset_target_swd') {
      addMessage('assistant', t('ai_msg_swd_reset'), {
        name: 'reset_target',
        arguments: { halt: false, target_override: 'cortex_m' },
        status: 'running'
      });

      const res: any = await safeInvoke('pyocd_reset_target', {
        halt: false,
        probeId,
        targetOverride: 'cortex_m'
      });

      messages.value[messages.value.length - 1].tool_call = {
        name: 'reset_target',
        arguments: { halt: false },
        result: res || { status: 'success' },
        status: 'success'
      };

      addMessage('assistant', t('ai_msg_swd_reset_done'));

    } else {
      // General Embedded AI guidance
      setTimeout(() => {
        addMessage('assistant', t('ai_msg_welcome'));
      }, 500);
    }
  } catch (err: any) {
    addMessage('assistant', t('ai_msg_tool_fail', { err: String(err) }));
  } finally {
    isThinking.value = false;
  }
}

onMounted(() => {
  addMessage('assistant', t('ai_msg_welcome'));
});
</script>

<template>
  <div class="h-full flex flex-col bg-zinc-950 text-zinc-100 text-xs">
    <!-- Chat Header -->
    <div class="bg-zinc-900 border-b border-zinc-800 px-4 py-2.5 flex items-center justify-between">
      <div class="flex items-center gap-2">
        <Sparkles class="w-4 h-4 text-emerald-400" />
        <span class="font-bold text-zinc-200">{{ t('ai_header_title') }}</span>
      </div>
      <div class="flex items-center gap-2 text-[11px] text-zinc-400">
        <span class="w-2 h-2 rounded-full bg-emerald-500 animate-pulse"></span>
        <span>{{ t('ai_header_mode') }}</span>
      </div>
    </div>

    <!-- Messages Viewport -->
    <div ref="chatContainer" class="flex-1 overflow-y-auto p-4 space-y-4">
      <div
        v-for="msg in messages"
        :key="msg.id"
        class="flex flex-col gap-1.5 max-w-3xl"
        :class="msg.role === 'user' ? 'ml-auto items-end' : 'mr-auto items-start'"
      >
        <div class="flex items-center gap-1.5 text-[10px] text-zinc-500 font-mono">
          <span>{{ msg.role === 'user' ? t('ai_role_user') : t('ai_role_assistant') }}</span>
          <span>•</span>
          <span>{{ msg.timestamp }}</span>
        </div>

        <!-- Tool Call Execution Card (if present) -->
        <div
          v-if="msg.tool_call"
          class="w-full bg-zinc-900 border border-zinc-800 rounded-lg p-3 text-xs font-mono space-y-2 shadow-sm"
        >
          <div class="flex items-center justify-between pb-1.5 border-b border-zinc-800">
            <div class="flex items-center gap-1.5 text-emerald-400 font-bold">
              <Wrench class="w-3.5 h-3.5" />
              <span>MCP Tool: {{ msg.tool_call.name }}</span>
            </div>
            <div class="flex items-center gap-1 text-[10px]">
              <span
                v-if="msg.tool_call.status === 'running'"
                class="text-amber-400 flex items-center gap-1"
              >
                <RefreshCw class="w-3 h-3 animate-spin" /> {{ t("ai_status_running") }}
              </span>
              <span
                v-else-if="msg.tool_call.status === 'success'"
                class="text-emerald-400 flex items-center gap-1"
              >
                <CheckCircle2 class="w-3 h-3" /> {{ t("ai_status_success") }}
              </span>
              <span v-else class="text-rose-400 flex items-center gap-1">
                <AlertCircle class="w-3 h-3" /> {{ t("ai_status_failed") }}
              </span>
            </div>
          </div>

          <div class="text-zinc-400 text-[11px]">
            <div>{{ t("ai_field_args") }} <code class="text-zinc-300 select-text">{{ JSON.stringify(msg.tool_call.arguments) }}</code></div>
            <div v-if="msg.tool_call.result" class="mt-1">
              <div class="flex items-center justify-between">
                <span>{{ t("ai_field_returned") }}</span>
                <button
                  @click="copyMessage(msg.id + '_tool', JSON.stringify(msg.tool_call.result, null, 2))"
                  class="flex items-center gap-1 text-[10px] text-zinc-400 hover:text-zinc-200 px-1.5 py-0.5 rounded hover:bg-zinc-800 transition-colors"
                  :title="t('ai_tip_copy_tool')"
                >
                  <component :is="copiedId === msg.id + '_tool' ? Check : Copy" class="w-3 h-3 text-emerald-400" />
                  <span>{{ copiedId === msg.id + '_tool' ? t('ai_btn_copied_tool') : t('ai_btn_copy_tool') }}</span>
                </button>
              </div>
              <pre class="bg-zinc-950 p-2 rounded mt-1 max-h-36 overflow-y-auto text-[10px] text-zinc-300 select-text">{{ JSON.stringify(msg.tool_call.result, null, 2) }}</pre>
            </div>
          </div>
        </div>

        <!-- Text Bubble -->
        <div class="relative group/msg max-w-full">
          <div
            class="rounded-xl px-4 py-2.5 leading-relaxed text-[12px] select-text"
            :class="msg.role === 'user' 
              ? 'bg-emerald-600 text-white rounded-br-none shadow' 
              : 'bg-zinc-900 border border-zinc-800/80 text-zinc-200 rounded-bl-none shadow-sm whitespace-pre-wrap'"
          >
            {{ msg.content }}
          </div>
          <!-- Copy button on hover -->
          <button
            @click="copyMessage(msg.id, msg.content)"
            class="absolute top-1 right-1 opacity-0 group-hover/msg:opacity-100 p-1 rounded bg-zinc-800/80 hover:bg-zinc-700 text-zinc-300 transition-all shadow-sm"
            :class="{ '!opacity-100': copiedId === msg.id }"
            :title="t('ai_tip_copy_msg')"
          >
            <component :is="copiedId === msg.id ? Check : Copy" class="w-3 h-3 text-emerald-400" />
          </button>
        </div>
      </div>
    </div>

    <!-- Quick Action Chips -->
    <div class="bg-zinc-900/40 border-t border-zinc-800/60 px-4 py-2 flex items-center gap-2 overflow-x-auto select-none">
      <button
        @click="handleSendMessage(t('ai_prompt_hardfault'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <AlertCircle class="w-3.5 h-3.5 text-rose-400" />
        <span>{{ t("ai_action_hardfault") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_reset'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <RotateCcw class="w-3.5 h-3.5 text-sky-400" />
        <span>{{ t("ai_action_reset") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_boot'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Zap class="w-3.5 h-3.5 text-amber-400" />
        <span>{{ t("ai_action_boot") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_probes'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Cpu class="w-3.5 h-3.5 text-emerald-400" />
        <span>{{ t("ai_action_probes") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_read_ram'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Binary class="w-3.5 h-3.5 text-emerald-400" />
        <span>{{ t("ai_action_read_ram") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_write_ram'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Binary class="w-3.5 h-3.5 text-indigo-400" />
        <span>{{ t("ai_action_write_ram") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_scan_serial'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Radio class="w-3.5 h-3.5 text-cyan-400" />
        <span>{{ t("ai_action_scan_serial") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_read_serial'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Terminal class="w-3.5 h-3.5 text-lime-400" />
        <span>{{ t("ai_action_read_serial") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_core_regs'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <Layers class="w-3.5 h-3.5 text-purple-400" />
        <span>{{ t("ai_action_core_regs") }}</span>
      </button>

      <button
        @click="handleSendMessage(t('ai_prompt_reset_swd'))"
        class="flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-zinc-800 hover:bg-zinc-700 text-zinc-200 text-xs border border-zinc-700 transition-colors shrink-0"
      >
        <RotateCcw class="w-3.5 h-3.5 text-pink-400" />
        <span>{{ t("ai_action_reset_swd") }}</span>
      </button>
    </div>

    <!-- Chat Input Bar -->
    <div class="bg-zinc-900 border-t border-zinc-800 p-3 flex items-center gap-2">
      <input
        v-model="userInput"
        @keydown.enter="handleSendMessage()"
        type="text"
        :placeholder="t('ai_placeholder_input')"
        class="flex-1 bg-zinc-950 border border-zinc-800 focus:border-emerald-500 rounded-lg px-3.5 py-2 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition-colors"
        :disabled="isThinking"
      />
      <button
        @click="handleSendMessage()"
        :disabled="isThinking || !userInput.trim()"
        class="flex items-center gap-1.5 px-4 py-2 bg-emerald-600 hover:bg-emerald-500 text-white rounded-lg text-xs font-semibold transition-colors disabled:opacity-40"
      >
        <Send class="w-3.5 h-3.5" />
        <span>{{ t("ai_btn_send") }}</span>
      </button>
    </div>
  </div>
</template>
