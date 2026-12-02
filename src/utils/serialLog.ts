import type { SerialLogItem, TriggerRule } from '../types';

export interface AnsiStyleState {
  fgIndex: number | null;
  fgColor: string | null;
  bgColor: string | null;
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  inverse: boolean;
}

export interface AnsiRun {
  text: string;
  fg?: string;
  bg?: string;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
  underline?: boolean;
  strike?: boolean;
  inverse?: boolean;
}

export interface StyledTextRun extends AnsiRun {
  mark: boolean;
}

// High-contrast palette tuned for the dark zinc-950 terminal viewport.
const ANSI_FG_STANDARD = [
  '#71717a', // 30 black (readable gray when standalone)
  '#f43f5e', // 31 red
  '#10b981', // 32 green
  '#f59e0b', // 33 yellow
  '#3b82f6', // 34 blue
  '#a855f7', // 35 magenta
  '#06b6d4', // 36 cyan
  '#e4e4e7', // 37 white
];

const ANSI_FG_BRIGHT = [
  '#71717a', // 90 bright black
  '#fb7185', // 91 bright red
  '#34d399', // 92 bright green
  '#fbbf24', // 93 bright yellow
  '#60a5fa', // 94 bright blue
  '#c084fc', // 95 bright magenta
  '#22d3ee', // 96 bright cyan
  '#ffffff', // 97 bright white
];

const ANSI_BG_STANDARD = [
  '#18181b', // 40 black
  '#dc2626', // 41 red
  '#16a34a', // 42 green
  '#ca8a04', // 43 yellow
  '#2563eb', // 44 blue
  '#9333ea', // 45 magenta
  '#0891b2', // 46 cyan
  '#d4d4d8', // 47 white
];

const ANSI_BG_BRIGHT = [
  '#52525b', // 100 bright black
  '#f43f5e', // 101 bright red
  '#22c55e', // 102 bright green
  '#facc15', // 103 bright yellow
  '#3b82f6', // 104 bright blue
  '#a855f7', // 105 bright magenta
  '#06b6d4', // 106 bright cyan
  '#fafafa', // 107 bright white
];

export function createDefaultAnsiState(): AnsiStyleState {
  return {
    fgIndex: null,
    fgColor: null,
    bgColor: null,
    bold: false,
    dim: false,
    italic: false,
    underline: false,
    strike: false,
    inverse: false,
  };
}

export function cloneAnsiState(state: AnsiStyleState): AnsiStyleState {
  return { ...state };
}

export function hasActiveAnsiState(state: AnsiStyleState): boolean {
  return state.fgIndex !== null ||
    state.fgColor !== null ||
    state.bgColor !== null ||
    state.bold ||
    state.dim ||
    state.italic ||
    state.underline ||
    state.strike ||
    state.inverse;
}

export function ansiStateKey(state: AnsiStyleState): string {
  if (!hasActiveAnsiState(state)) return '';
  return [
    state.fgIndex ?? '',
    state.fgColor ?? '',
    state.bgColor ?? '',
    state.bold ? 1 : 0,
    state.dim ? 1 : 0,
    state.italic ? 1 : 0,
    state.underline ? 1 : 0,
    state.strike ? 1 : 0,
    state.inverse ? 1 : 0,
  ].join('|');
}

function ansi256Color(code: number): string | null {
  if (!Number.isInteger(code) || code < 0 || code > 255) return null;
  if (code < 8) return ANSI_FG_STANDARD[code]!;
  if (code < 16) return ANSI_FG_BRIGHT[code - 8]!;
  if (code < 232) {
    const n = code - 16;
    const r = Math.floor(n / 36);
    const g = Math.floor((n % 36) / 6);
    const b = n % 6;
    const scale = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return `rgb(${scale(r)}, ${scale(g)}, ${scale(b)})`;
  }
  const gray = 8 + (code - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

function clampByte(v: number): number {
  if (!Number.isFinite(v)) return 0;
  return Math.max(0, Math.min(255, Math.round(v)));
}

function resolveForeground(state: AnsiStyleState): string | undefined {
  if (state.fgColor) return state.fgColor;
  if (state.fgIndex === null) return undefined;
  if (state.fgIndex === 0 && (state.bgColor !== null || state.inverse)) {
    return '#18181b';
  }
  if (state.fgIndex >= 8) return ANSI_FG_BRIGHT[state.fgIndex - 8];
  return state.bold ? ANSI_FG_BRIGHT[state.fgIndex] : ANSI_FG_STANDARD[state.fgIndex];
}

function applySgrParams(state: AnsiStyleState, rawParams: string): void {
  if (!rawParams) {
    Object.assign(state, createDefaultAnsiState());
    return;
  }
  const tokens = rawParams.split(';');
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]!;
    if (token.includes(':')) {
      const sub = token.split(':').map(x => (x === '' ? 0 : parseInt(x, 10)));
      const head = sub[0];
      if ((head === 38 || head === 48) && sub[1] === 5 && sub.length >= 3) {
        const c = ansi256Color(sub[2]!);
        if (c) {
          if (head === 38) { state.fgColor = c; state.fgIndex = null; }
          else { state.bgColor = c; }
        }
      } else if ((head === 38 || head === 48) && sub[1] === 2) {
        const offset = sub.length >= 6 ? 3 : 2;
        if (sub.length >= offset + 3) {
          const c = `rgb(${clampByte(sub[offset]!)}, ${clampByte(sub[offset + 1]!)}, ${clampByte(sub[offset + 2]!)})`;
          if (head === 38) { state.fgColor = c; state.fgIndex = null; }
          else { state.bgColor = c; }
        }
      }
      continue;
    }

    const code = token === '' ? 0 : parseInt(token, 10);
    if (!Number.isFinite(code)) continue;

    if (code === 0) {
      Object.assign(state, createDefaultAnsiState());
    } else if (code === 1) {
      state.bold = true;
    } else if (code === 2) {
      state.dim = true;
    } else if (code === 3) {
      state.italic = true;
    } else if (code === 4) {
      state.underline = true;
    } else if (code === 7) {
      state.inverse = true;
    } else if (code === 9) {
      state.strike = true;
    } else if (code === 21 || code === 22) {
      state.bold = false;
      state.dim = false;
    } else if (code === 23) {
      state.italic = false;
    } else if (code === 24) {
      state.underline = false;
    } else if (code === 27) {
      state.inverse = false;
    } else if (code === 29) {
      state.strike = false;
    } else if (code >= 30 && code <= 37) {
      state.fgIndex = code - 30;
      state.fgColor = null;
    } else if (code === 39) {
      state.fgIndex = null;
      state.fgColor = null;
    } else if (code >= 40 && code <= 47) {
      state.bgColor = ANSI_BG_STANDARD[code - 40]!;
    } else if (code === 49) {
      state.bgColor = null;
    } else if (code >= 90 && code <= 97) {
      state.fgIndex = 8 + (code - 90);
      state.fgColor = null;
    } else if (code >= 100 && code <= 107) {
      state.bgColor = ANSI_BG_BRIGHT[code - 100]!;
    } else if (code === 38 || code === 48) {
      const mode = parseInt(tokens[i + 1] ?? '', 10);
      if (mode === 5 && i + 2 < tokens.length) {
        const c = ansi256Color(parseInt(tokens[i + 2]!, 10));
        if (c) {
          if (code === 38) { state.fgColor = c; state.fgIndex = null; }
          else { state.bgColor = c; }
        }
        i += 2;
      } else if (mode === 2 && i + 4 < tokens.length) {
        const r = clampByte(parseInt(tokens[i + 2]!, 10));
        const g = clampByte(parseInt(tokens[i + 3]!, 10));
        const b = clampByte(parseInt(tokens[i + 4]!, 10));
        const c = `rgb(${r}, ${g}, ${b})`;
        if (code === 38) { state.fgColor = c; state.fgIndex = null; }
        else { state.bgColor = c; }
        i += 4;
      }
    }
  }
}

function buildAnsiRun(text: string, state: AnsiStyleState): AnsiRun {
  const run: AnsiRun = { text };
  const fg = resolveForeground(state);
  if (fg) run.fg = fg;
  if (state.bgColor) run.bg = state.bgColor;
  if (state.bold) run.bold = true;
  if (state.dim) run.dim = true;
  if (state.italic) run.italic = true;
  if (state.underline) run.underline = true;
  if (state.strike) run.strike = true;
  if (state.inverse) run.inverse = true;
  return run;
}

/**
 * Parse ANSI SGR color/style sequences into styled text runs and strip non-SGR control escapes.
 */
export function parseAnsiRuns(
  text: string,
  initialState?: AnsiStyleState,
): { runs: AnsiRun[]; endState: AnsiStyleState } {
  const state = initialState ? cloneAnsiState(initialState) : createDefaultAnsiState();
  if (!text) return { runs: [], endState: state };

  if (text.indexOf('\x1b') === -1 && text.indexOf('\x9b') === -1) {
    return { runs: [buildAnsiRun(text, state)], endState: state };
  }

  const runs: AnsiRun[] = [];
  let cursor = 0;
  const len = text.length;

  const pushPlain = (slice: string) => {
    if (!slice) return;
    const prev = runs[runs.length - 1];
    const next = buildAnsiRun(slice, state);
    if (
      prev &&
      prev.fg === next.fg &&
      prev.bg === next.bg &&
      prev.bold === next.bold &&
      prev.dim === next.dim &&
      prev.italic === next.italic &&
      prev.underline === next.underline &&
      prev.strike === next.strike &&
      prev.inverse === next.inverse
    ) {
      prev.text += slice;
    } else {
      runs.push(next);
    }
  };

  while (cursor < len) {
    const escIdx = text.indexOf('\x1b', cursor);
    const csi8Idx = text.indexOf('\x9b', cursor);
    let nextEsc = -1;
    if (escIdx !== -1 && csi8Idx !== -1) nextEsc = Math.min(escIdx, csi8Idx);
    else nextEsc = escIdx !== -1 ? escIdx : csi8Idx;

    if (nextEsc === -1) {
      pushPlain(text.slice(cursor));
      break;
    }
    if (nextEsc > cursor) {
      pushPlain(text.slice(cursor, nextEsc));
    }

    const isCsi8 = text.charCodeAt(nextEsc) === 0x9b;
    const nextChar = nextEsc + 1 < len ? text.charAt(nextEsc + 1) : '';

    if (isCsi8 || nextChar === '[') {
      let pos = isCsi8 ? nextEsc + 1 : nextEsc + 2;
      const paramStart = pos;
      while (pos < len) {
        const ch = text.charCodeAt(pos);
        if (ch >= 0x30 && ch <= 0x3f) {
          pos++;
        } else {
          break;
        }
      }
      const paramStr = text.slice(paramStart, pos);
      while (pos < len) {
        const ch = text.charCodeAt(pos);
        if (ch >= 0x20 && ch <= 0x2f) {
          pos++;
        } else {
          break;
        }
      }
      if (pos < len) {
        const finalCode = text.charCodeAt(pos);
        if (finalCode >= 0x40 && finalCode <= 0x7e) {
          if (finalCode === 0x6d && !/^[?>=]/.test(paramStr)) {
            applySgrParams(state, paramStr);
          }
          cursor = pos + 1;
          continue;
        }
      }
      // Incomplete CSI sequence: stop swallowing so line breaks or readable text aren't lost.
      cursor = isCsi8 ? nextEsc + 1 : (pos >= len ? len : nextEsc + 1);
      continue;
    }

    if (nextChar === ']') {
      // OSC sequence: ESC ] ... (BEL | ST)
      let pos = nextEsc + 2;
      const maxEnd = Math.min(len, pos + 1024);
      let terminated = false;
      while (pos < maxEnd) {
        const code = text.charCodeAt(pos);
        if (code === 0x07) {
          pos += 1;
          terminated = true;
          break;
        }
        if (code === 0x1b && pos + 1 < len && text.charAt(pos + 1) === '\\') {
          pos += 2;
          terminated = true;
          break;
        }
        if (code === 0x0a || code === 0x0d) break;
        pos++;
      }
      cursor = terminated ? pos : nextEsc + 2;
      continue;
    }

    if (nextChar && '()*+'.includes(nextChar) && nextEsc + 2 < len) {
      cursor = nextEsc + 3;
      continue;
    }

    if (nextChar && nextChar.charCodeAt(0) >= 0x3d && nextChar.charCodeAt(0) <= 0x5f) {
      cursor = nextEsc + 2;
      continue;
    }

    cursor = nextEsc + 1;
  }

  return { runs, endState: state };
}

export function stripAnsi(text: string): string {
  if (!text || (text.indexOf('\x1b') === -1 && text.indexOf('\x9b') === -1)) {
    return text;
  }
  const { runs } = parseAnsiRuns(text);
  return runs.map(r => r.text).join('');
}

const HEX_LUT: string[] = Array.from({ length: 256 }, (_, i) => i.toString(16).padStart(2, '0').toUpperCase());

function hexNibble(code: number): number {
  if (code >= 48 && code <= 57) return code - 48;
  if (code >= 65 && code <= 70) return code - 55;
  if (code >= 97 && code <= 102) return code - 87;
  return -1;
}

export function hexToBytes(hex: string): Uint8Array {
  const pairCount = hex.length >> 1;
  if (pairCount === 0) return new Uint8Array(0);
  const out = new Uint8Array(pairCount);
  let outIdx = 0;
  for (let i = 0; i + 1 < hex.length; i += 2) {
    const hi = hexNibble(hex.charCodeAt(i));
    const lo = hexNibble(hex.charCodeAt(i + 1));
    out[outIdx++] = hi >= 0 && lo >= 0 ? (hi << 4) | lo : 0;
  }
  return out;
}

export function formatHexBytes(hex: string): string {
  const pairCount = hex.length >> 1;
  if (pairCount === 0) return '';
  let out = '';
  for (let i = 0; i + 1 < hex.length; i += 2) {
    const hi = hexNibble(hex.charCodeAt(i));
    const lo = hexNibble(hex.charCodeAt(i + 1));
    const byte = hi >= 0 && lo >= 0 ? (hi << 4) | lo : 0;
    out += HEX_LUT[byte] + ' ';
  }
  return out;
}

export function appendBoundedLogBatch(
  logs: SerialLogItem[],
  items: SerialLogItem[],
  maxBytes = 1024 * 1024,
): SerialLogItem[] {
  if (items.length === 0) return logs;
  const maxChars = 16384;
  const next = [...logs];
  let totalBytes = 0;
  for (let i = 0; i < next.length; i++) {
    totalBytes += next[i]!.text.length * 2 + 128;
  }

  for (let i = 0; i < items.length; i++) {
    const item = items[i]!;
    const incoming = item.text.length > maxChars
      ? '[显示已截断；完整数据请启用后台录制]\n' + item.text.slice(-maxChars)
      : item.text;
    const previous = next[next.length - 1];
    const sameSession = !previous?.sessionId || !item.sessionId || previous.sessionId === item.sessionId;
    if (
      item.type === 'rx' &&
      previous?.type === 'rx' &&
      sameSession &&
      !/[\r\n]$/.test(previous.text) &&
      previous.text.length + incoming.length <= maxChars
    ) {
      next[next.length - 1] = { ...previous, text: previous.text + incoming };
      totalBytes += incoming.length * 2;
    } else {
      next.push({ ...item, text: incoming });
      totalBytes += incoming.length * 2 + 128;
    }
  }

  let remove = 0;
  while ((next.length - remove > 1200 || totalBytes > maxBytes) && remove < next.length) {
    totalBytes -= next[remove]!.text.length * 2 + 128;
    remove++;
  }
  return remove > 0 ? next.slice(remove) : next;
}

export function appendBoundedLog(logs: SerialLogItem[], item: SerialLogItem, maxBytes = 1024 * 1024): SerialLogItem[] {
  return appendBoundedLogBatch(logs, [item], maxBytes);
}
export function filterLogs(logs: SerialLogItem[], include: string, exclude: string, regex: boolean) {
  const match = (query: string) => regex ? (text: string) => new RegExp(query, 'i').test(text) : (text: string) => text.toLowerCase().includes(query.toLowerCase());
  const inc = include ? match(include) : null, exc = exclude ? match(exclude) : null;
  // Compile eagerly so invalid expressions surface even for an empty log.
  if (regex) { if (include) new RegExp(include); if (exclude) new RegExp(exclude); }
  return logs.filter(row => {
    const clean = stripAnsi(row.text);
    return (!inc || inc(clean)) && (!exc || !exc(clean));
  });
}
export function highlightParts(text: string, query: string): { text: string; mark: boolean }[] {
  if (!query) return [{ text, mark: false }];
  const result = []; let at = 0; const lower = text.toLowerCase(), needle = query.toLowerCase();
  for (let n = 0; n < 1000; n++) {
    const pos = lower.indexOf(needle, at);
    if (pos < 0) break;
    if (pos > at) result.push({ text: text.slice(at, pos), mark: false });
    result.push({ text: text.slice(pos, pos + query.length), mark: true }); at = pos + query.length;
  }
  if (at < text.length) result.push({ text: text.slice(at), mark: false });
  return result;
}

export function highlightAnsiRuns(
  text: string,
  query: string,
  initialState?: AnsiStyleState,
): StyledTextRun[] {
  const { runs } = parseAnsiRuns(text, initialState);
  if (runs.length === 0) return [];
  if (!query) {
    return runs.map(run => ({ ...run, mark: false }));
  }

  const plain = runs.map(r => r.text).join('');
  const spans: [number, number][] = [];
  const lower = plain.toLowerCase();
  const needle = query.toLowerCase();
  let at = 0;
  for (let n = 0; n < 1000; n++) {
    const pos = lower.indexOf(needle, at);
    if (pos < 0) break;
    spans.push([pos, pos + query.length]);
    at = pos + query.length;
  }
  if (spans.length === 0) {
    return runs.map(run => ({ ...run, mark: false }));
  }

  const result: StyledTextRun[] = [];
  let spanIdx = 0;
  let globalOffset = 0;

  for (const run of runs) {
    const runStart = globalOffset;
    const runEnd = runStart + run.text.length;
    let cursor = 0;

    while (spanIdx < spans.length) {
      const [mStart, mEnd] = spans[spanIdx]!;
      if (mEnd <= runStart + cursor) {
        spanIdx++;
        continue;
      }
      if (mStart >= runEnd) break;

      const localStart = Math.max(cursor, mStart - runStart);
      const localEnd = Math.min(run.text.length, mEnd - runStart);
      if (localStart > cursor) {
        result.push({ ...run, text: run.text.slice(cursor, localStart), mark: false });
      }
      if (localEnd > localStart) {
        result.push({ ...run, text: run.text.slice(localStart, localEnd), mark: true });
      }
      cursor = localEnd;
      if (mEnd <= runEnd) spanIdx++;
      else break;
    }

    if (cursor < run.text.length) {
      result.push({ ...run, text: run.text.slice(cursor), mark: false });
    }
    globalOffset = runEnd;
  }

  return result;
}

export function formatLogsForCopy(logs: SerialLogItem[], showTimestamps: boolean): string {
  if (logs.length === 0) return '';
  return logs
    .map(item => {
      const clean = stripAnsi(item.text).replace(/\r\n/g, '\n').replace(/\r?\n$/, '');
      if (!showTimestamps && item.type === 'rx') {
        return clean;
      }
      const ts = showTimestamps ? `[${item.timestamp}] ` : '';
      return `${ts}[${item.type.toUpperCase()}] ${clean}`;
    })
    .join('\n');
}

export async function copyToClipboard(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // Fallback for WebView2 / focus / insecure origin restrictions.
    }
  }
  if (typeof document !== 'undefined' && typeof document.execCommand === 'function') {
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.setAttribute('readonly', '');
    textarea.style.position = 'fixed';
    textarea.style.opacity = '0';
    textarea.style.left = '-9999px';
    document.body.appendChild(textarea);
    textarea.select();
    textarea.setSelectionRange(0, textarea.value.length);
    let copied = false;
    try {
      copied = document.execCommand('copy');
    } finally {
      document.body.removeChild(textarea);
    }
    if (copied) return;
  }
  throw new Error('无法写入剪贴板，请使用 Ctrl+C 手动复制');
}
/** One cursor per rule. Input is decoded RX, never the formatted HEX view. */
export class TriggerMatcher {
  private states = new Map<string, { key: string; pending: string }>();
  reset() { this.states.clear(); }
  feed(text: string, rules: TriggerRule[]): TriggerRule[] {
    const hits: TriggerRule[] = [];
    const ids = new Set(rules.map(r => r.id));
    for (const id of this.states.keys()) if (!ids.has(id)) this.states.delete(id);
    for (const rule of rules) {
      if (!rule.enabled) { this.states.delete(rule.id); continue; }
      if (!rule.matchPattern) throw new Error('触发规则不能为空');
      const key = rule.matchType + ':' + rule.matchPattern;
      const old = this.states.get(rule.id);
      let pending = (old?.key === key ? old.pending : '') + text;
      if (pending.length > 65536) throw new Error('触发匹配窗口超过 64K 字符，请缩小匹配范围');
      const regex = rule.matchType === 'regex' ? new RegExp(rule.matchPattern) : null;
      for (let n = 0; n < 100; n++) {
        const found = regex?.exec(pending);
        const start = regex ? (found?.index ?? -1) : pending.indexOf(rule.matchPattern);
        if (start < 0) break;
        const length = regex ? found![0].length : rule.matchPattern.length;
        if (!length) throw new Error('触发正则不允许空匹配');
        pending = pending.slice(start + length);
        rule.hits++; rule.lastTriggerTime = new Date().toISOString(); hits.push({ ...rule });
        if (rule.mode === 'once') { rule.enabled = false; break; }
      }
      // Contains patterns only need their possible suffix. Regex retains the bounded window.
      if (!regex) pending = pending.slice(-Math.max(1, rule.matchPattern.length - 1));
      this.states.set(rule.id, { key, pending });
    }
    return hits;
  }
}
