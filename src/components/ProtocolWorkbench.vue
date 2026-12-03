<script setup lang="ts">
import { ref, computed, watch, onMounted, onUnmounted } from 'vue';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { safeInvoke, isTauri } from '../utils/ipc';
import { serialIdentity } from '../utils/serialSession';
import { exampleProtocol, protocolHilDocument, type ProtocolSpec, type ProtocolFrame } from '../utils/protocol';
import { t } from '../utils/i18n';
const props = defineProps<{ portName: string; baudRate?: number; isConnected: boolean }>();
const spec = ref<ProtocolSpec>(JSON.parse(JSON.stringify(exampleProtocol)));
const source = ref(''); const values = ref('{"seq":1,"value":0,"status":0}'); const expected = ref('{"seq":1,"status":0}');
const timeoutMs = ref(1000); const preview = ref(''); const message = ref(''); const busy = ref(false);
const frames = ref<(ProtocolFrame & { stamp: number; session: string })[]>([]);
const selected = ref<ProtocolFrame | null>(null); const selectedField = ref('');
const identity = ref<string | null>(null); let unsubscribe: UnlistenFn | undefined;
const activeRequest = ref<{ portName: string; sessionId: string; requestId: string } | null>(null);
async function cancelRequest() {
  if (!activeRequest.value) return;
  try { await safeInvoke('protocol_cancel', { ...activeRequest.value }); message.value = t('pw_msg_cancel_sent'); }
  catch (error) { message.value = String(error); }
}
const bytes = computed(() => selected.value?.data.match(/.{2}/g) || []);
const selectedRange = computed(() => {
  const field = spec.value.fields.find(f => f.name === selectedField.value);
  if (!field) return [-1, -1];
  const width = field.size || ({ uint8: 1, int8: 1, bool: 1, uint16: 2, int16: 2, uint32: 4, int32: 4, float32: 4, float64: 8 } as Record<string, number>)[field.type] || 1;
  return [field.offset, field.offset + width];
});
function parsed(text: string): Record<string, unknown> { const value = JSON.parse(text); if (!value || Array.isArray(value) || typeof value !== 'object') throw new Error(t('pw_err_json_obj')); return value; }
function save() { localStorage.setItem('hil.protocol.' + props.portName, JSON.stringify(spec.value)); source.value = JSON.stringify(spec.value, null, 2); }
async function encode() {
  try {
    if (!isTauri()) throw new Error(t('pw_err_need_tauri'));
    const result = await safeInvoke<{ hex: string }>('protocol_encode', { protocol: spec.value, values: parsed(values.value) });
    preview.value = result.hex.match(/.{2}/g)?.join(' ') || ''; message.value = t('pw_msg_encoded'); save();
  } catch (error) { message.value = String(error); }
}
async function applySource() { try { const p = JSON.parse(source.value); if (p.schema_version !== 1 || !Array.isArray(p.fields)) throw new Error(t('pw_err_v1_template')); spec.value = p; await encode(); } catch (error) { message.value = String(error); } }
async function configure() {
  try {
    identity.value = await serialIdentity(props.portName);
    await safeInvoke('protocol_configure', { portName: props.portName, protocol: spec.value });
    message.value = t('pw_msg_bound'); save();
  } catch (error) { message.value = String(error); }
}
async function request() {
  if (busy.value) return; busy.value = true;
  try {
    const snapshot = JSON.parse(JSON.stringify(spec.value)); const v = parsed(values.value); const e = parsed(expected.value);
    const sessionId = await serialIdentity(props.portName); if (!sessionId) throw new Error(t('pw_err_need_session'));
    message.value = t('pw_msg_waiting_resp');
    activeRequest.value = { portName: props.portName, sessionId, requestId: crypto.randomUUID() };
    const result = await safeInvoke<{ duration_ms: number; frame: ProtocolFrame }>('protocol_request', { ...activeRequest.value, protocol: snapshot, values: v, expected: e, timeoutMs: timeoutMs.value });
    selected.value = result.frame; message.value = t('pw_msg_resp_done', { ms: result.duration_ms });
  } catch (error) { message.value = String(error); }
  finally { busy.value = false; activeRequest.value = null; }
}
function download(name: string, object: unknown) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(object, null, 2)], { type: 'application/json' }));
  const link = document.createElement('a'); link.href = url; link.download = name; link.click(); URL.revokeObjectURL(url);
}
function exportHil() {
  try { download('protocol-request.hiltest', protocolHilDocument(props.portName, props.baudRate || 115200, spec.value, parsed(values.value), parsed(expected.value), timeoutMs.value)); }
  catch (error) { message.value = String(error); }
}
function nextSequence() {
  try {
    const v = parsed(values.value), e = parsed(expected.value);
    if (typeof v.seq !== 'number' || !Number.isInteger(v.seq) || v.seq >= 255) throw new Error(t('pw_err_seq_range'));
    v.seq++; e.seq = v.seq; values.value = JSON.stringify(v); expected.value = JSON.stringify(e);
  } catch (error) { message.value = String(error); }
}
onMounted(async () => {
  try { const stored = localStorage.getItem('hil.protocol.' + props.portName); if (stored) spec.value = JSON.parse(stored); } catch { /* invalid profile */ }
  source.value = JSON.stringify(spec.value, null, 2);
  if (isTauri()) unsubscribe = await listen<{ port: string; session_id: string; timestamp_ms: number; frames: ProtocolFrame[] }>('protocol-frames', ({ payload }) => {
    if (payload.port !== props.portName || (identity.value && payload.session_id !== identity.value)) return;
    frames.value = [...frames.value, ...payload.frames.map(f => ({ ...f, stamp: payload.timestamp_ms, session: payload.session_id }))].slice(-500);
  });
});
onUnmounted(() => unsubscribe?.());
watch(() => [props.portName, props.isConnected], () => { identity.value = null; frames.value = []; selected.value = null; });
</script>
<template>
  <div class="p-3 space-y-3 overflow-auto text-xs h-full">
    <div class="text-emerald-300 font-semibold">{{ t('pw_title') }}</div>
    <input v-model="spec.name" class="w-full bg-zinc-950 border border-zinc-700 rounded px-2 py-1" />
    <div class="flex gap-2"><label>{{ t('pw_frame_len') }} <input type="number" v-model.number="spec.fixed_length" min="1" class="w-16 bg-zinc-950 border border-zinc-700" /></label><select v-model="spec.endian" class="bg-zinc-950 border border-zinc-700"><option value="little">{{ t('pw_endian_little') }}</option><option value="big">{{ t('pw_endian_big') }}</option></select></div>
    <table class="w-full text-left"><thead><tr><th>{{ t('pw_col_field') }}</th><th>{{ t('pw_col_offset') }}</th><th>{{ t('pw_col_type') }}</th></tr></thead><tbody><tr v-for="f in spec.fields" :key="f.name"><td><input v-model="f.name" class="w-24 bg-zinc-950" /></td><td><input type="number" v-model.number="f.offset" class="w-12 bg-zinc-950" /></td><td><select v-model="f.type" class="bg-zinc-950"><option v-for="type in ['uint8','int8','uint16','int16','uint32','int32','float32','float64','bool','bytes','string']" :key="type">{{ type }}</option></select></td></tr></tbody></table>
    <details><summary class="cursor-pointer text-sky-300">{{ t('pw_summary_full_template') }}</summary><textarea v-model="source" rows="12" class="w-full bg-zinc-950 font-mono p-2 select-text" /><button @click="applySource" class="px-2 py-1 bg-zinc-800 rounded">{{ t('pw_btn_load_validate') }}</button></details>
    <label class="block">{{ t('pw_tx_fields') }}<textarea v-model="values" rows="2" class="w-full bg-zinc-950 p-2 font-mono" /></label>
    <label class="block">{{ t('pw_expected_fields') }}<textarea v-model="expected" rows="2" class="w-full bg-zinc-950 p-2 font-mono" /></label>
    <label>{{ t('pw_timeout_ms') }} <input type="number" min="1" max="30000" v-model.number="timeoutMs" class="w-20 bg-zinc-950 border border-zinc-700" /></label>
    <button @click="nextSequence" :disabled="busy" class="ml-2 text-sky-300">{{ t('pw_btn_seq_inc') }}</button>
    <button v-if="busy" @click="cancelRequest" class="ml-2 text-rose-400">{{ t('pw_btn_stop_req') }}</button>
    <p class="text-zinc-400">{{ t('pw_hint_seq') }}</p>
    <div class="flex flex-wrap gap-2"><button @click="encode" class="px-2 py-1 bg-zinc-800 rounded">{{ t('pw_btn_preview') }}</button><button @click="configure" :disabled="!isConnected || busy" class="px-2 py-1 bg-sky-900 rounded disabled:opacity-40">{{ t('pw_btn_bind_rx') }}</button><button @click="request" :disabled="!isConnected || busy" class="px-2 py-1 bg-emerald-900 rounded disabled:opacity-40">{{ busy ? t('pw_btn_waiting') : t('pw_btn_send_assert') }}</button><button @click="download('protocol.json', spec)" class="px-2 py-1 bg-zinc-800 rounded">{{ t('pw_btn_export_proto') }}</button><button @click="exportHil" class="px-2 py-1 bg-zinc-800 rounded">{{ t('pw_btn_export_hil') }}</button></div>
    <pre class="whitespace-pre-wrap break-all select-text bg-zinc-950 p-2">{{ preview || t('pw_preview_empty') }}</pre>
    <p class="text-amber-300 break-all">{{ message }}</p>
    <div class="max-h-40 overflow-auto border border-zinc-800"><button v-for="(f,i) in frames" :key="i" @click="selected = f" class="block w-full text-left px-2 py-1 hover:bg-zinc-800 truncate" :class="f.valid ? 'text-emerald-300' : 'text-rose-400'">{{ new Date(f.stamp).toLocaleTimeString() }} {{ f.valid ? 'OK' : f.error }} · {{ f.data }}</button></div>
    <div v-if="selected" class="space-y-2"><div class="flex flex-wrap gap-1 font-mono select-text"><span v-for="(byte,i) in bytes" :key="i" :class="i >= selectedRange[0]! && i < selectedRange[1]! ? 'bg-amber-700' : 'bg-zinc-800'" class="px-1">{{ byte }}</span></div><button v-for="(value,key) in selected.fields" :key="key" @click="selectedField = String(key)" class="block w-full text-left">{{ key }} = {{ value }} {{ selected.labels[key] || '' }}</button><p class="text-rose-400">{{ selected.error }}</p></div>
  </div>
</template>
