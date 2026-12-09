// Audio packet (CORE-API section 6): 16-byte header, then PCM s16 stereo interleaved. Little-endian.

export const PACKET_VERSION = 1;
export const HEADER_BYTES = 16;
export const FLAG_SILENCE = 1;
export const FLAG_FADE = 2;
export const FLAG_DISCONTINUITY = 4;
/** CORE-API section 6: every packet carries 128 frames, nothing else (say so rather than guess a layout) */
export const PACKET_FRAMES = 128;

export interface Packet {
  version: number;
  flags: number;
  silence: boolean;
  fade: boolean;
  discontinuity: boolean;
  frames: number;
  seq: number;
  /** microseconds on the server's monotonic clock */
  captureUs: bigint;
  /** stereo interleaved, frames * 2 samples in -1..1; null when silent */
  pcm: Float32Array | null;
}

export class PacketError extends Error {}

export function decodePacket(buf: ArrayBuffer | Uint8Array): Packet {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
  if (bytes.length < HEADER_BYTES) throw new PacketError(`packet too short: ${bytes.length} bytes`);
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = dv.getUint8(0);
  if (version !== PACKET_VERSION) throw new PacketError(`unsupported packet version ${version}`);
  const flags = dv.getUint8(1);
  const frames = dv.getUint16(2, true);
  if (frames !== PACKET_FRAMES) throw new PacketError(`packet has ${frames} frames, ${PACKET_FRAMES} expected`);
  const seq = dv.getUint32(4, true);
  const captureUs = dv.getBigUint64(8, true);
  const silence = (flags & FLAG_SILENCE) !== 0;
  let pcm: Float32Array | null = null;
  if (silence) {
    if (bytes.length !== HEADER_BYTES) throw new PacketError(`silent packet has ${bytes.length - HEADER_BYTES} extra bytes`);
  } else {
    const need = HEADER_BYTES + frames * 4;
    if (bytes.length !== need) throw new PacketError(`${frames} frames need ${need} bytes, got ${bytes.length}`);
    pcm = new Float32Array(frames * 2);
    for (let i = 0; i < pcm.length; i++) pcm[i] = dv.getInt16(HEADER_BYTES + i * 2, true) / 32768;
  }
  return {
    version, flags, silence, fade: (flags & FLAG_FADE) !== 0, discontinuity: (flags & FLAG_DISCONTINUITY) !== 0,
    frames, seq, captureUs, pcm,
  };
}

export interface PacketInit {
  flags?: number;
  frames: number;
  seq: number;
  captureUs: bigint;
  /** stereo interleaved Float32 (frames * 2); omit for a silent packet (sets the silence flag) */
  pcm?: Float32Array;
}

export function encodePacket(p: PacketInit): Uint8Array {
  const silent = p.pcm === undefined;
  if (!silent && p.pcm!.length !== p.frames * 2) throw new PacketError("pcm length must be frames * 2");
  const flags = (p.flags ?? 0) | (silent ? FLAG_SILENCE : 0);
  const out = new Uint8Array(HEADER_BYTES + (silent ? 0 : p.frames * 4));
  const dv = new DataView(out.buffer);
  dv.setUint8(0, PACKET_VERSION);
  dv.setUint8(1, flags);
  dv.setUint16(2, p.frames, true);
  dv.setUint32(4, p.seq >>> 0, true);
  dv.setBigUint64(8, p.captureUs, true);
  if (!silent) {
    for (let i = 0; i < p.pcm!.length; i++) {
      const s = Math.max(-1, Math.min(1, p.pcm![i]));
      dv.setInt16(HEADER_BYTES + i * 2, Math.round(s < 0 ? s * 32768 : s * 32767), true);
    }
  }
  return out;
}
