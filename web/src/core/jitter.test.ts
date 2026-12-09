import { describe, expect, it } from "vitest";
import { ADAPT_MS, JitterBuffer, PACKET_FRAMES, SAMPLE_RATE, TARGET_MS, type JitterPacket } from "./jitter";

const pkt = (seq: number, value: number, extra: Partial<JitterPacket> = {}): JitterPacket => ({
  seq, frames: 128, silence: false, discontinuity: false, captureUs: seq * 2667, pcm: new Float32Array(256).fill(value), ...extra,
});
const pull = (b: JitterBuffer, n = 128) => {
  const l = new Float32Array(n).fill(9), r = new Float32Array(n).fill(9);
  b.pull(l, r, n);
  return l;
};
const fill = (b: JitterBuffer, from: number, count: number, value: number) => {
  for (let i = 0; i < count; i++) b.push(pkt(from + i, value));
};

// A click is a step no steady signal makes, so the tests use a sine: 1500 Hz is exactly four cycles per 128-frame
// packet, so repeating the last packet continues the waveform and any bigger step than the sine's own is a jump.
const AMP = 0.25;
const SINE_HZ = 1500;
/** the largest step between two neighbouring samples of the sine itself */
const SINE_STEP = 2 * AMP * Math.sin((Math.PI * SINE_HZ) / SAMPLE_RATE);
const sine = (seq: number): JitterPacket => tone(seq, SINE_HZ);
/** a sine packet of any frequency: 100 and 441 Hz are not periodic in 128 frames, so a wrap in a repeat jumps */
const tone = (seq: number, hz: number): JitterPacket => {
  const pcm = new Float32Array(PACKET_FRAMES * 2);
  for (let i = 0; i < PACKET_FRAMES; i++) {
    const v = AMP * Math.sin((2 * Math.PI * hz * (seq * PACKET_FRAMES + i)) / SAMPLE_RATE);
    pcm[i * 2] = v;
    pcm[i * 2 + 1] = v;
  }
  return { seq, frames: PACKET_FRAMES, silence: false, discontinuity: false, captureUs: seq * 2667, pcm };
};
/** the largest step between two neighbouring samples of a sine of that frequency */
const toneStep = (hz: number) => 2 * AMP * Math.sin((Math.PI * hz) / SAMPLE_RATE);
/** the largest step between neighbouring samples from `from` on */
const maxStep = (xs: ArrayLike<number>, from = 1) => {
  let m = 0;
  for (let i = Math.max(1, from); i < xs.length; i++) m = Math.max(m, Math.abs(xs[i] - xs[i - 1]));
  return m;
};
/** pulls `blocks` 128-frame blocks and appends what came out */
const play = (b: JitterBuffer, blocks: number, out: number[] = []): number[] => {
  for (let i = 0; i < blocks; i++) out.push(...pull(b));
  return out;
};
/** frames still unplayed in the buffer */
const unplayed = (b: JitterBuffer) => Math.round((b.stats().buffer_ms * SAMPLE_RATE) / 1000);

describe("jitter buffer", () => {
  it.each(["safer", "balanced", "faster"] as const)("mode %s: silence until the target is buffered, then audio", (mode) => {
    const b = new JitterBuffer(mode);
    expect(b.stats().target_ms).toBe(TARGET_MS[mode]);
    expect(TARGET_MS.safer).toBeGreaterThan(TARGET_MS.balanced);
    expect(TARGET_MS.balanced).toBeGreaterThan(TARGET_MS.faster);
    let seq = 0;
    while (b.stats().buffer_ms < TARGET_MS[mode] - 3) {
      b.push(pkt(seq++, 0.5));
      expect(pull(b)[0]).toBe(0);
    }
    b.push(pkt(seq++, 0.5));
    b.push(pkt(seq++, 0.5));
    expect(pull(b)[0]).toBe(0.5);
    expect(b.stats().underruns).toBe(0);
  });

  it("an underrun plays silence, is counted once, and recovers after refilling to the target", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 8, 0.5);
    let audible = 0;
    for (let i = 0; i < 12; i++) if (pull(b)[0] === 0.5) audible++;
    expect(audible).toBe(8);
    expect(b.stats().underruns).toBe(1);
    expect(pull(b).every((s) => s === 0)).toBe(true);
    expect(b.stats().underruns).toBe(1); // still refilling: no second count
    expect(b.stats().target_ms).toBe(TARGET_MS.faster); // in the first seconds a dropout teaches nothing
    fill(b, 8, 8, 0.25);
    const back = pull(b);
    expect(back[0]).toBeLessThan(0.25 * 0.05); // it comes back quiet (the underrun fades in over 2 ms)...
    expect(back[96]).toBe(0.25); // ...and is at its level by then
    expect(b.stats().underruns).toBe(1);
  });

  /** a steady stream: one packet in, one 128-frame pull out, for some seconds */
  const run = (b: JitterBuffer, seq: number, seconds: number, value = 0.5) => {
    const n = Math.round(seconds * 375);
    for (let i = 0; i < n; i++) { b.push(pkt(seq + i, value)); pull(b); }
    return seq + n;
  };

  it.each(["safer", "balanced", "faster"] as const)("mode %s: on a steady stream the unused buffer is cut after some seconds and the target comes down, with no dropout", (mode) => {
    const b = new JitterBuffer(mode);
    fill(b, 0, Math.ceil(TARGET_MS[mode] / 2.667) + 1, 0.5);
    const seq = run(b, 100, 18);
    expect(b.stats().buffer_ms).toBeGreaterThan(TARGET_MS[mode] - 6); // not yet: a rare gap may not have shown in 18 s
    run(b, seq, 16);
    const s = b.stats();
    expect(s.buffer_ms).toBeLessThanOrEqual(ADAPT_MS[mode].margin + 3);
    expect(s.buffer_ms).toBeGreaterThanOrEqual(ADAPT_MS[mode].margin - 3);
    expect(s.target_ms).toBeLessThan(TARGET_MS[mode]);
    expect(s.target_ms).toBeGreaterThanOrEqual(ADAPT_MS[mode].min);
    expect(s.underruns).toBe(0);
    expect(s.late).toBe(0); // a cut is not a late packet
    expect(pull(b)[0]).toBeCloseTo(0.5, 5); // the cut blends audio with audio: no hole
  });

  it("jitter is kept: a stream that arrives in bursts keeps the reserve its worst gap needs", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 16, 0.5);
    let seq = 16;
    for (let i = 0; i < 375 * 20; i++) {
      if (i % 6 === 5) { fill(b, seq, 6, 0.5); seq += 6; } // six packets at once every 16 ms
      pull(b);
    }
    expect(b.stats().underruns).toBe(0);
    expect(b.stats().target_ms).toBeLessThanOrEqual(TARGET_MS.balanced);
  });

  it("a Wi-Fi that stalls for 50 ms every 20 s: the buffer learns the gap from the first dropout and holds it from then on", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 16, 0.5);
    let seq = 16;
    let owed = 0;
    let atFourMinutes = -1;
    for (let i = 0; i < 375 * 60 * 9; i++) {
      const stalled = i % (375 * 20) >= 375 * 19 && i % (375 * 20) < 375 * 19 + 19; // 19 packets = 50 ms
      owed++;
      if (!stalled) { fill(b, seq, owed, 0.5); seq += owed; owed = 0; }
      pull(b);
      if (i === 375 * 60 * 4) atFourMinutes = b.stats().underruns;
    }
    const s = b.stats();
    expect(atFourMinutes).toBeGreaterThanOrEqual(1);
    expect(atFourMinutes).toBeLessThanOrEqual(2);
    expect(s.underruns).toBe(atFourMinutes); // none in the five minutes after
    expect(s.target_ms).toBeGreaterThan(50);
    expect(s.target_ms).toBeLessThan(90);
    expect(s.buffer_ms).toBeLessThan(90);
  });

  it("after an underrun the buffer is not cut again for a while, and the reserve it keeps is larger", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 9, 0.5);
    let seq = run(b, 9, 34); // cut down to the margin
    const lean = b.stats().buffer_ms;
    for (let i = 0; i < 12; i++) pull(b); // the stream stalls: an underrun
    expect(b.stats().underruns).toBe(1);
    b.push(pkt(seq++, 0.5));
    const raised = b.stats().target_ms;
    expect(raised).toBeGreaterThan(TARGET_MS.faster);
    const n = Math.ceil(raised / 2.667) + 1;
    fill(b, seq, n, 0.5);
    seq = run(b, seq + n, 9); // inside the hold: nothing is cut
    expect(b.stats().target_ms).toBe(raised);
    run(b, seq, 60);
    expect(b.stats().underruns).toBe(1);
    expect(b.stats().buffer_ms).toBeGreaterThan(lean + 2); // the learned reserve is still kept
  });

  it("larger pull blocks: the buffer keeps that much more and refills before it plays on, with no dropout", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 16, 0.5);
    const seq = run(b, 16, 34); // lean: cut down to the margin of 128-frame pulls
    const lean = b.stats().target_ms;
    b.widen(1024);
    expect(b.stats().target_ms).toBeCloseTo(lean + 1024 / 48, 5);
    expect(pull(b, 512)[0]).toBe(0); // refilling
    fill(b, seq, 12, 0.5);
    expect(pull(b, 512)[0]).toBe(0.5);
    expect(pull(b, 512)[0]).toBe(0.5); // two blocks at once are held
    expect(b.stats().underruns).toBe(0);
  });

  it("a lost connection is not jitter: the underrun before a restart of the stream leaves the target as it was", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 16, 0.5);
    run(b, 16, 5);
    for (let i = 0; i < 400; i++) pull(b); // the socket died: the buffer runs dry and stays dry for a second
    expect(b.stats().underruns).toBe(1);
    expect(b.stats().target_ms).toBeGreaterThan(TARGET_MS.balanced);
    b.reset(); // the new socket is open
    fill(b, 5000, 16, 0.25);
    expect(b.stats().target_ms).toBe(TARGET_MS.balanced);
    expect(pull(b)[0]).toBe(0.25);
  });

  it("a discontinuity drops the buffered audio and refills to the target", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 8, 0.5);
    b.push(pkt(8, 0.9, { discontinuity: true }));
    expect(b.stats().buffer_ms).toBeCloseTo(2.667, 2);
    expect(pull(b)[0]).toBe(0);
    for (let i = 9; i < 16; i++) b.push(pkt(i, 0.9));
    expect(pull(b)[0]).toBeCloseTo(0.9, 5);
    expect(b.stats().lost).toBe(0);
  });

  it("silence packets play as silence without an underrun", () => {
    const b = new JitterBuffer("faster");
    for (let i = 0; i < 10; i++) b.push(pkt(i, 0, { silence: true, pcm: null }));
    expect(pull(b).every((s) => s === 0)).toBe(true);
    expect(b.stats().buffer_ms).toBeCloseTo(10 * 2.667 - 2.667, 1);
    expect(b.stats().underruns).toBe(0);
  });

  it("counts lost packets from a sequence gap and drops late ones", () => {
    const b = new JitterBuffer("faster");
    b.push(pkt(0, 0.5));
    b.push(pkt(3, 0.5));
    expect(b.stats().lost).toBe(2);
    b.push(pkt(2, 0.5));
    expect(b.stats().late).toBe(1);
    expect(b.stats().lost).toBe(2);
  });

  it("the sequence number wraps at 2^32 without loss", () => {
    const b = new JitterBuffer("faster");
    for (const s of [0xfffffffe, 0xffffffff, 0, 1]) b.push(pkt(s, 0.5));
    expect(b.stats().lost).toBe(0);
    expect(b.stats().late).toBe(0);
  });

  it("a burst past twice the target is trimmed back to the target (latency never builds up)", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 40, 0.5);
    expect(b.stats().buffer_ms).toBeLessThanOrEqual(TARGET_MS.faster * 2);
    expect(b.stats().late).toBeGreaterThan(0);
  });

  it("switching to a shorter mode cuts the buffer to the new target at once", () => {
    const b = new JitterBuffer("safer");
    fill(b, 0, 30, 0.5);
    pull(b);
    b.setMode("faster");
    expect(b.stats().buffer_ms).toBeLessThanOrEqual(TARGET_MS.faster + 1);
    expect(pull(b)[0]).toBe(0.5);
  });

  // CORE-API 8 and 11 wave 3: after a sound gap the phone ramps its own output, from safe start to its level, over
  // fade_in_ms. It runs here, so both audio paths (the AudioWorklet and the ScriptProcessor fallback) get it.
  it("a phone's own safe start ramps the output from the safe level up to its level, smoothly, over fade_in_ms", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 20, 0.5);
    expect(pull(b)[0]).toBe(0.5); // playing at unity
    b.setRamp(-20, 500); // the shortest fade-in the engine allows, 500 ms = 24000 frames
    expect(pull(b)[0]).toBeCloseTo(0.05, 4); // -20 dB at the first sample: it comes back quiet
    let seq = 20;
    let pulled = 128;
    let last = 0.05;
    while (pulled <= 24000) {
      b.push(pkt(seq++, 0.5));
      const v = pull(b)[0];
      expect(v).toBeGreaterThanOrEqual(last - 1e-6); // only upwards
      expect(v - last).toBeLessThan(0.01); // one block is a small step: no click
      last = v;
      pulled += 128;
    }
    b.push(pkt(seq++, 0.5));
    expect(pull(b)[0]).toBeCloseTo(0.5, 4); // its own level again at fade_in_ms
    expect(b.stats().underruns).toBe(0);
  });

  it("a reset in the middle of a ramp keeps it running: the gain stays continuous, it never jumps to unity", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 20, 0.5);
    pull(b);
    b.setRamp(-20, 500); // 500 ms = 24000 frames, half of it still to come
    const first = pull(b)[0];
    expect(first).toBeCloseTo(0.05, 4); // the phone's own safe start is under way
    let seq = 20;
    let last = first;
    for (let pulled = 256; pulled <= 12000; pulled += 128) {
      b.push(pkt(seq++, 0.5));
      last = pull(b)[0];
    }
    b.reset(); // /audio closed and opened again: the ramp in flight goes on, it is not dropped
    seq = 5000; // the stream starts again: a forward jump in the sequence numbers, not a resync
    fill(b, seq, 20, 0.5);
    seq += 20;
    const after = pull(b)[0];
    expect(after, "the reset ended the ramp early: the output jumped up").toBeLessThan(0.3);
    expect(after).toBeGreaterThanOrEqual(last - 1e-6); // only upwards
    expect(after - last).toBeLessThan(0.01); // no step larger than the ramp's own: no click
    // and it still rises to its own level, fade_in_ms after it started
    let v = after;
    for (let pulled = 256; pulled <= 12000; pulled += 128) {
      b.push(pkt(seq++, 0.5));
      v = pull(b)[0];
      expect(v).toBeGreaterThanOrEqual(last - 1e-6);
      last = v;
    }
    for (let i = 0; i < 600 && v < 0.4999; i++) {
      b.push(pkt(seq++, 0.5));
      v = pull(b)[0];
    }
    expect(v).toBeCloseTo(0.5, 3);
  });

  it("a ramp that is dropped leaves the output at its level at once", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 20, 0.5);
    pull(b);
    b.setRamp(-20, 4000);
    expect(pull(b)[0]).toBeCloseTo(0.05, 4);
    b.setRamp(0, 0);
    expect(pull(b)[0]).toBeCloseTo(0.5, 4);
  });

  // CORE-API 11 "2026-11-28 smoothing on the phone": a short loss repeats the last packet with a gain falling to
  // silence (the timeline is kept, so the delay does not change) and the next packet fades in over 2 ms.
  it("one lost packet is concealed with the last packet: no click, and the buffer level is the same as with no loss", () => {
    const b = new JitterBuffer("balanced");
    const kept = new JitterBuffer("balanced"); // the same stream with nothing lost
    let seq = 0;
    for (let i = 0; i < 20; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
    }
    const out = play(b, 3);
    play(kept, 3);
    // one block per packet slot: a slot with no packet is a lost one, and it is played as well (time goes on)
    for (let i = 0; i < 10; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
      play(b, 1, out);
      play(kept, 1);
    }
    kept.push(sine(seq)); // the stream that lost nothing has this packet...
    seq++;
    play(b, 1, out); // ...and this slot is played on both sides
    play(kept, 1);
    for (let i = 0; i < 10; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
      play(b, 1, out);
      play(kept, 1);
    }
    expect(b.stats().lost).toBe(1);
    expect(b.stats().underruns).toBe(0);
    // the concealed packet takes the lost packet's place in time: the buffer holds what it would have held
    expect(b.stats().buffer_ms).toBeCloseTo(kept.stats().buffer_ms, 5);
    expect(maxStep(out)).toBeLessThanOrEqual(SINE_STEP * 1.5);
  });

  it("four lost packets: the concealment falls to silence and the next packet fades back in", () => {
    const b = new JitterBuffer("balanced");
    let seq = 0;
    for (let i = 0; i < 20; i++) b.push(sine(seq++));
    const out = play(b, 3);
    for (let i = 0; i < 10; i++) {
      b.push(sine(seq++));
      play(b, 1, out);
    }
    const at = out.length;
    const lead = unplayed(b); // the frames still ahead of the loss
    seq += 4;
    for (let i = 0; i < 25; i++) {
      b.push(sine(seq++));
      play(b, 1, out);
    }
    expect(b.stats().lost).toBe(4);
    expect(b.stats().underruns).toBe(0);
    expect(maxStep(out)).toBeLessThanOrEqual(SINE_STEP * 1.5);
    const peak = (k: number) =>
      Math.max(...out.slice(at + lead + k * PACKET_FRAMES, at + lead + (k + 1) * PACKET_FRAMES).map(Math.abs));
    expect(peak(0)).toBeGreaterThan(peak(1)); // the repeated packet fades away...
    expect(peak(1)).toBeGreaterThan(peak(2));
    expect(peak(2)).toBeGreaterThan(peak(3));
    expect(peak(3)).toBeLessThan(AMP * 0.3); // ... down to silence
    expect(Math.abs(out[at + lead + 4 * PACKET_FRAMES - 1])).toBe(0);
    const first = at + lead + 4 * PACKET_FRAMES; // and the next packet starts quiet
    expect(Math.max(...out.slice(first, first + 16).map(Math.abs))).toBeLessThan(AMP * 0.2);
    expect(Math.max(...out.slice(first + 96, first + PACKET_FRAMES).map(Math.abs))).toBeGreaterThan(AMP * 0.5);
  });

  it("six lost packets insert nothing: the tail fades out and the next packet fades back in, with no click", () => {
    const b = new JitterBuffer("balanced");
    const kept = new JitterBuffer("balanced");
    let seq = 0;
    for (let i = 0; i < 20; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
    }
    const out = play(b, 3);
    play(kept, 3);
    for (let i = 0; i < 6; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
      play(b, 1, out);
      play(kept, 1);
    }
    for (let i = 0; i < 6; i++) {
      kept.push(sine(seq)); // the stream that lost nothing has these packets
      seq++;
      play(b, 1, out); // six slots with no packet
      play(kept, 1);
    }
    const at = out.length;
    const lead = unplayed(b); // the frames still ahead of the gap
    for (let i = 0; i < 25; i++) {
      b.push(sine(seq));
      kept.push(sine(seq));
      seq++;
      play(b, 1, out);
      play(kept, 1);
    }
    expect(b.stats().lost).toBe(6);
    expect(b.stats().underruns).toBe(0);
    expect(maxStep(out)).toBeLessThanOrEqual(SINE_STEP * 1.5);
    // nothing is inserted for a long gap: the buffer is six packets shorter than the stream that never lost one
    expect(unplayed(b)).toBe(unplayed(kept) - 6 * PACKET_FRAMES);
    expect(Math.abs(out[at + lead - 1])).toBe(0); // the last frame before the gap faded to silence
    expect(Math.abs(out[at + lead])).toBeLessThan(AMP * 0.05); // and the new packet came back in from there
  });

  it("an underrun fades the last frames out before the silence and fades back in on resume", () => {
    const b = new JitterBuffer("faster");
    for (let i = 0; i < 8; i++) b.push(sine(i));
    const out: number[] = [];
    // pulls of 100 frames, not a packet's length: the buffer runs dry inside a block, so it has frames to fade
    for (let i = 0; i < 11; i++) out.push(...pull(b, 100));
    play(b, 2, out);
    expect(b.stats().underruns).toBe(1);
    expect(b.stats().buffer_ms).toBe(0);
    const at = 11 * 100; // the block that ran dry: 24 frames played, 76 of silence after them
    expect(Math.abs(out[at - 1])).toBe(0); // it ends quiet, not cut
    expect(Math.max(...out.slice(at - 16, at).map(Math.abs))).toBeLessThan(AMP * 0.2);
    expect(out.slice(at).every((s) => s === 0)).toBe(true);
    for (let i = 0; i < 8; i++) b.push(sine(8 + i));
    const back = play(b, 4);
    expect(Math.max(...back.slice(0, 16).map(Math.abs))).toBeLessThan(AMP * 0.2); // it comes back quiet
    expect(Math.max(...back.slice(96, PACKET_FRAMES).map(Math.abs))).toBeGreaterThan(AMP * 0.5); // at its level by 2 ms
    expect(maxStep(out.concat(back))).toBeLessThanOrEqual(SINE_STEP * 1.5);
  });

  // The AudioWorklet pulls 128 frames at a time, so the buffer usually runs dry between two pulls: the pull that finds it
  // empty (or with a few frames left) has no 2 ms of its own to fade and goes on from the last sample the ear heard.
  it.each([0, 4])("an underrun with %i frames left fades out over 2 ms from the last sample, each ear its own, then stays silent", (left) => {
    const b = new JitterBuffer("faster");
    for (let i = 0; i < 8; i++) {
      const p = pkt(i, 0.5);
      for (let f = 0; f < PACKET_FRAMES; f++) p.pcm![f * 2 + 1] = -0.25;
      b.push(p);
    }
    const l: number[] = [], r: number[] = [];
    const take = (n: number) => {
      const a = new Float32Array(n), c = new Float32Array(n);
      b.pull(a, c, n);
      l.push(...a);
      r.push(...c);
    };
    if (left > 0) take(PACKET_FRAMES - left);
    while (unplayed(b) >= PACKET_FRAMES) take(PACKET_FRAMES);
    expect(unplayed(b)).toBe(left);
    expect(b.stats().underruns).toBe(0);
    const at = l.length;
    for (let i = 0; i < 3; i++) take(PACKET_FRAMES); // the stream is away
    expect(b.stats().underruns).toBe(1);
    expect(maxStep(l)).toBeLessThanOrEqual((0.5 / 96) * 1.01); // a 2 ms fade of the level, no jump
    expect(maxStep(r)).toBeLessThanOrEqual((0.25 / 96) * 1.01);
    expect(Math.max(...l.slice(at))).toBeLessThanOrEqual(0.5); // never louder than the last sample...
    expect(Math.min(...r.slice(at))).toBeGreaterThanOrEqual(-0.25);
    expect(Math.min(...l)).toBe(0); // ...never past silence, and silent from 2 ms on
    expect(Math.max(...r)).toBe(0);
    expect(l.slice(at + 95).every((s) => s === 0)).toBe(true);
    expect(r.slice(at + 95).every((s) => s === 0)).toBe(true);
  });

  it("an underrun in the phone's own safe start is never louder than the last sample heard, and the ramp goes on from where it was", () => {
    const run = (stall: boolean) => {
      const b = new JitterBuffer("faster");
      fill(b, 0, 8, 0.5);
      b.setRamp(-20, 4000);
      const out = play(b, 8);
      if (!stall) fill(b, 8, 12, 0.5);
      play(b, 4, out); // a stalled stream: the first of these finds the buffer empty
      fill(b, 20, 8, 0.5);
      return play(b, 4, out);
    };
    const out = run(true), steady = run(false);
    const at = 8 * PACKET_FRAMES;
    const last = out[at - 1];
    expect(last).toBeLessThan(0.06); // 20 dB below its level: the ramp has just begun
    expect(Math.abs(out[at] - last)).toBeLessThanOrEqual(last / 50); // no cut
    expect(Math.max(...out.slice(at, at + PACKET_FRAMES))).toBeLessThanOrEqual(last);
    const back = 12 * PACKET_FRAMES + 96; // past its 2 ms fade-in it is where the ramp would be without the stall
    expect(out.slice(back)).toEqual(steady.slice(back));
  });

  it("an underrun right after the ramp was dropped is never louder than the last sample heard", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 8, 0.5);
    b.setRamp(-20, 4000);
    const out = play(b, 8);
    b.setRamp(0, 0);
    const tail = pull(b);
    expect(Math.max(...tail)).toBeLessThanOrEqual(out[out.length - 1]);
    expect(tail[0]).toBeGreaterThan(0);
  });

  // On the AudioWorklet path (128-frame pulls, 128-frame packets) a healthy stream sits at exactly one packet when
  // a pull starts, so every pull ends with count 0 although the next packet arrives on time. That is not a dropout:
  // its audio must go out untouched, or every block end and every next block start swings and the ear hears a
  // tremolo (188 Hz at 128 frames).
  it("a stream that sits exactly one packet ahead, count 0 after every pull, is played with no gain change and no underrun", () => {
    const b = new JitterBuffer("balanced");
    let seq = 0;
    const input: number[] = [];
    const pushTone = () => {
      const p = sine(seq++);
      for (let i = 0; i < PACKET_FRAMES; i++) input.push(p.pcm![i * 2]);
      b.push(p);
    };
    for (let i = 0; i < 16; i++) pushTone(); // the target is buffered
    const out = play(b, 15); // drains to exactly one packet; nothing is owed yet
    expect(unplayed(b)).toBe(PACKET_FRAMES);
    for (let i = 0; i < 20; i++) {
      play(b, 1, out); // 128 frames out: the buffer is at 0
      expect(unplayed(b)).toBe(0);
      pushTone(); // the next packet is on time
    }
    expect(b.stats().underruns).toBe(0);
    expect(out).toEqual(input.slice(0, out.length)); // every sample as it was captured: no fade at all
  });

  // The repeat that conceals a short loss must be continuous: played backward from its last sample, then forward,
  // then backward (a mirror), so each turn repeats a sample instead of jumping from 127 back to 0. A 1500 Hz sine is
  // exactly four cycles per packet and could not show that jump.
  it.each([100, 441].flatMap((hz) => [1, 2, 4].map((lost) => [hz, lost] as const)))(
    "%i Hz, %i lost packet(s): the repeat has no step larger than the tone's own",
    (hz, lost) => {
      const b = new JitterBuffer("balanced");
      let seq = 0;
      for (let i = 0; i < 20; i++) b.push(tone(seq++, hz));
      const out = play(b, 3);
      for (let i = 0; i < 10; i++) {
        b.push(tone(seq++, hz));
        play(b, 1, out);
      }
      seq += lost;
      for (let i = 0; i < 25; i++) {
        b.push(tone(seq++, hz));
        play(b, 1, out);
      }
      expect(b.stats().lost).toBe(lost);
      expect(b.stats().underruns).toBe(0);
      expect(maxStep(out)).toBeLessThanOrEqual(toneStep(hz) * 1.5);
    },
  );

  it("a trim fades the new read point in over 2 ms: no jump", () => {
    const b = new JitterBuffer("faster");
    fill(b, 0, 8, 0.6); // 1024 frames at 0.6 ...
    fill(b, 8, 8, 0.2); // ... then 1024 at 0.2: past twice the target, so the burst is trimmed
    expect(b.stats().late).toBeGreaterThan(0);
    const out = pull(b);
    // the read point now sits in the 0.2 audio; it is faded in from the level it was playing at
    expect(out[0]).toBeCloseTo(0.6, 2);
    expect(out[96]).toBeCloseTo(0.2, 5);
    expect(maxStep(out)).toBeLessThan(0.05); // a hard cut would be a step of 0.4
  });

  it("concealment is never louder than the packet it repeats", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 20, 0.4);
    const out = play(b, 3);
    b.push(pkt(20, 0.15)); // the last packet heard is quiet
    const at = out.length;
    const lead = unplayed(b);
    fill(b, 25, 10, 0.4); // four packets (21..24) are lost
    play(b, 30, out);
    expect(b.stats().lost).toBe(4);
    const conceal = out.slice(at + lead, at + lead + 4 * PACKET_FRAMES).map(Math.abs);
    expect(conceal.length).toBe(4 * PACKET_FRAMES);
    expect(Math.max(...conceal)).toBeLessThanOrEqual(0.15 + 1e-6);
  });

  it("a silent packet conceals as silence", () => {
    const b = new JitterBuffer("balanced");
    fill(b, 0, 20, 0.4);
    const out = play(b, 3);
    b.push(pkt(20, 0, { silence: true, pcm: null }));
    const at = out.length;
    const lead = unplayed(b);
    fill(b, 24, 10, 0.4); // three packets (21..23) are lost
    play(b, 30, out);
    expect(b.stats().lost).toBe(3);
    const conceal = out.slice(at + lead, at + lead + 3 * PACKET_FRAMES);
    expect(conceal.length).toBe(3 * PACKET_FRAMES);
    expect(conceal.every((s) => s === 0)).toBe(true);
  });
});
