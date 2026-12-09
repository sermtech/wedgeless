// Jitter buffer of the phone player (CORE-API section 10). Plain module: the AudioWorklet is a thin wrapper
// around it, so everything here runs (and is tested) without audio.
//
// Behaviour:
// - Filling: silence is played until the buffer holds the target; then it plays.
// - Underrun: the buffer ran dry in the middle of playing; what was heard last fades out over 2 ms into silence, one
//   underrun is counted, and the buffer refills to its target before it plays again.
// - Discontinuity (packet flag bit2) or a sequence number far off: buffered audio is dropped and it refills.
// - A sequence gap counts the missing packets as lost (the timeline is kept, so the delay does not change). A short gap
//   (1 to 4 packets) is concealed by repeating the last packet backward, then forward, then backward (a mirror, so
//   each turn repeats a sample instead of jumping) with a gain that falls to silence, a longer one and an
//   underrun fade out over 2 ms instead, and in both cases the audio fades back in over 2 ms (CORE-API 11, smoothing);
//   a packet older than the next expected one is dropped and counted late.
// - A burst that grows the buffer past twice the target is trimmed back to the target (oldest audio dropped,
//   counted as late): latency is the top requirement, so the buffer never keeps a long queue.
// - The target adapts to the jitter this phone really has. The mode sets where it starts, a safety margin and its
//   limits. While it plays, the lowest fill after each pull is tracked in 5 s windows; what stayed unused above the
//   margin for the last 20 to 30 s is latency nobody needs, so it is cut (with a short crossfade) and the target comes
//   down with it. An underrun raises the target by half (at least a margin) and keeps that much as extra reserve; the
//   reserve is halved per calm period, and the period doubles with every underrun, so it does not hunt. A dropout in
//   the first 3 s after a (re)start teaches nothing (the page is still settling).
// - A phone's own safe start (CORE-API 8 and 11 wave 3): after a sound gap the phone ramps its output from
//   `safe_start_db` below its level back to its level over `fade_in_ms`, smoothly (linear in dB, per sample, so there
//   is no click). It runs here, so both audio paths (AudioWorklet and the ScriptProcessor fallback) get it, and a
//   buffer reset never ends it early (CORE-API 11, 2026-11-30).

import type { BufferMode } from "./protocol";
import { PACKET_FRAMES } from "./packet";

export { PACKET_FRAMES };

export const SAMPLE_RATE = 48000;
/** where the buffer target starts per mode, in ms; it then adapts between the mode's limits */
export const TARGET_MS: Record<BufferMode, number> = { safer: 80, balanced: 40, faster: 20 };
/** per mode, in ms: the fill kept in reserve below the lowest level seen (margin) and the limits of the target */
export const ADAPT_MS: Record<BufferMode, { margin: number; min: number; max: number }> = {
  safer: { margin: 20, min: 24, max: 300 },
  balanced: { margin: 6, min: 8, max: 160 },
  faster: { margin: 3, min: 5, max: 80 },
};
/**
 * the low-water mark is kept per window; a cut needs four windows (a gap that comes every 10 to 20 s must have been
 * seen) and takes half the slack until all six windows (30 s) are known
 */
const WINDOW_FRAMES = SAMPLE_RATE * 5;
const HISTORY_WINDOWS = 6;
const MIN_WINDOWS = 4;
/** a dropout in the first seconds after a (re)start is the page settling, not jitter: it is counted but teaches nothing */
const WARMUP_FRAMES = SAMPLE_RATE * 3;
/** slack smaller than this is left alone (2 ms) */
const MIN_TRIM_FRAMES = 96;
/** 2 ms: a cut or a fade-out fades over this many frames, and audio that comes back in rises over the same */
const FADE_FRAMES = 96;
/** the longest gap still concealed by repeating the last packet; past it the audio just fades out */
const MAX_CONCEAL_PACKETS = 4;
/** after an underrun the margin is this many times larger at most */
const MAX_BOOST = 4;
/** windows without an underrun before half the reserve is given back: 1 min at first, doubled by every underrun up to 8 min */
const CALM_WINDOWS = 12;
const MAX_CALM_WINDOWS = 96;
/** a sequence jump larger than this, either way, is a stream restart, not loss */
const RESYNC_PACKETS = 1000;
const CAPACITY_FRAMES = SAMPLE_RATE * 2;

export interface JitterPacket {
  seq: number;
  frames: number;
  silence: boolean;
  discontinuity: boolean;
  /** microseconds on the server's monotonic clock */
  captureUs: number;
  /** stereo interleaved, frames * 2 samples; null when silent */
  pcm: Float32Array | null;
}

export interface JitterStats {
  buffer_ms: number;
  target_ms: number;
  underruns: number;
  late: number;
  lost: number;
  /** packets worth of audio that went out of the buffer to the speaker */
  played: number;
  /** capture time (server clock, us) of the frame at the head of the buffer; null when nothing is known */
  headCaptureUs: number | null;
  filling: boolean;
}

const msToFrames = (ms: number) => Math.round((ms * SAMPLE_RATE) / 1000);

export class JitterBuffer {
  private readonly l = new Float32Array(CAPACITY_FRAMES);
  private readonly r = new Float32Array(CAPACITY_FRAMES);
  private readIdx = 0;
  private count = 0;
  private mode: BufferMode;
  private filling = true;
  private expected: number | null = null;
  private underruns = 0;
  private late = 0;
  private lost = 0;
  private playedFrames = 0;
  private endCaptureUs: number | null = null;
  private targetFrames: number;
  /** lowest fill after a pull in the running window, and in the windows before it */
  private low = Infinity;
  private lows: number[] = [];
  private windowFrames = 0;
  private holdWindows = 0;
  private calmWindows = 0;
  private calmNeeded = CALM_WINDOWS;
  private boost = 1;
  /** fill kept on top of the margin because an underrun showed it is needed */
  private reserve = 0;
  private lastPull = 0;
  /** frames pulled since the last packet came in; after an underrun the next packet tells how long the gap was */
  private sincePush = 0;
  private learnGap = false;
  /** frames played since the stream (re)started */
  private warm = 0;
  /** what the last underrun changed, until a packet shows it was jitter (a reset first means the stream was away: undone) */
  private beforeRaise: { target: number; reserve: number; boost: number; calmNeeded: number } | null = null;
  /** the phone's own safe start in flight: from `rampFromDb` at the next pulled sample up to 0 dB over `rampLen` */
  private rampFromDb = 0;
  private rampLen = 0;
  private rampDone = 0;
  /** the last packet's audio, kept to conceal a short loss (preallocated: push runs in the AudioWorklet) */
  private readonly lastL = new Float32Array(PACKET_FRAMES);
  private readonly lastR = new Float32Array(PACKET_FRAMES);
  private lastFrames = 0;
  /** frames of a fade-in from silence still owed to the output: the buffer ran dry, so it comes back quiet */
  private fadeIn = 0;
  /** the last sample that went out, after every gain: a pull that finds the buffer empty fades out from here */
  private outLastL = 0;
  private outLastR = 0;

  constructor(mode: BufferMode = "balanced") {
    this.mode = mode;
    this.targetFrames = msToFrames(TARGET_MS[mode]);
  }

  private forgetWindows(): void {
    this.low = Infinity;
    this.lows = [];
    this.windowFrames = 0;
  }

  setMode(mode: BufferMode): void {
    if (mode === this.mode) return;
    this.mode = mode;
    this.targetFrames = msToFrames(TARGET_MS[mode]);
    this.boost = 1;
    this.reserve = 0;
    this.holdWindows = 0;
    this.calmWindows = 0;
    this.calmNeeded = CALM_WINDOWS;
    this.learnGap = false;
    this.beforeRaise = null;
    this.forgetWindows();
    const target = this.targetFrames;
    if (this.count > target) this.dropOldest(this.count - target);
    else if (this.count < target) this.filling = true;
  }

  /** the audio is pulled in larger blocks from now on: that many frames more are kept, and it refills before it plays on */
  widen(frames: number): void {
    this.targetFrames = Math.min(msToFrames(ADAPT_MS[this.mode].max), this.targetFrames + frames);
    this.forgetWindows();
    if (this.count < this.targetFrames) this.filling = true;
  }

  /**
   * The phone's own safe start: the output gain starts `fromDb` below its level and rises to it (0 dB) over `ms`,
   * linearly in dB, per sample. `fromDb` 0 (or `ms` 0) puts the output at its level at once.
   */
  setRamp(fromDb: number, ms: number): void {
    const len = Number.isFinite(ms) ? Math.max(0, Math.round((ms * SAMPLE_RATE) / 1000)) : 0;
    if (!(fromDb < 0) || len === 0) {
      this.rampFromDb = this.rampLen = this.rampDone = 0; // unity: no ramp
      return;
    }
    this.rampFromDb = fromDb;
    this.rampLen = len;
    this.rampDone = 0;
  }

  /** drops buffered audio and refills to the target before playing again */
  reset(): void {
    this.readIdx = 0;
    this.count = 0;
    this.filling = true;
    this.expected = null;
    this.endCaptureUs = null;
    // a ramp in flight goes on: a reset must never end it early, or the output would jump up to its level
    this.lastFrames = 0; // never conceal with audio from before the reset
    this.fadeIn = 0;
    this.forgetWindows();
    const u = this.beforeRaise;
    if (this.learnGap && u) {
      // the stream went away and starts again (a reconnect, a jump): that underrun says nothing about jitter
      this.targetFrames = u.target;
      this.reserve = u.reserve;
      this.boost = u.boost;
      this.calmNeeded = u.calmNeeded;
      this.holdWindows = 0;
    }
    this.learnGap = false;
    this.beforeRaise = null;
    this.warm = 0;
  }

  push(p: JitterPacket): void {
    const gap = this.sincePush;
    this.sincePush = 0;
    if (this.learnGap && !p.discontinuity) {
      // the gap that ran the buffer dry: the target must hold it, one pull and the margin
      this.learnGap = false;
      this.beforeRaise = null;
      const a = ADAPT_MS[this.mode];
      const need = gap + this.lastPull + msToFrames(a.margin);
      if (need > this.targetFrames && need <= msToFrames(a.max)) {
        this.reserve += need - this.targetFrames;
        this.targetFrames = need;
      }
    }
    if (p.discontinuity) this.reset();
    let concealFrames = 0;
    let longGap = false;
    if (this.expected !== null) {
      const d = (p.seq - this.expected) | 0;
      if (d > RESYNC_PACKETS || d < -RESYNC_PACKETS) this.reset();
      else if (d < 0) {
        this.late++;
        return;
      } else if (d > 0) {
        this.lost += d;
        if (d <= MAX_CONCEAL_PACKETS) concealFrames = d * PACKET_FRAMES;
        else longGap = true;
      }
    }
    this.expected = (p.seq + 1) >>> 0;
    // a gap: keep the timeline by repeating the last packet, or fade out what is left before a longer one
    if (concealFrames > 0) this.conceal(concealFrames);
    else if (longGap) this.fadeBufferTail(FADE_FRAMES);
    const n = p.frames;
    const start = (this.readIdx + this.count) % CAPACITY_FRAMES;
    let w = start;
    for (let i = 0; i < n; i++) {
      this.l[w] = p.pcm ? p.pcm[i * 2] : 0;
      this.r[w] = p.pcm ? p.pcm[i * 2 + 1] : 0;
      if (++w === CAPACITY_FRAMES) w = 0;
    }
    this.count += n;
    // after a gap its audio comes back in over 2 ms instead of jumping
    if (concealFrames > 0 || longGap) this.fadeBufferAt(start, FADE_FRAMES);
    const keep = Math.min(n, PACKET_FRAMES);
    for (let i = 0; i < keep; i++) {
      this.lastL[i] = p.pcm ? p.pcm[i * 2] : 0;
      this.lastR[i] = p.pcm ? p.pcm[i * 2 + 1] : 0;
    }
    this.lastFrames = keep;
    this.endCaptureUs = p.captureUs + (n * 1e6) / SAMPLE_RATE;
    const target = this.targetFrames;
    if (this.count > Math.max(target * 2, target + PACKET_FRAMES) + this.lastPull) this.dropOldest(this.count - target);
  }

  /**
   * Writes `frames` frames at the write point that repeat the last packet backward from its last sample, then forward,
   * then backward (a mirror: each turn repeats a sample instead of jumping, so any tone stays continuous), with a gain
   * falling from 1 to 0: a short loss is concealed and the time it takes is kept. At most the last packet's own peak
   * (a silent packet: silence).
   */
  private conceal(frames: number): void {
    const lf = this.lastFrames;
    const period = lf > 1 ? 2 * (lf - 1) : 0;
    let w = (this.readIdx + this.count) % CAPACITY_FRAMES;
    for (let i = 0; i < frames; i++) {
      const g = 1 - (i + 1) / frames;
      // no packet heard yet: lastL/lastR are zero, so it conceals silence
      const t = period > 0 ? i % period : 0;
      const s = t < lf ? lf - 1 - t : t - lf + 1;
      this.l[w] = this.lastL[s] * g;
      this.r[w] = this.lastR[s] * g;
      if (++w === CAPACITY_FRAMES) w = 0;
    }
    this.count += frames;
  }

  /** fades the last up to `frames` frames still unplayed in the buffer out to silence (it ends quiet, not cut) */
  private fadeBufferTail(frames: number): void {
    const n = Math.min(frames, this.count);
    for (let i = 0; i < n; i++) {
      const g = 1 - (i + 1) / n;
      const idx = (this.readIdx + this.count - n + i) % CAPACITY_FRAMES;
      this.l[idx] *= g;
      this.r[idx] *= g;
    }
  }

  /** fades the first up to `frames` buffered frames at `from` in from silence */
  private fadeBufferAt(from: number, frames: number): void {
    const n = Math.min(frames, this.count);
    for (let i = 0; i < n; i++) {
      const g = (i + 1) / n;
      const idx = (from + i) % CAPACITY_FRAMES;
      this.l[idx] *= g;
      this.r[idx] *= g;
    }
  }

  /**
   * Drops the oldest audio. The new read point is faded in over 2 ms (and the dropped frames faded out in the same
   * time), so the cut does not jump: the audio goes on from the level it was playing at.
   */
  private dropOldest(frames: number, countLate = true): void {
    const n = Math.min(frames, this.count);
    if (n <= 0) return;
    const fade = Math.min(FADE_FRAMES, n, this.count - n);
    for (let i = 0; i < fade; i++) {
      const a = (i + 1) / (fade + 1);
      const from = (this.readIdx + i) % CAPACITY_FRAMES;
      const to = (this.readIdx + n + i) % CAPACITY_FRAMES;
      this.l[to] = this.l[from] * (1 - a) + this.l[to] * a;
      this.r[to] = this.r[from] * (1 - a) + this.r[to] * a;
    }
    this.readIdx = (this.readIdx + n) % CAPACITY_FRAMES;
    this.count -= n;
    if (countLate) this.late += Math.ceil(n / PACKET_FRAMES);
  }

  /** the end of a 5 s window: cut the fill that stayed unused above the margin and lower the target with it */
  private endWindow(): void {
    this.lows.push(this.low);
    if (this.lows.length > HISTORY_WINDOWS) this.lows.shift();
    this.low = Infinity;
    this.windowFrames = 0;
    if (this.holdWindows > 0) {
      this.holdWindows--;
      return;
    }
    const a = ADAPT_MS[this.mode];
    if (++this.calmWindows >= this.calmNeeded) {
      this.calmWindows = 0;
      if (this.boost > 1) this.boost--;
      this.reserve = this.reserve > 2 * msToFrames(a.margin) ? this.reserve >> 1 : 0;
      if (this.reserve === 0 && this.boost === 1) this.calmNeeded = CALM_WINDOWS;
    }
    if (this.lows.length < MIN_WINDOWS) return;
    const margin = msToFrames(a.margin) * this.boost + this.reserve;
    const unused = Math.min(...this.lows) - margin;
    const slack = Math.min(this.lows.length < HISTORY_WINDOWS ? unused >> 1 : unused, this.count - FADE_FRAMES);
    if (slack < MIN_TRIM_FRAMES) return;
    this.dropOldest(slack, false);
    this.lows = this.lows.map((x) => x - slack);
    // never below one pull plus the margin: a refill (a jump, a reconnect) must survive its first pull
    this.targetFrames = Math.max(msToFrames(a.min), this.lastPull + margin, this.targetFrames - slack);
  }

  /** an underrun: half as much again (at least a margin), kept as reserve, and no cut for a while */
  private raiseTarget(): void {
    const a = ADAPT_MS[this.mode];
    this.beforeRaise = { target: this.targetFrames, reserve: this.reserve, boost: this.boost, calmNeeded: this.calmNeeded };
    const raised = Math.min(msToFrames(a.max), this.targetFrames + Math.max((this.lastPull >> 1) + msToFrames(a.margin), this.targetFrames >> 1));
    this.reserve += raised - this.targetFrames;
    this.targetFrames = raised;
    this.boost = Math.min(MAX_BOOST, this.boost + 1);
    this.holdWindows = 2 * this.boost;
    this.calmWindows = 0;
    this.calmNeeded = Math.min(MAX_CALM_WINDOWS, this.calmNeeded * 2);
    this.learnGap = true;
    this.forgetWindows();
  }

  /** applies the phone's own safe start, if one is in flight, to `outL` / `outR` over `frames` samples */
  private applyRamp(outL: Float32Array, outR: Float32Array, frames: number): void {
    if (this.rampLen === 0) return;
    let done = this.rampDone;
    for (let i = 0; i < frames; i++) {
      if (done >= this.rampLen) {
        this.rampLen = 0; // at its level: nothing more to do
        return;
      }
      const db = this.rampFromDb * (1 - done / this.rampLen);
      const g = Math.pow(10, db / 20);
      outL[i] *= g;
      outR[i] *= g;
      done++;
    }
    this.rampDone = done;
    if (done >= this.rampLen) this.rampLen = 0;
  }

  /**
   * Ends a block of `frames` whose audio stops after `n` samples over 2 ms, so the silence after it does not click: the
   * last of them fade out, and where there are fewer than 2 ms the last sample (with none, the last one that went out
   * before) is held under the same fade. It runs after the ramp, so it is never louder than the last sample heard.
   */
  private fadeOut(outL: Float32Array, outR: Float32Array, n: number, frames: number): void {
    const k = Math.min(FADE_FRAMES, frames);
    const from = Math.max(0, n - k);
    const lastL = n > 0 ? outL[n - 1] : this.outLastL;
    const lastR = n > 0 ? outR[n - 1] : this.outLastR;
    for (let i = 0; i < k; i++) {
      const g = 1 - (i + 1) / k;
      const at = from + i;
      outL[at] = (at < n ? outL[at] : lastL) * g;
      outR[at] = (at < n ? outR[at] : lastR) * g;
    }
  }

  /** applies the fade-in owed after the buffer ran dry to the `frames` samples just played, from silence up */
  private applyFadeIn(outL: Float32Array, outR: Float32Array, frames: number): void {
    let left = this.fadeIn;
    for (let i = 0; i < frames && left > 0; i++, left--) {
      const g = (FADE_FRAMES - left + 1) / FADE_FRAMES;
      outL[i] *= g;
      outR[i] *= g;
    }
    this.fadeIn = left;
  }

  /** fills outL / outR with `frames` samples of the stream, or silence */
  pull(outL: Float32Array, outR: Float32Array, frames: number): void {
    this.lastPull = frames;
    this.sincePush += frames;
    if (this.filling) {
      if (this.count >= this.targetFrames) this.filling = false;
      else {
        outL.fill(0, 0, frames);
        outR.fill(0, 0, frames);
        this.applyRamp(outL, outR, frames);
        return;
      }
    }
    const n = Math.min(frames, this.count);
    let rd = this.readIdx;
    for (let i = 0; i < n; i++) {
      outL[i] = this.l[rd];
      outR[i] = this.r[rd];
      if (++rd === CAPACITY_FRAMES) rd = 0;
    }
    this.readIdx = rd;
    this.count -= n;
    this.playedFrames += n;
    this.applyFadeIn(outL, outR, n);
    if (n < frames) {
      outL.fill(0, n, frames);
      outR.fill(0, n, frames);
      this.fadeIn = FADE_FRAMES; // it comes back quiet, not at its old level
      this.underruns++;
      this.filling = true;
      if (this.warm >= WARMUP_FRAMES) this.raiseTarget();
      this.applyRamp(outL, outR, frames);
      this.fadeOut(outL, outR, n, frames);
      return;
    }
    // count 0 here is not a dropout: on the AudioWorklet path a healthy stream sits at exactly one packet when a pull
    // starts, so every pull ends at 0 and the next packet is on time. Only a real underrun (n < frames, above) fades.
    this.warm += frames;
    this.applyRamp(outL, outR, frames);
    this.outLastL = outL[frames - 1];
    this.outLastR = outR[frames - 1];
    if (this.count < this.low) this.low = this.count;
    this.windowFrames += frames;
    if (this.windowFrames >= WINDOW_FRAMES) this.endWindow();
  }

  stats(): JitterStats {
    return {
      buffer_ms: (this.count * 1000) / SAMPLE_RATE,
      target_ms: (this.targetFrames * 1000) / SAMPLE_RATE,
      underruns: this.underruns,
      late: this.late,
      lost: this.lost,
      played: Math.floor(this.playedFrames / PACKET_FRAMES),
      headCaptureUs: this.endCaptureUs === null ? null : this.endCaptureUs - (this.count * 1e6) / SAMPLE_RATE,
      filling: this.filling,
    };
  }
}
