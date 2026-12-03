<script setup lang="ts">
defineOptions({ name: 'SerialTerminal' });
import { ref, computed, watch, onMounted, onUnmounted, onActivated, onDeactivated } from 'vue';
import { safeInvoke, isTauri } from '../utils/ipc';
import { notifyError } from '../utils/notify';
import { t } from '../utils/i18n';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { TerminalSessionTab, PortInfo, SvdDevice } from '../types';
import SerialTerminalSession from './SerialTerminalSession.vue';
import { deviceKey, reconnectCandidate } from '../utils/deviceIdentity';
import BaudrateSelect from './common/BaudrateSelect.vue';
import {
  Plus,
  X,
  RefreshCw,
  Power,
  Radio,
  FolderArchive,
  Network,
  Globe,
  Columns2,
  Rows2,
  Square,
  Lock,
  Share2
} from '@lucide/vue';

const props = defineProps<{
  // Optional initial file path for tools
  initialFilePath?: string;
}>();

const emit = defineEmits<{
  (e: 'switch-tab', tab: string): void;
  (e: 'update-active-count', count: number): void;
}>();

// Available system ports
const availablePorts = ref<PortInfo[]>([]);
const isRefreshingPorts = ref<boolean>(false);

// Storage keys for tabs persistence
const STORAGE_KEY_TABS = 'ai_hil_serial_tabs';
const STORAGE_KEY_ACTIVE_TAB = 'ai_hil_serial_active_tab';
const STORAGE_KEY_SPLIT_MODE = 'ai_hil_serial_split_mode';
const STORAGE_KEY_SECONDARY_TAB = 'ai_hil_serial_secondary_tab';
const STORAGE_KEY_SPLIT_RATIO = 'ai_hil_serial_split_ratio';

// Split Screen Modes: 'single' | 'horizontal' (side by side) | 'vertical' (top and bottom)
export type SplitMode = 'single' | 'horizontal' | 'vertical';

const splitMode = ref<SplitMode>(
  (localStorage.getItem(STORAGE_KEY_SPLIT_MODE) as SplitMode) || 'single'
);

const secondaryTabId = ref<string>(
  localStorage.getItem(STORAGE_KEY_SECONDARY_TAB) || ''
);

// Split ratio percentage for first pane (e.g., 50 for 50%/50%)
const splitRatio = ref<number>(
  Number(localStorage.getItem(STORAGE_KEY_SPLIT_RATIO)) || 50
);

function setSplitMode(mode: SplitMode) {
  splitMode.value = mode;
  localStorage.setItem(STORAGE_KEY_SPLIT_MODE, mode);

  // If entering split mode, ensure secondaryTabId is valid and different from activeTabId
  if (mode !== 'single') {
    if (!secondaryTabId.value || secondaryTabId.value === activeTabId.value || !tabs.value.some(t => t.id === secondaryTabId.value)) {
      const other = tabs.value.find(t => t.id !== activeTabId.value);
      if (other) {
        secondaryTabId.value = other.id;
        localStorage.setItem(STORAGE_KEY_SECONDARY_TAB, other.id);
      }
    }
  }
}

function setSecondaryTabId(id: string) {
  secondaryTabId.value = id;
  localStorage.setItem(STORAGE_KEY_SECONDARY_TAB, id);
}

// Splitter Dragging Implementation
const isSplitDragging = ref<boolean>(false);
const splitContainerRef = ref<HTMLElement | null>(null);

function startSplitterDrag(e: MouseEvent) {
  e.preventDefault();
  isSplitDragging.value = true;
  document.body.style.userSelect = 'none';
  document.body.style.cursor = splitMode.value === 'horizontal' ? 'col-resize' : 'row-resize';

  const onPointerMove = (ev: MouseEvent) => {
    if (!isSplitDragging.value || !splitContainerRef.value) return;
    const rect = splitContainerRef.value.getBoundingClientRect();
    let ratio: number;
    if (splitMode.value === 'horizontal') {
      ratio = ((ev.clientX - rect.left) / rect.width) * 100;
    } else {
      ratio = ((ev.clientY - rect.top) / rect.height) * 100;
    }
    // Clamp between 20% and 80%
    ratio = Math.max(20, Math.min(80, ratio));
    splitRatio.value = Math.round(ratio * 10) / 10;
  };

  const onPointerUp = () => {
    isSplitDragging.value = false;
    document.body.style.userSelect = '';
    document.body.style.cursor = '';
    localStorage.setItem(STORAGE_KEY_SPLIT_RATIO, String(splitRatio.value));
    window.removeEventListener('mousemove', onPointerMove);
    window.removeEventListener('mouseup', onPointerUp);
  };

  window.addEventListener('mousemove', onPointerMove);
  window.addEventListener('mouseup', onPointerUp);
}

function resetSplitRatio() {
  splitRatio.value = 50;
  localStorage.setItem(STORAGE_KEY_SPLIT_RATIO, '50');
}

function loadSavedTabs(): TerminalSessionTab[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY_TABS);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        return parsed.map(t => ({
          ...t,
          isConnected: false, // Default to false until synced with backend
          rxBytesCount: 0,
          txBytesCount: 0
        }));
      }
    }
  } catch (e) {
    console.warn('Failed to parse saved tabs from localStorage:', e);
  }
  return [];
}

// Active multi-session tabs
const tabs = ref<TerminalSessionTab[]>(loadSavedTabs());
const activeTabId = ref<string>(localStorage.getItem(STORAGE_KEY_ACTIVE_TAB) || (tabs.value[0]?.id ?? ''));

let lastSavedTabsJson = '';
function saveTabsToStorage(newTabs: TerminalSessionTab[]) {
  try {
    const serialized = newTabs.map(t => ({
      id: t.id,
      alias: t.alias,
      deviceKey: t.deviceKey,
      autoReconnect: t.autoReconnect,
      portName: t.portName,
      baudRate: t.baudRate,
      isDaplink: t.isDaplink,
      rttRamStart: t.rttRamStart,
      rttRamSize: t.rttRamSize,
      rttBlockAddress: t.rttBlockAddress
    }));
    const json = JSON.stringify(serialized);
    if (json === lastSavedTabsJson) return;
    lastSavedTabsJson = json;
    localStorage.setItem(STORAGE_KEY_TABS, json);
  } catch (e) {
    console.warn('Failed to save tabs to localStorage:', e);
  }
}

// Persist only configuration fields so high-frequency RX/TX byte counters never trigger sync localStorage writes.
watch(
  () => tabs.value.map(t => [t.id, t.alias, t.deviceKey, t.autoReconnect, t.portName, t.baudRate, t.isDaplink, t.rttRamStart, t.rttRamSize, t.rttBlockAddress]),
  () => {
    saveTabsToStorage(tabs.value);
  },
  { deep: true }
);

watch(activeTabId, (newId) => {
  if (newId) {
    localStorage.setItem(STORAGE_KEY_ACTIVE_TAB, newId);
  } else {
    localStorage.removeItem(STORAGE_KEY_ACTIVE_TAB);
  }
});

// Modal for opening a new port
const isNewPortModalOpen = ref<boolean>(false);
const newPortTabType = ref<'serial' | 'network'>('serial');
const newPortSelected = ref<string>('');
const newPortBaud = ref<number>(115200);

// Network Stream Configuration
const networkMode = ref<'tcp_client' | 'tcp_server' | 'udp_socket'>('tcp_client');
const networkHost = ref<string>('127.0.0.1');
const networkPort = ref<number>(8080);
const isConnectingNetwork = ref<boolean>(false);

function networkSpec(name: string): { mode: 'tcp_client' | 'tcp_server' | 'udp_socket'; host: string; port: number } | null {
  const match = name.match(/^(TCP-Client|TCP-Server|UDP):(.*):(\d+)$/);
  if (!match) return null;
  const mode = match[1] === 'TCP-Client' ? 'tcp_client' : match[1] === 'TCP-Server' ? 'tcp_server' : 'udp_socket';
  const port = Number(match[3]);
  return Number.isInteger(port) && port > 0 && port <= 65535 ? { mode, host: match[2], port } : null;
}

// RTT RAM presets for new tab
const rttRamPresets = [
  { label: t('term_ram_preset_128k'), start: 0x20000000, size: 0x20000 },
  { label: t('term_ram_preset_64k'), start: 0x20000000, size: 0x10000 },
  { label: t('term_ram_preset_256k'), start: 0x20000000, size: 0x40000 },
  { label: t('term_ram_preset_512k'), start: 0x20000000, size: 0x80000 },
  { label: t('term_ram_preset_axi512k'), start: 0x24000000, size: 0x80000 },
  { label: t('term_ram_preset_custom'), start: -1, size: -1 },
];
const newPortRttRamPreset = ref<number>(0x20000000);
const newPortRttRamSize = ref<number>(0x20000);
const newPortRttCustomStartHex = ref<string>('0x20000000');
const newPortRttCustomSizeHex = ref<string>('0x20000');
const newPortRttBlockAddrHex = ref<string>(''); // Exact RTT CB
const isNewPortImportingPack = ref<boolean>(false);
const newPortImportedPackInfo = ref<string>('');
const newPortPackDevices = ref<SvdDevice[]>([]);
const newPortSelectedPackDevice = ref<string>('');
const newPortPackDeviceSearch = ref<string>('');

const filteredNewPortPackDevices = computed(() => {
  if (!newPortPackDeviceSearch.value.trim()) return newPortPackDevices.value;
  const q = newPortPackDeviceSearch.value.trim().toLowerCase();
  return newPortPackDevices.value.filter(d =>
    d.name.toLowerCase().includes(q) || d.vendor.toLowerCase().includes(q)
  );
});

function applyNewPortDeviceRam(dev: SvdDevice) {
  newPortRttCustomStartHex.value = dev.ram_start || '0x20000000';
  const sizeVal = dev.ram_size || 0x20000;
  newPortRttCustomSizeHex.value = `0x${sizeVal.toString(16).toUpperCase()}`;
}

function handleNewPortPackDeviceChange() {
  const found = newPortPackDevices.value.find(d => d.name === newPortSelectedPackDevice.value);
  if (found) {
    applyNewPortDeviceRam(found);
  }
}

async function importPackForNewPortRtt() {
  try {
    const selected: string | null = await safeInvoke('pick_pack_file', {
      title: t('term_pick_pack_title')
    });
    if (selected) {
      isNewPortImportingPack.value = true;
      const res: any = await safeInvoke('svd_import_pack', { packPath: selected });
      if (res && res.devices && res.devices.length > 0) {
        newPortPackDevices.value = res.devices;
        newPortImportedPackInfo.value = t('term_pack_parsed_success', { pack: res.pack, count: res.devices.length });
        const dev = res.devices[0];
        newPortSelectedPackDevice.value = dev.name;
        applyNewPortDeviceRam(dev);
        newPortRttRamPreset.value = -1;
      }
    }
  } catch (err: any) {
    notifyError(t('term_alert_pack_parse_err', { err }));
  } finally {
    isNewPortImportingPack.value = false;
  }
}

async function toggleTabConnection(tab: TerminalSessionTab) {
  reconnectPending.delete(tab.id);
  const network = networkSpec(tab.portName);
  if (network) {
    try {
      if (tab.isConnected || tab.isListening) {
        await safeInvoke('stop_network_stream', { name: tab.portName });
      } else {
        await safeInvoke('start_network_stream', { name: tab.portName, ...network });
      }
      await syncActiveSessions();
    } catch (err: any) {
      notifyError(t('term_alert_stream_err', { stream: tab.portName, err }));
    }
    return;
  }
  if (tab.isConnected || tab.isListening) {
    try {
      await safeInvoke('close_serial_port', { portName: tab.portName });
      tab.isConnected = false;
      tab.isListening = false;
    } catch (err) {
      console.error(`Failed to close port ${tab.portName}:`, err);
    }
  } else {
    try {
      if (tab.portName.startsWith('RTT')) {
        await safeInvoke('open_serial_port', {
          portName: tab.portName,
          baudRate: tab.baudRate,
          ramStart: tab.rttRamStart !== undefined ? tab.rttRamStart : (newPortRttRamPreset.value !== -1 ? newPortRttRamPreset.value : parseInt(newPortRttCustomStartHex.value.trim(), 16)),
          ramSize: tab.rttRamSize !== undefined ? tab.rttRamSize : (newPortRttRamPreset.value !== -1 ? newPortRttRamSize.value : parseInt(newPortRttCustomSizeHex.value.trim(), 16)),
          blockAddress: tab.rttBlockAddress !== undefined ? tab.rttBlockAddress : (newPortRttBlockAddrHex.value.trim() ? parseInt(newPortRttBlockAddrHex.value.trim(), 16) : null),
        });
      } else {
        const identity = availablePorts.value.find(p => p.port_name === tab.portName);
        tab.deviceKey = identity ? deviceKey(identity) || undefined : undefined;
        await safeInvoke('open_serial_port', {
          portName: tab.portName,
          baudRate: tab.baudRate,
          ramStart: null,
          ramSize: null,
          blockAddress: null,
        });
      }
      await syncActiveSessions();
    } catch (err: any) {
      notifyError(t('term_alert_open_port_err', { port: tab.portName, err }));
    }
  }
}

async function handleTabBaudChange(tab: TerminalSessionTab, newBaud: number) {
  if (networkSpec(tab.portName)) return;
  tab.baudRate = newBaud;
  // If currently connected, reconfigure in-place to preserve shared bridge & capture session
  if (tab.isConnected && !tab.portName.startsWith('RTT')) {
    try {
      await safeInvoke('reconfigure_serial_port', {
        portName: tab.portName,
        baudrate: newBaud,
      });
      tab.isConnected = true;
    } catch (err: any) {
      notifyError(t('term_alert_baud_err', { baud: newBaud, err }));
      tab.isConnected = false;
    }
  }
}

async function handleTabPortChange(tab: TerminalSessionTab, newPort: string) {
  if (tab.portName === newPort) return;
  // Disconnect previous port if still connected
  if (tab.isConnected) {
    try {
      await safeInvoke('close_serial_port', { portName: tab.portName });
      tab.isConnected = false;
    } catch (err) {
      console.error(`Failed to close previous port ${tab.portName}:`, err);
    }
  }
  tab.portName = newPort;
  reconnectPending.delete(tab.id); tab.autoReconnect = false;
  const identity = availablePorts.value.find(p => p.port_name === newPort);
  tab.deviceKey = identity ? deviceKey(identity) || undefined : undefined;
  const isDap = availablePorts.value.find(p => p.port_name === newPort)?.is_daplink ?? false;
  tab.isDaplink = isDap;
}

async function refreshPortList() {
  isRefreshingPorts.value = true;
  try {
    const list: PortInfo[] = await safeInvoke('list_serial_ports');
    availablePorts.value = list;
    if (list.length > 0 && !newPortSelected.value) {
      newPortSelected.value = list[0].port_name;
    }
  } catch (err) {
    console.error('List serial ports failed:', err);
  } finally {
    isRefreshingPorts.value = false;
  }
}

// Watch connected tabs to notify parent and auto-update active count
watch(
  () => tabs.value.filter(t => t.isConnected).length,
  (activeCount) => {
    emit('update-active-count', activeCount);
  },
  { immediate: true }
);

function openNewPortDialog() {
  refreshPortList();
  isNewPortModalOpen.value = true;
}

async function confirmOpenNewPort() {
  if (newPortTabType.value === 'network') {
    // Open Network Stream (TCP Client / TCP Server / UDP Socket)
    const host = networkHost.value.trim() || '127.0.0.1';
    const port = Number(networkPort.value) || 8080;
    const mode = networkMode.value;
    const prefix = mode === 'tcp_client' ? 'TCP-Client' : mode === 'tcp_server' ? 'TCP-Server' : 'UDP';
    const streamName = `${prefix}:${host}:${port}`;

    // Check if tab already exists
    let tab = tabs.value.find(t => t.portName === streamName);
    if (tab && tab.isConnected) {
      await syncActiveSessions();
      activeTabId.value = tab.id;
      isNewPortModalOpen.value = false;
      return;
    }

    isConnectingNetwork.value = true;
    try {
      await safeInvoke('start_network_stream', {
        name: streamName,
        mode,
        host,
        port
      });

      if (!tab) {
        tab = {
          id: `tab_${Date.now()}_${Math.random().toString(36).slice(2, 5)}`,
          portName: streamName,
          baudRate: 0,
          isConnected: true,
          isDaplink: false,
          rxBytesCount: 0,
          txBytesCount: 0
        };
        tabs.value.push(tab);
      } else {
        tab.isConnected = true;
      }

      await syncActiveSessions();
      activeTabId.value = tab.id;
      isNewPortModalOpen.value = false;
    } catch (err: any) {
      notifyError(t('term_alert_stream_err', { stream: streamName, err }));
    } finally {
      isConnectingNetwork.value = false;
    }
    return;
  }

  if (!newPortSelected.value) return;

  const targetPort = newPortSelected.value;
  const targetBaud = Number(newPortBaud.value);

  // Check if tab already exists
  let tab = tabs.value.find(t => t.portName === targetPort);
  if (tab && tab.isConnected) {
    activeTabId.value = tab.id;
    isNewPortModalOpen.value = false;
    return;
  }

  try {
    if (targetPort.startsWith('RTT')) {
      const rStart = newPortRttRamPreset.value !== -1 ? newPortRttRamPreset.value : parseInt(newPortRttCustomStartHex.value.trim(), 16);
      const rSize = newPortRttRamPreset.value !== -1 ? newPortRttRamSize.value : parseInt(newPortRttCustomSizeHex.value.trim(), 16);
      const bAddr = newPortRttBlockAddrHex.value.trim() ? parseInt(newPortRttBlockAddrHex.value.trim(), 16) : null;

      await safeInvoke('open_serial_port', {
        portName: targetPort,
        baudRate: targetBaud,
        ramStart: rStart,
        ramSize: rSize,
        blockAddress: bAddr,
      });
    } else {
      await safeInvoke('open_serial_port', {
        portName: targetPort,
        baudRate: targetBaud,
        ramStart: null,
        ramSize: null,
        blockAddress: null,
      });
    }

    const isDap = availablePorts.value.find(p => p.port_name === targetPort)?.is_daplink ?? false;
    const matchedPort = availablePorts.value.find(p => p.port_name === targetPort);

    if (!tab) {
      tab = {
        id: `tab_${Date.now()}_${Math.random().toString(36).slice(2, 5)}`,
        portName: targetPort,
        deviceKey: matchedPort ? deviceKey(matchedPort) || undefined : undefined,
        baudRate: targetBaud,
        isConnected: true,
        isDaplink: isDap,
        rxBytesCount: 0,
        txBytesCount: 0
      };
      tabs.value.push(tab);
    } else {
      tab.isConnected = true;
      tab.baudRate = targetBaud;
    }

    activeTabId.value = tab.id;
    isNewPortModalOpen.value = false;
  } catch (err: any) {
    notifyError(t('term_alert_open_target_err', { port: targetPort, err }));
  }
}

async function closeTab(tab: TerminalSessionTab, e?: MouseEvent) {
  if (e) e.stopPropagation();

  if (tab.isConnected || tab.isListening) {
    try {
      if (networkSpec(tab.portName)) await safeInvoke('stop_network_stream', { name: tab.portName });
      else await safeInvoke('close_serial_port', { portName: tab.portName });
    } catch (err) {
      console.error(`Failed to close port ${tab.portName}:`, err);
    }
  }

  // Check if waveform source is bound to this port, if so unbind to stop background piping
  try {
    const bound: string | null = await safeInvoke('get_waveform_source');
    if (bound === tab.portName) {
      await safeInvoke('set_waveform_source', { portName: null });
    }
  } catch {}

  const idx = tabs.value.findIndex(t => t.id === tab.id);
  if (idx !== -1) {
    tabs.value.splice(idx, 1);
    if (activeTabId.value === tab.id) {
      if (tabs.value.length > 0) {
        activeTabId.value = tabs.value[Math.max(0, idx - 1)].id;
      } else {
        activeTabId.value = '';
      }
    }
    if (secondaryTabId.value === tab.id) {
      const other = tabs.value.find(t => t.id !== activeTabId.value);
      secondaryTabId.value = other ? other.id : '';
      if (secondaryTabId.value) {
        localStorage.setItem(STORAGE_KEY_SECONDARY_TAB, secondaryTabId.value);
      } else {
        localStorage.removeItem(STORAGE_KEY_SECONDARY_TAB);
      }
    }
    // If fewer than 2 tabs remaining, auto-revert to single view
    if (tabs.value.length < 2 && splitMode.value !== 'single') {
      setSplitMode('single');
    }
  }
}

function handleTabStatsUpdate(tabId: string, stats: { rx: number; tx: number }) {
  const tab = tabs.value.find(t => t.id === tabId);
  if (tab) {
    tab.rxBytesCount = stats.rx;
    tab.txBytesCount = stats.tx;
  }
}

async function syncActiveSessions() {
  try {
    const activeSessions: string[] = await safeInvoke('list_active_serial_sessions');
    const network = await safeInvoke<any[]>('list_network_streams');
    
    // 1. Mark status for existing tabs. Network sessions are not serial sessions.
    for (const tab of tabs.value) {
      const net = network.find(n => n.name === tab.portName);
      if (networkSpec(tab.portName)) {
        tab.isConnected = Boolean(net?.is_connected);
        tab.isListening = Boolean(net && net.mode === 'tcp_server' && !net.is_connected);
      } else {
        tab.isConnected = activeSessions.includes(tab.portName);
        tab.isListening = false;
      }
    }

    // 2. Authoritative restoration: restore backend-owned serial sessions.
    for (const portName of activeSessions) {
      const existing = tabs.value.find(t => t.portName === portName);
      if (!existing) {
        let isDap = availablePorts.value.find(p => p.port_name === portName)?.is_daplink ?? false;
        try {
          const [_, __, ___, ____, isDapBackend]: [boolean, string | null, boolean, boolean, boolean] = await safeInvoke('get_serial_status', { portName });
          if (isDapBackend) isDap = true;
        } catch {
          // ignore
        }

        const newTab: TerminalSessionTab = {
          id: `tab_${Date.now()}_${Math.random().toString(36).slice(2, 5)}`,
          portName,
          baudRate: 115200,
          isConnected: true,
          isDaplink: isDap,
          rxBytesCount: 0,
          txBytesCount: 0
        };
        tabs.value.push(newTab);
      }
    }

    // Restore network sessions after a page remount; their backend state is authoritative.
    for (const info of network) {
      if (tabs.value.some(t => t.portName === info.name)) continue;
      const spec = networkSpec(info.name);
      if (!spec) continue;
      tabs.value.push({
        id: `tab_${Date.now()}_${Math.random().toString(36).slice(2, 5)}`,
        portName: info.name,
        baudRate: 0,
        isConnected: Boolean(info.is_connected),
        isListening: info.mode === 'tcp_server' && !info.is_connected,
        isDaplink: false,
        rxBytesCount: 0,
        txBytesCount: 0,
      });
    }

    // Ensure activeTabId points to a valid tab
    if (tabs.value.length > 0 && (!activeTabId.value || !tabs.value.some(t => t.id === activeTabId.value))) {
      activeTabId.value = tabs.value[0].id;
    }
  } catch (err) {
    console.warn('Sync active serial sessions failed:', err);
  }
}

let unlistenDisconnect: UnlistenFn | null = null;
const reconnectPending = new Set<string>();
const reconnectMessage = ref('');
let portPoll: ReturnType<typeof setInterval> | undefined;
let pollingPorts = false;
const editingTab = computed(() => tabs.value.find(tab => tab.id === activeTabId.value));
async function pollPorts() {
  if (pollingPorts || !isTauri()) return;
  pollingPorts = true;
  try {
    await refreshPortList();
    for (const tab of tabs.value) {
      if (!reconnectPending.has(tab.id) || !tab.autoReconnect || tab.isConnected || !tab.deviceKey) continue;
      const candidate = reconnectCandidate(tab.deviceKey, availablePorts.value);
      if (!candidate) { reconnectMessage.value = t('term_reconn_wait_unique'); continue; }
      try {
        await safeInvoke('open_serial_port', { portName: candidate.port_name, baudRate: tab.baudRate });
        tab.portName = candidate.port_name; tab.isConnected = true; reconnectPending.delete(tab.id);
        reconnectMessage.value = t('term_reconn_done');
      } catch (error) { reconnectMessage.value = t('term_reconn_wait_err', { err: String(error) }); }
    }
  } finally { pollingPorts = false; }
}
let unlistenNetwork: UnlistenFn | null = null;
let unlistenBridgeState: UnlistenFn | null = null;
let unlistenParamsChanged: UnlistenFn | null = null;
let unlistenSessionOpened: UnlistenFn | null = null;
const mcpControlEnabled = ref<boolean>(true);

async function refreshMcpBridgeMode() {
  if (!isTauri()) return;
  try {
    const res: { enabled?: boolean } = await safeInvoke('get_mcp_bridge_mode');
    if (typeof res?.enabled === 'boolean') {
      mcpControlEnabled.value = res.enabled;
    }
  } catch {
    // ignore in older backends
  }
}

async function toggleMcpBridgeMode() {
  const next = !mcpControlEnabled.value;
  if (!isTauri()) {
    mcpControlEnabled.value = next;
    return;
  }
  try {
    const res: { enabled?: boolean } = await safeInvoke('set_mcp_bridge_mode', { enabled: next });
    mcpControlEnabled.value = typeof res?.enabled === 'boolean' ? res.enabled : next;
  } catch (err: any) {
    notifyError(String(err));
  }
}

function startPortPoll() {
  if (!portPoll) {
    portPoll = setInterval(pollPorts, 2000);
  }
}
function stopPortPoll() {
  if (portPoll) {
    clearInterval(portPoll);
    portPoll = undefined;
  }
}
onActivated(() => {
  startPortPoll();
  syncActiveSessions();
});
onDeactivated(() => {
  if (reconnectPending.size === 0) {
    stopPortPoll();
  }
});

onMounted(async () => {
  startPortPoll();
  await refreshPortList();
  await syncActiveSessions();
  await refreshMcpBridgeMode();

  if (isTauri()) {
    try {
      unlistenNetwork = await listen('network-state', () => { syncActiveSessions(); });
      unlistenBridgeState = await listen<{ enabled?: boolean }>('mcp-bridge-state', (event) => {
        if (typeof event.payload?.enabled === 'boolean') {
          mcpControlEnabled.value = event.payload.enabled;
        }
      });
      unlistenParamsChanged = await listen<{ port: string; baudrate: number }>('serial-params-changed', (event) => {
        const tab = tabs.value.find(item => item.portName === event.payload.port);
        if (tab && event.payload.baudrate) {
          tab.baudRate = event.payload.baudrate;
        }
      });
      unlistenSessionOpened = await listen('serial-session-opened', () => {
        syncActiveSessions();
      });
      unlistenDisconnect = await listen<{ port: string; reason: string; session_id?: string | null }>('serial-disconnected', (event) => {
        const disconnectedPort = event.payload.port;
        const targetTab = tabs.value.find(t => t.portName === disconnectedPort);
        if (targetTab && (!event.payload.session_id || !targetTab.sessionId || event.payload.session_id === targetTab.sessionId)) {
          if (targetTab.isConnected && targetTab.autoReconnect && targetTab.deviceKey && !/HIL|交给|已关闭/.test(event.payload.reason)) reconnectPending.add(targetTab.id); // i18n-ignore
          targetTab.isConnected = false;
          targetTab.isListening = false;
        }
      });
    } catch (e) {
      console.warn('Failed to listen to serial-disconnected:', e);
    }
  }
});

onUnmounted(() => {
  if (portPoll) clearInterval(portPoll);
  if (unlistenNetwork) unlistenNetwork();
  if (unlistenBridgeState) unlistenBridgeState();
  if (unlistenParamsChanged) unlistenParamsChanged();
  if (unlistenSessionOpened) unlistenSessionOpened();
  if (unlistenDisconnect) {
    unlistenDisconnect();
    unlistenDisconnect = null;
  }
});
</script>

<template>
  <div class="h-full flex flex-col bg-zinc-950 text-zinc-100 overflow-hidden select-none">
    <div v-if="editingTab" class="flex items-center gap-3 px-3 py-1 bg-zinc-900 text-xs border-b border-zinc-800">
      <input v-model="editingTab.alias" :placeholder="t('term_alias_placeholder')" class="w-32 bg-zinc-950 border border-zinc-700 rounded px-2 py-1" />
      <span class="text-zinc-400">{{ editingTab.portName }}</span>
      <label :title="editingTab.deviceKey ? t('term_reconn_tip_ok') : t('term_reconn_tip_no')"><input type="checkbox" v-model="editingTab.autoReconnect" :disabled="!editingTab.deviceKey" /> {{ t('term_auto_reconnect') }}</label>
      <span class="text-amber-400 truncate">{{ reconnectMessage }}</span>
    </div>
    <!-- Top Tabs Bar (Chrome / VS Code style) -->
    <div class="bg-zinc-900 border-b border-zinc-800 px-2 pt-1.5 flex items-center justify-between gap-2 shrink-0">
      <!-- Left: Tab List -->
      <div class="flex items-center gap-1 overflow-x-auto min-w-0">
        <template v-if="tabs.length > 0">
          <div
            v-for="tab in tabs"
            :key="tab.id"
            @click="activeTabId = tab.id"
            class="flex items-center gap-2 px-3 py-1.5 rounded-t text-xs font-mono border-t-2 transition-all cursor-pointer group"
            :class="activeTabId === tab.id
              ? 'bg-zinc-950 border-emerald-500 text-zinc-100 font-semibold shadow-sm'
              : 'bg-zinc-900/60 hover:bg-zinc-800/80 border-transparent text-zinc-400 hover:text-zinc-200'"
          >
            <!-- Port Status Indicator -->
            <span
              class="w-2 h-2 rounded-full shrink-0"
              :class="tab.isConnected ? 'bg-emerald-400 animate-pulse' : 'bg-zinc-600'"
            ></span>

            <!-- Port Label -->
            <span class="truncate max-w-[130px]">{{ tab.alias || tab.portName }}</span>

            <!-- Close Tab Button -->
            <button
              @click="closeTab(tab, $event)"
              class="opacity-0 group-hover:opacity-100 hover:bg-zinc-800 hover:text-rose-400 rounded p-0.5 text-zinc-500 transition-opacity"
              :title="t('term_close_tab_tip')"
            >
              <X class="w-3 h-3" />
            </button>
          </div>
        </template>

        <!-- No Tabs Open State -->
        <div v-else class="text-xs text-zinc-500 px-2 py-1.5 flex items-center gap-2">
          <span>{{ t('term_no_ports_open') }}</span>
        </div>

        <!-- Add Port Tab Button -->
        <button
          @click="openNewPortDialog"
          class="flex items-center gap-1 px-2.5 py-1.5 rounded text-xs bg-zinc-800 hover:bg-zinc-700 text-zinc-300 hover:text-emerald-400 border border-zinc-700/60 transition-colors ml-1"
          :title="t('term_open_new_port')"
        >
          <Plus class="w-3.5 h-3.5" />
          <span>{{ t('term_open_new_port') }}</span>
        </button>
      </div>

      <!-- Right: Active Session Quick Controls & Split Screen Switcher -->
      <div v-if="tabs.length > 0" class="flex items-center gap-2 shrink-0 pb-1">
        <!-- Split Mode Buttons -->
        <div class="flex items-center bg-zinc-950 border border-zinc-800 rounded p-0.5 text-zinc-400">
          <!-- Single View -->
          <button
            @click="setSplitMode('single')"
            class="p-1 rounded transition-colors"
            :class="splitMode === 'single' ? 'bg-zinc-800 text-emerald-400 font-bold' : 'hover:text-zinc-200'"
            :title="t('term_split_single')"
          >
            <Square class="w-3.5 h-3.5" />
          </button>

          <!-- Horizontal Split (Side by Side) -->
          <button
            @click="setSplitMode('horizontal')"
            :disabled="tabs.length < 2"
            class="p-1 rounded transition-colors disabled:opacity-30 disabled:cursor-not-allowed"
            :class="splitMode === 'horizontal' ? 'bg-zinc-800 text-emerald-400 font-bold' : 'hover:text-zinc-200'"
            :title="tabs.length < 2 ? t('term_split_need_two') : t('term_split_horizontal')"
          >
            <Columns2 class="w-3.5 h-3.5" />
          </button>

          <!-- Vertical Split (Top and Bottom) -->
          <button
            @click="setSplitMode('vertical')"
            :disabled="tabs.length < 2"
            class="p-1 rounded transition-colors disabled:opacity-30 disabled:cursor-not-allowed"
            :class="splitMode === 'vertical' ? 'bg-zinc-800 text-emerald-400 font-bold' : 'hover:text-zinc-200'"
            :title="tabs.length < 2 ? t('term_split_need_two') : t('term_split_vertical')"
          >
            <Rows2 class="w-3.5 h-3.5" />
          </button>
        </div>

        <button
          @click="toggleMcpBridgeMode"
          class="flex items-center gap-1 px-2 py-1 rounded text-[11px] border transition-colors"
          :class="mcpControlEnabled
            ? 'bg-emerald-950/60 hover:bg-emerald-900/70 text-emerald-300 border-emerald-700/60'
            : 'bg-amber-950/60 hover:bg-amber-900/70 text-amber-300 border-amber-700/60'"
          :title="mcpControlEnabled ? t('term_mcp_shared_tip') : t('term_mcp_locked_tip')"
        >
          <Share2 v-if="mcpControlEnabled" class="w-3 h-3" />
          <Lock v-else class="w-3 h-3" />
          <span>{{ mcpControlEnabled ? t('term_mcp_shared') : t('term_mcp_locked') }}</span>
        </button>

        <span class="text-[11px] text-zinc-500 font-mono hidden md:inline">
          {{ t('term_concurrent_conns') }}: <strong class="text-emerald-400">{{ tabs.filter(t => t.isConnected).length }}</strong> / {{ tabs.length }}
        </span>
      </div>
    </div>

    <!-- Active Tab Contents Area (Single View vs Split View) -->
    <div class="flex-1 overflow-hidden relative">
      <template v-if="tabs.length > 0">
        <!-- 1. Single View Mode -->
        <template v-if="splitMode === 'single' || tabs.length < 2">
          <div
            v-for="tab in tabs"
            :key="tab.id"
            v-show="activeTabId === tab.id"
            class="h-full w-full"
          >
            <SerialTerminalSession
              :tab-id="tab.id"
              :port-name="tab.portName"
              :baud-rate="tab.baudRate"
              :is-connected="tab.isConnected"
              :is-listening="tab.isListening"
              :is-daplink="tab.isDaplink"
              :available-ports="availablePorts"
              @switch-tab="(t) => emit('switch-tab', t)"
              @update-stats="(s) => handleTabStatsUpdate(tab.id, s)"
              @update-session-id="(id) => { tab.sessionId = id }"
              @toggle-connection="toggleTabConnection(tab)"
              @change-baud="(b) => handleTabBaudChange(tab, b)"
              @change-port="(p) => handleTabPortChange(tab, p)"
            />
          </div>
        </template>

        <!-- 2. Split Screen Mode (Horizontal or Vertical) -->
        <div
          v-else
          ref="splitContainerRef"
          class="h-full w-full flex overflow-hidden relative select-none"
          :class="splitMode === 'horizontal' ? 'flex-row' : 'flex-col'"
        >
          <!-- Primary Pane (Active Tab) -->
          <div
            class="min-w-0 min-h-0 flex flex-col overflow-hidden relative"
            :style="splitMode === 'horizontal' ? { width: `${splitRatio}%` } : { height: `${splitRatio}%` }"
          >
            <div
              v-for="tab in tabs"
              :key="'primary_' + tab.id"
              v-show="activeTabId === tab.id"
              class="h-full w-full border-r border-zinc-800/80"
              :class="splitMode === 'vertical' ? 'border-b border-r-0' : ''"
            >
              <SerialTerminalSession
                :tab-id="tab.id"
                :port-name="tab.portName"
                :baud-rate="tab.baudRate"
                :is-connected="tab.isConnected"
              :is-listening="tab.isListening"
                :is-daplink="tab.isDaplink"
                :available-ports="availablePorts"
                @switch-tab="(t) => emit('switch-tab', t)"
                @update-stats="(s) => handleTabStatsUpdate(tab.id, s)"
              @update-session-id="(id) => { tab.sessionId = id }"
                @toggle-connection="toggleTabConnection(tab)"
                @change-baud="(b) => handleTabBaudChange(tab, b)"
                @change-port="(p) => handleTabPortChange(tab, p)"
              />
            </div>
          </div>

          <!-- Splitter Drag Handle Bar -->
          <div
            @mousedown="startSplitterDrag"
            @dblclick="resetSplitRatio"
            :title="t('term_split_reset_ratio')"
            class="z-30 shrink-0 flex items-center justify-center transition-colors select-none group/splitter"
            :class="[
              splitMode === 'horizontal'
                ? 'w-2 cursor-col-resize hover:bg-emerald-500/20 active:bg-emerald-500/40'
                : 'h-2 cursor-row-resize hover:bg-emerald-500/20 active:bg-emerald-500/40',
              isSplitDragging ? 'bg-emerald-500/40' : 'bg-zinc-900 border-zinc-800'
            ]"
          >
            <div
              class="rounded-full transition-colors"
              :class="[
                splitMode === 'horizontal' ? 'w-[2px] h-8' : 'h-[2px] w-8',
                isSplitDragging ? 'bg-emerald-400' : 'bg-zinc-600 group-hover/splitter:bg-emerald-400'
              ]"
            ></div>
          </div>

          <!-- Secondary Pane -->
          <div
            class="min-w-0 min-h-0 flex-1 flex flex-col overflow-hidden relative"
          >
            <!-- Secondary Pane Header: Port Switcher -->
            <div class="bg-zinc-900/90 border-b border-zinc-800 px-2 py-1 flex items-center justify-between text-xs shrink-0 select-none">
              <div class="flex items-center gap-1.5 text-zinc-400 font-mono text-[11px]">
                <span>{{ t('term_split_secondary_select') }}</span>
                <select
                  :value="secondaryTabId"
                  @change="(e: any) => setSecondaryTabId(e.target.value)"
                  class="bg-zinc-950 border border-zinc-800 text-emerald-400 font-semibold px-2 py-0.5 rounded outline-none cursor-pointer"
                >
                  <option
                    v-for="t in tabs"
                    :key="'sec_opt_' + t.id"
                    :value="t.id"
                  >
                    {{ t.portName }} ({{ t.baudRate }}) {{ t.isConnected ? '●' : '○' }}
                  </option>
                </select>
              </div>

              <button
                @click="setSplitMode('single')"
                class="p-1 text-zinc-500 hover:text-rose-400 hover:bg-zinc-800 rounded transition-colors"
                :title="t('term_close_split')"
              >
                <X class="w-3.5 h-3.5" />
              </button>
            </div>

            <!-- Secondary Session Contents -->
            <div class="flex-1 overflow-hidden relative">
              <div
                v-for="tab in tabs"
                :key="'secondary_' + tab.id"
                v-show="secondaryTabId === tab.id"
                class="h-full w-full"
              >
                <SerialTerminalSession
                  :tab-id="tab.id"
                  :port-name="tab.portName"
                  :baud-rate="tab.baudRate"
                  :is-connected="tab.isConnected"
              :is-listening="tab.isListening"
                  :is-daplink="tab.isDaplink"
                  :available-ports="availablePorts"
                  @switch-tab="(t) => emit('switch-tab', t)"
                  @update-stats="(s) => handleTabStatsUpdate(tab.id, s)"
              @update-session-id="(id) => { tab.sessionId = id }"
                  @toggle-connection="toggleTabConnection(tab)"
                  @change-baud="(b) => handleTabBaudChange(tab, b)"
                  @change-port="(p) => handleTabPortChange(tab, p)"
                />
              </div>
            </div>
          </div>
        </div>
      </template>

      <!-- Empty State View -->
      <div v-else class="h-full flex flex-col items-center justify-center text-zinc-600 space-y-3">
        <div class="w-14 h-14 rounded-2xl bg-zinc-900 border border-zinc-800 flex items-center justify-center text-zinc-500">
          <Radio class="w-7 h-7 stroke-1" />
        </div>
        <div class="text-center">
          <p class="text-sm font-semibold text-zinc-300">{{ t('term_ready_desc') }}</p>
        </div>
        <button
          @click="openNewPortDialog"
          class="flex items-center gap-1.5 px-4 py-2 rounded-lg bg-emerald-600 hover:bg-emerald-500 text-white text-xs font-semibold shadow transition-colors"
        >
          <Plus class="w-4 h-4" />
          <span>{{ t('term_add_session') }}</span>
        </button>
      </div>
    </div>

    <!-- Open New Port Modal Dialog -->
    <div
      v-if="isNewPortModalOpen"
      class="fixed inset-0 bg-black/70 backdrop-blur-xs z-50 flex items-center justify-center p-4"
    >
      <div class="bg-zinc-900 border border-zinc-800 rounded-xl w-full max-w-md shadow-2xl overflow-hidden animate-in fade-in zoom-in-95 duration-150">
        <!-- Dialog Header with Mode Switch -->
        <div class="px-5 py-3 border-b border-zinc-800 flex items-center justify-between">
          <div class="flex items-center gap-1 bg-zinc-950 p-1 rounded-lg border border-zinc-800">
            <button
              @click="newPortTabType = 'serial'"
              :class="newPortTabType === 'serial' ? 'bg-zinc-800 text-emerald-400 font-semibold shadow' : 'text-zinc-400 hover:text-zinc-200'"
              class="flex items-center gap-1.5 px-3 py-1 rounded-md text-xs transition-all"
            >
              <Radio class="w-3.5 h-3.5" />
              <span>{{ t('dialog_hardware_device') }}</span>
            </button>
            <button
              @click="newPortTabType = 'network'"
              :class="newPortTabType === 'network' ? 'bg-zinc-800 text-sky-400 font-semibold shadow' : 'text-zinc-400 hover:text-zinc-200'"
              class="flex items-center gap-1.5 px-3 py-1 rounded-md text-xs transition-all"
            >
              <Network class="w-3.5 h-3.5" />
              <span>{{ t('dialog_network_stream') }}</span>
            </button>
          </div>
          <button
            @click="isNewPortModalOpen = false"
            class="p-1 text-zinc-400 hover:text-zinc-200 hover:bg-zinc-800 rounded transition-colors"
          >
            <X class="w-4 h-4" />
          </button>
        </div>

        <!-- Dialog Body -->
        <div class="p-5 space-y-4">
          <!-- Network Mode Options -->
          <div v-if="newPortTabType === 'network'" class="space-y-3.5">
            <div>
              <label class="block text-xs text-zinc-300 mb-1.5">{{ t('dialog_protocol_mode') }}</label>
              <div class="grid grid-cols-3 gap-2">
                <button
                  type="button"
                  @click="networkMode = 'tcp_client'"
                  :class="networkMode === 'tcp_client' ? 'bg-sky-950 border-sky-500 text-sky-300' : 'bg-zinc-950 border-zinc-800 text-zinc-400 hover:border-zinc-700'"
                  class="flex flex-col items-center justify-center p-2 rounded-lg border text-xs transition-all"
                >
                  <Globe class="w-4 h-4 mb-1" />
                  <span class="font-semibold">{{ t('dialog_tcp_client') }}</span>
                  <span class="text-[10px] text-zinc-500">{{ t('dialog_tcp_client_desc') }}</span>
                </button>
                <button
                  type="button"
                  @click="networkMode = 'tcp_server'"
                  :class="networkMode === 'tcp_server' ? 'bg-indigo-950 border-indigo-500 text-indigo-300' : 'bg-zinc-950 border-zinc-800 text-zinc-400 hover:border-zinc-700'"
                  class="flex flex-col items-center justify-center p-2 rounded-lg border text-xs transition-all"
                >
                  <Network class="w-4 h-4 mb-1" />
                  <span class="font-semibold">{{ t('dialog_tcp_server') }}</span>
                  <span class="text-[10px] text-zinc-500">{{ t('dialog_tcp_server_desc') }}</span>
                </button>
                <button
                  type="button"
                  @click="networkMode = 'udp_socket'"
                  :class="networkMode === 'udp_socket' ? 'bg-emerald-950 border-emerald-500 text-emerald-300' : 'bg-zinc-950 border-zinc-800 text-zinc-400 hover:border-zinc-700'"
                  class="flex flex-col items-center justify-center p-2 rounded-lg border text-xs transition-all"
                >
                  <Radio class="w-4 h-4 mb-1" />
                  <span class="font-semibold">{{ t('dialog_udp_socket') }}</span>
                  <span class="text-[10px] text-zinc-500">{{ t('dialog_udp_socket_desc') }}</span>
                </button>
              </div>
            </div>

            <div class="grid grid-cols-3 gap-3">
              <div class="col-span-2">
                <label class="block text-xs text-zinc-300 mb-1">
                  {{ networkMode === 'tcp_server' ? t('dialog_local_bind_host') : t('dialog_remote_host') }}:
                </label>
                <input
                  v-model="networkHost"
                  type="text"
                  :placeholder="t('term_host_placeholder')"
                  class="w-full bg-zinc-950 border border-zinc-800 focus:border-sky-500 rounded-lg px-3 py-2 text-xs text-zinc-200 outline-none font-mono"
                />
              </div>
              <div>
                <label class="block text-xs text-zinc-300 mb-1">{{ t('dialog_port') }}</label>
                <input
                  v-model.number="networkPort"
                  type="number"
                  placeholder="8080"
                  class="w-full bg-zinc-950 border border-zinc-800 focus:border-sky-500 rounded-lg px-3 py-2 text-xs text-zinc-200 outline-none font-mono"
                />
              </div>
            </div>

            <div class="bg-sky-950/40 border border-sky-800/50 rounded-lg p-2.5 text-[11px] text-sky-300/90 space-y-1">
              <p class="font-semibold text-sky-200">{{ t('dialog_network_feature_title') }}</p>
              <p>{{ t('dialog_network_feature_1') }}</p>
              <p>{{ t('dialog_network_feature_2') }}</p>
            </div>
          </div>

          <!-- Port Selection (Serial / RTT Mode) -->
          <div v-else class="space-y-4">
            <div>
              <div class="flex items-center justify-between text-xs text-zinc-300 mb-1.5">
                <label>{{ t('dialog_target_serial') }}</label>
                <button
                  @click="refreshPortList"
                  class="flex items-center gap-1 text-[11px] text-emerald-400 hover:underline"
                >
                  <RefreshCw class="w-3 h-3" :class="{ 'animate-spin': isRefreshingPorts }" />
                  <span>{{ t('dialog_refresh') }}</span>
                </button>
              </div>
              <select
                v-model="newPortSelected"
                class="w-full bg-zinc-950 border border-zinc-800 focus:border-emerald-500 rounded-lg px-3 py-2 text-xs text-zinc-200 outline-none cursor-pointer"
              >
                <option v-if="availablePorts.length === 0" value="">{{ t('dialog_no_ports') }}</option>
                <option
                  v-for="p in availablePorts"
                  :key="p.port_name"
                  :value="p.port_name"
                  class="bg-zinc-900 text-zinc-200"
                >
                  {{ p.port_name }} ({{ p.description }})
                </option>
              </select>
            </div>

          <!-- Baud Rate (if not RTT) -->
          <div v-if="!newPortSelected.startsWith('RTT')">
            <label class="block text-xs text-zinc-300 mb-1.5">{{ t('dialog_baud_rate') }}</label>
            <BaudrateSelect v-model="newPortBaud" />
          </div>

          <!-- RTT Memory Scan Preset & Custom / Pack Options (if RTT) -->
          <div v-else class="space-y-3">
            <div>
              <div class="flex items-center justify-between text-xs text-zinc-300 mb-1.5">
                <label>{{ t('dialog_rtt_preset') }}</label>
                <button
                  @click="importPackForNewPortRtt"
                  :disabled="isNewPortImportingPack"
                  class="text-[11px] text-purple-400 hover:text-purple-300 hover:underline flex items-center gap-1"
                >
                  <FolderArchive class="w-3.5 h-3.5" />
                  <span>{{ t('dialog_rtt_import_pack') }}</span>
                </button>
              </div>
              <select
                v-model="newPortRttRamPreset"
                @change="(e: any) => {
                  const val = Number(e.target.value);
                  if (val !== -1) {
                    const found = rttRamPresets.find(p => p.start === val);
                    if (found) newPortRttRamSize = found.size;
                  }
                }"
                class="w-full bg-purple-950/70 border border-purple-800 focus:border-purple-500 rounded-lg px-3 py-2 text-xs text-purple-200 outline-none cursor-pointer font-mono"
              >
                <option v-for="p in rttRamPresets" :key="p.label" :value="p.start" class="bg-zinc-900 text-zinc-200">
                  ⚡ {{ p.label }}
                </option>
              </select>
            </div>

            <div v-if="newPortImportedPackInfo" class="text-[11px] text-emerald-400 font-mono bg-emerald-950/60 border border-emerald-800/60 rounded px-2.5 py-1.5">
              ✓ {{ t('term_pack_parsed_label') }}: {{ newPortImportedPackInfo }}
            </div>

            <!-- Model Selection dropdown if Pack imported -->
            <div v-if="newPortPackDevices.length > 0" class="bg-zinc-950 border border-purple-900/60 rounded-lg p-2.5 space-y-2">
              <div class="flex items-center justify-between text-xs text-zinc-300">
                <label class="font-semibold text-purple-300 text-[11px]">{{ t('dialog_rtt_select_chip') }} ({{ newPortPackDevices.length }}):</label>
                <input
                  v-model="newPortPackDeviceSearch"
                  type="text"
                  :placeholder="t('dialog_rtt_search_placeholder')"
                  class="bg-zinc-900 border border-zinc-800 focus:border-purple-500 rounded px-2 py-0.5 text-[11px] text-zinc-200 outline-none w-36"
                />
              </div>
              <select
                v-model="newPortSelectedPackDevice"
                @change="handleNewPortPackDeviceChange"
                class="w-full bg-zinc-900 border border-purple-800/80 focus:border-purple-500 rounded px-2.5 py-1.5 text-xs text-purple-200 outline-none font-mono cursor-pointer"
              >
                <option
                  v-for="d in filteredNewPortPackDevices"
                  :key="d.name"
                  :value="d.name"
                  class="bg-zinc-900 text-zinc-200"
                >
                  {{ d.name }} [{{ d.vendor }}] · RAM: {{ d.ram_start }} ({{ (d.ram_size / 1024).toFixed(0) }}KB)
                </option>
              </select>
            </div>

            <!-- Custom RAM / RTT block inputs when custom selected or pack imported -->
            <div v-if="newPortRttRamPreset === -1" class="bg-zinc-950 border border-zinc-800 rounded-lg p-3 space-y-2.5 font-mono text-xs">
              <div class="grid grid-cols-2 gap-2.5">
                <div>
                  <label class="block text-[11px] text-zinc-400 mb-1">{{ t('dialog_rtt_start_addr') }}</label>
                  <input
                    v-model="newPortRttCustomStartHex"
                    type="text"
                    placeholder="0x20000000"
                    class="w-full bg-zinc-900 border border-zinc-800 focus:border-purple-500 rounded px-2 py-1 text-purple-300 outline-none"
                  />
                </div>
                <div>
                  <label class="block text-[11px] text-zinc-400 mb-1">{{ t('dialog_rtt_size') }}</label>
                  <input
                    v-model="newPortRttCustomSizeHex"
                    type="text"
                    placeholder="0x20000"
                    class="w-full bg-zinc-900 border border-zinc-800 focus:border-purple-500 rounded px-2 py-1 text-purple-300 outline-none"
                  />
                </div>
              </div>

              <div>
                <label class="block text-[11px] text-zinc-400 mb-1">
                  {{ t('dialog_rtt_block_addr') }}
                </label>
                <input
                  v-model="newPortRttBlockAddrHex"
                  type="text"
                  :placeholder="t('dialog_rtt_block_placeholder')"
                  class="w-full bg-zinc-900 border border-zinc-800 focus:border-purple-500 rounded px-2 py-1 text-zinc-200 outline-none"
                />
              </div>
            </div>
          </div>
          </div>

          <div class="bg-zinc-950/80 border border-zinc-800 rounded-lg p-3 text-[11px] text-zinc-400 space-y-1">
            <p class="text-zinc-300 font-semibold">{{ t('dialog_multidevice_title') }}</p>
            <p>{{ t('dialog_multidevice_1') }}</p>
            <p>{{ t('dialog_multidevice_2') }}</p>
          </div>
        </div>

        <!-- Dialog Footer -->
        <div class="px-5 py-3.5 bg-zinc-950/60 border-t border-zinc-800 flex items-center justify-end gap-2">
          <button
            @click="isNewPortModalOpen = false"
            class="px-3 py-1.5 rounded-lg text-xs text-zinc-400 hover:text-zinc-200 hover:bg-zinc-800 transition-colors cursor-pointer"
          >
            {{ t('dialog_cancel') }}
          </button>
          <button
            @click="confirmOpenNewPort"
            :disabled="newPortTabType === 'serial' ? !newPortSelected : (!networkHost || !networkPort)"
            class="flex items-center gap-1.5 px-4 py-1.5 bg-emerald-600 hover:bg-emerald-500 text-white rounded-lg text-xs font-semibold transition-colors disabled:opacity-40 cursor-pointer"
          >
            <Power class="w-3.5 h-3.5" />
            <span>{{ newPortTabType === 'network' ? t('dialog_connect_network') : t('dialog_confirm_open') }}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
