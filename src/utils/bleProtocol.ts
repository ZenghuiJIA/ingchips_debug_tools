// Bluetooth Core, legacy two-wire DTM: command[15:14], channel[13:8], length[7:2], payload[1:0].
export function buildDtmCommand(mode: 'tx' | 'rx', channel: number, length: number, payload: string, phy: string): number[] {
  if (phy !== '1M') throw new Error('当前两线 DTM 支持 1M PHY；扩展 PHY 尚未接入');
  if (!Number.isInteger(channel) || channel < 0 || channel > 39) throw new Error('DTM 频点必须为 0~39');
  if (!Number.isInteger(length) || length < 0 || length > 63) throw new Error('当前 DTM 长度范围为 0~63 字节');
  const payloads: Record<string, number> = { prbs9: 0, '1111': 1, '1010': 2 };
  if (!(payload in payloads)) throw new Error('单载波属于厂商扩展，当前未接入');
  const word = ((mode === 'tx' ? 2 : 1) << 14) | (channel << 8) | (mode === 'tx' ? (length << 2) | payloads[payload] : 0);
  return [word >>> 8, word & 255];
}

export const DTM_TEST_END = [0xc0, 0x00];

const MAX_H4_BUFFER = 65536;

export class H4Decoder {
  private buffer = new Uint8Array(0);
  private head = 0;

  reset() {
    this.buffer = new Uint8Array(0);
    this.head = 0;
  }

  push(chunk: Uint8Array): Uint8Array[] {
    if (chunk.length === 0) return [];
    const unread = this.buffer.length - this.head;
    const total = unread + chunk.length;
    if (total > MAX_H4_BUFFER) {
      const keepChunk = chunk.length > 8192 ? chunk.subarray(chunk.length - 8192) : chunk;
      this.buffer = new Uint8Array(keepChunk);
      this.head = 0;
    } else {
      const next = new Uint8Array(total);
      if (unread > 0) next.set(this.buffer.subarray(this.head), 0);
      next.set(chunk, unread);
      this.buffer = next;
      this.head = 0;
    }

    const frames: Uint8Array[] = [];
    while (this.head < this.buffer.length) {
      const remaining = this.buffer.length - this.head;
      const type = this.buffer[this.head]!;
      const header = type === 1 ? 4 : type === 2 || type === 5 ? 5 : type === 3 ? 4 : type === 4 ? 3 : 0;
      if (!header) {
        this.head++;
        continue;
      }
      if (remaining < header) break;
      const length = type === 2 || type === 5
        ? this.buffer[this.head + 3]! | ((this.buffer[this.head + 4]! & (type === 5 ? 0x3f : 0xff)) << 8)
        : this.buffer[this.head + header - 1]!;
      if (length > MAX_H4_BUFFER) {
        // Resynchronize instead of waiting forever on a false header in noisy text streams.
        this.head++;
        continue;
      }
      if (remaining < header + length) break;
      frames.push(this.buffer.slice(this.head, this.head + header + length));
      this.head += header + length;
    }

    if (this.head >= this.buffer.length) {
      this.buffer = new Uint8Array(0);
      this.head = 0;
    } else if (this.head >= 4096) {
      this.buffer = this.buffer.slice(this.head);
      this.head = 0;
    }
    return frames;
  }
}
