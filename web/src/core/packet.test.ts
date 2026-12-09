import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { decodePacket, encodePacket, PacketError } from "./packet";

const fx = JSON.parse(readFileSync("../docs/contracts/fixtures/packets.json", "utf8")) as {
  valid: { b64: string; note: string }[];
  invalid: { b64: string; breaks: string }[];
};
const bytes = (b64: string) => new Uint8Array(Buffer.from(b64, "base64"));

describe("audio packet decode", () => {
  it("decodes the silence packet: no PCM, seq 7", () => {
    const p = decodePacket(bytes(fx.valid[0].b64));
    expect(p.silence).toBe(true);
    expect(p.pcm).toBeNull();
    expect(p.frames).toBe(128);
    expect(p.seq).toBe(7);
  });

  it("decodes the audio packet: 128 stereo frames of zeros, seq 8", () => {
    const p = decodePacket(bytes(fx.valid[1].b64));
    expect(p.silence).toBe(false);
    expect(p.seq).toBe(8);
    expect(p.pcm).toHaveLength(256);
    expect(p.pcm!.every((s) => s === 0)).toBe(true);
  });

  it.each(fx.invalid.map((i) => [i.breaks, i.b64]))("rejects: %s", (_why, b64) => {
    expect(() => decodePacket(bytes(b64))).toThrow(PacketError);
  });

  it("rejects a truncated header", () => {
    expect(() => decodePacket(new Uint8Array(8))).toThrow(PacketError);
  });

  // CORE-API section 6: a packet carries 128 frames, nothing else
  it("rejects a frame count other than 128", () => {
    expect(() => decodePacket(encodePacket({ frames: 256, seq: 1, captureUs: 0n, pcm: new Float32Array(512) }))).toThrow(PacketError);
  });

  it("round-trips flags, capture time and PCM scaling", () => {
    const pcm = new Float32Array(256);
    pcm[0] = 1; pcm[1] = -1; pcm[2] = 0.5;
    const enc = encodePacket({ flags: 6, frames: 128, seq: 0xffffffff, captureUs: 815533201n, pcm });
    expect(enc).toHaveLength(528);
    const p = decodePacket(enc);
    expect([p.fade, p.discontinuity, p.silence]).toEqual([true, true, false]);
    expect(p.seq).toBe(0xffffffff);
    expect(p.captureUs).toBe(815533201n);
    expect(p.pcm![1]).toBe(-1);
    expect(p.pcm![0]).toBeCloseTo(1, 4);
    expect(p.pcm![2]).toBeCloseTo(0.5, 4);
  });
});
