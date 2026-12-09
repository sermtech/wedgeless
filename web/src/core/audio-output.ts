// The browser audio output: an AudioContext (48 kHz, "interactive") with the jitter buffer in an AudioWorklet
// ("fast audio"). A page that is not a secure context (plain HTTP) has no AudioWorklet: the same jitter buffer then
// runs in a ScriptProcessorNode on the main thread ("basic audio").
// unlock() (or start()) must run inside a user tap, before any await: it creates and resumes the AudioContext.

import { JitterBuffer, type JitterPacket, type JitterStats } from "./jitter";
import type { BufferMode } from "./protocol";
import type { WorkletIn, WorkletOut } from "./player-worklet";

export interface AudioOutput {
  /** creates and resumes the AudioContext; synchronous, so it can run first inside the user's tap (iOS). Idempotent. */
  unlock(): void;
  /** unlock() if not done yet, then loads the worklet; resolves when audio can play */
  start(): Promise<void>;
  stop(): void;
  push(p: JitterPacket): void;
  setMode(mode: BufferMode): void;
  /**
   * The phone's own safe start (CORE-API 8 and 11 wave 3): the output gain starts `fromDb` below its level and rises
   * to it over `ms`, smoothly, on whichever path runs.
   */
  ramp(fromDb: number, ms: number): void;
  /** drop buffered audio and refill to the target */
  reset(): void;
  /** the path that runs: AudioWorklet ("fast"), ScriptProcessor ("basic"), null before start() */
  path(): "fast" | "basic" | null;
  /** what the browser's audio is doing ("running (playback)"), for the phone's Connection sheet; null before start() */
  audioState(): string | null;
  /** the browser's estimate in ms (unreliable; null when the browser has none) */
  outputLatencyMs(): number | null;
  /**
   * ms between the jitter buffer and the browser's audio device that outputLatencyMs() does not cover: the context's
   * baseLatency plus the block the buffer is pulled in (ScriptProcessor: half a block of waiting on average and one
   * block of its own delay; AudioWorklet: half a 128-frame block)
   */
  pipelineLatencyMs(): number;
  /** about once a second; returns an unsubscribe */
  onStats(cb: (s: JitterStats) => void): () => void;
}

/**
 * ScriptProcessor block in frames at the start: 256 (5.3 ms, the smallest there is), 512 in the safer mode. A block
 * that keeps missing its deadline is doubled (see LATE_*), up to MAX_SCRIPT_FRAMES, so each phone ends on the smallest
 * block that does not glitch on it (a desktop Chrome with a 10 ms device period was measured to miss about one 256
 * block in 10 s and none at 512). A raised block goes back down one step after STABLE_S without a late block; if the
 * smaller block clicks again, the larger one is kept for the rest of the session.
 */
const scriptFrames = (m: BufferMode) => (m === "safer" ? 512 : 256);
const MAX_SCRIPT_FRAMES = 2048;
/** this many late blocks within LATE_WINDOW_S double the block; blocks right after a (re)start are not judged */
const LATE_LIMIT = 2;
const LATE_WINDOW_S = 30;
const LATE_GRACE_S = 0.5;
/** this long without a late block steps a raised block back down once (clicks while the page starts up must not cost latency for the whole session) */
const STABLE_S = 60;
const WORKLET_FRAMES = 128;
/** the block size late blocks led to is kept per phone, so the next start does not glitch its way up again */
const FRAMES_KEY = "wedgeless.script_frames";
const storedFrames = (): number => {
  try {
    const n = Number(globalThis.localStorage?.getItem(FRAMES_KEY));
    return n === 512 || n === 1024 || n === MAX_SCRIPT_FRAMES ? n : 0;
  } catch {
    return 0; // storage is blocked: start from the smallest block
  }
};
const storeFrames = (n: number): void => {
  try {
    globalThis.localStorage?.setItem(FRAMES_KEY, String(n));
  } catch {
    // storage is blocked: the size is found again next time
  }
};

/** WebKit drops a page's sound when the screen locks unless its audio session is "playback" (Safari 16.4+); else nothing */
function playbackSession(): void {
  const s = audioSession();
  if (s) s.type = "playback";
}
/** the audio session type the browser reports; null where the browser has no audio session (not in the TS DOM types) */
function audioSession(): { type: string } | null {
  const s = (globalThis.navigator as unknown as { audioSession?: { type?: string } } | undefined)?.audioSession;
  return s ? (s as { type: string }) : null;
}

/** a context the system suspended or interrupted must be taken back, or the phone falls silent (a locked screen, a call) */
const needsResume = (state: string) => state === "suspended" || state === "interrupted";

export function createAudioOutput(initialMode: BufferMode = "balanced"): AudioOutput {
  let ctx: AudioContext | null = null;
  let node: AudioWorkletNode | null = null;
  let script: ScriptProcessorNode | null = null;
  let buf: JitterBuffer | null = null;
  let statsTimer: ReturnType<typeof setInterval> | null = null;
  let active: "fast" | "basic" | null = null;
  let mode = initialMode;
  let resumed: Promise<void> = Promise.resolve();
  const listeners = new Set<(s: JitterStats) => void>();
  const post = (m: WorkletIn) => node?.port.postMessage(m, m.t === "packet" && m.pcm ? [m.pcm.buffer] : []);

  // the ScriptProcessor block in use, the size late blocks raised it to, and the late blocks (each one is a dropout the
  // jitter buffer cannot see: the main thread delivered the block after its play time)
  let frames = 0;
  let floorFrames = 0;
  let lateBlocks = 0;
  let lateTimes: number[] = [];
  let attachedAt = 0;
  let lastLateAt = 0;
  let steppedDown = false;
  let keepFloor = false;

  const report = (e: unknown) => console.error(e);

  /** take the context back when the system let it go while the player should be running (never after stop()) */
  const resumeIfStopped = (c: AudioContext, state: string) => {
    if (ctx !== c || active === null || !needsResume(state)) return;
    c.resume().catch(report);
  };
  // a phone that comes back to the page (the screen was off) gets its sound back at once
  const onVisibility = () => {
    const c = ctx;
    if (!c || !needsResume(c.state)) return;
    if (globalThis.document?.visibilityState === "visible") resumeIfStopped(c, c.state);
  };

  const attachScript = (c: AudioContext) => {
    if (script) script.onaudioprocess = null;
    script?.disconnect();
    const before = frames;
    frames = Math.max(floorFrames, scriptFrames(mode));
    // a level that was lean enough for the smaller block would run dry under the larger one (two blocks can come at once)
    if (before && frames > before) buf?.widen((frames - before) * 2);
    attachedAt = lastLateAt = c.currentTime;
    lateTimes = [];
    const n = c.createScriptProcessor(frames, 0, 2);
    n.onaudioprocess = (ev) => {
      const o = ev.outputBuffer;
      buf?.pull(o.getChannelData(0), o.getChannelData(1), o.length);
      const now = c.currentTime;
      if (script !== n || now - attachedAt < LATE_GRACE_S) return;
      if (!(ev.playbackTime < now)) {
        if (floorFrames > 0 && !keepFloor && now - lastLateAt >= STABLE_S) {
          floorFrames = floorFrames > 512 ? floorFrames / 2 : 0;
          storeFrames(floorFrames);
          steppedDown = true;
          setTimeout(() => { if (script === n && ctx === c) attachScript(c); }, 0);
        }
        return;
      }
      lateBlocks++;
      lastLateAt = now;
      lateTimes = lateTimes.filter((t) => now - t < LATE_WINDOW_S);
      lateTimes.push(now);
      if (lateTimes.length >= LATE_LIMIT && frames < MAX_SCRIPT_FRAMES) {
        floorFrames = frames * 2;
        if (steppedDown) keepFloor = true; // the smaller block clicked again: no more stepping down
        storeFrames(floorFrames);
        setTimeout(() => { if (script === n && ctx === c) attachScript(c); }, 0);
      }
    };
    n.connect(c.destination);
    script = n;
  };

  return {
    unlock() {
      if (ctx) return;
      playbackSession(); // inside the user's tap: WebKit keeps the sound going with the screen off
      const c = new AudioContext({ latencyHint: "interactive", sampleRate: 48000 });
      ctx = c;
      c.onstatechange = () => resumeIfStopped(c, c.state);
      globalThis.document?.addEventListener?.("visibilitychange", onVisibility);
      resumed = c.resume();
      resumed.catch(() => {}); // the error is reported by start()
    },
    start() {
      this.unlock();
      const c = ctx as AudioContext;
      return (async () => {
        await resumed;
        if (c.sampleRate !== 48000) throw new Error(`browser audio runs at ${c.sampleRate} Hz, 48000 needed`);
        if (!globalThis.isSecureContext || !c.audioWorklet) {
          active = "basic";
          floorFrames = storedFrames();
          buf = new JitterBuffer(mode);
          attachScript(c);
          statsTimer = setInterval(() => {
            const s = (buf as JitterBuffer).stats();
            s.underruns += lateBlocks;
            for (const cb of listeners) cb(s);
          }, 1000);
          return;
        }
        active = "fast";
        const { default: url } = await import("./player-worklet.ts?worker&url");
        await c.audioWorklet.addModule(url);
        const n = new AudioWorkletNode(c, "wedgeless-player", { numberOfInputs: 0, outputChannelCount: [2] });
        n.port.onmessage = (ev: MessageEvent<WorkletOut>) => {
          if (ev.data.t === "stats") for (const cb of listeners) cb(ev.data.stats);
        };
        n.connect(c.destination);
        node = n;
        post({ t: "mode", mode });
      })();
    },
    stop() {
      node?.disconnect();
      node = null;
      if (script) script.onaudioprocess = null;
      script?.disconnect();
      script = null;
      buf = null;
      if (statsTimer) clearInterval(statsTimer);
      statsTimer = null;
      active = null;
      frames = floorFrames = lateBlocks = 0;
      steppedDown = keepFloor = false;
      globalThis.document?.removeEventListener?.("visibilitychange", onVisibility);
      void ctx?.close();
      ctx = null;
      resumed = Promise.resolve();
    },
    push: (p) => (buf ? buf.push(p) : post({ t: "packet", ...p })),
    setMode(m) {
      const resize = script && Math.max(floorFrames, scriptFrames(m)) !== frames;
      mode = m;
      buf?.setMode(m);
      post({ t: "mode", mode: m });
      if (resize && ctx) attachScript(ctx);
    },
    ramp: (fromDb, ms) => (buf ? buf.setRamp(fromDb, ms) : post({ t: "ramp", fromDb, ms })),
    reset: () => (buf ? buf.reset() : post({ t: "reset" })),
    path: () => active,
    audioState() {
      const c = ctx;
      if (!c) return null;
      const type = audioSession()?.type;
      return type ? c.state + " (" + type + ")" : c.state;
    },
    outputLatencyMs() {
      const l = ctx?.outputLatency;
      return typeof l === "number" && l > 0 ? l * 1000 : null;
    },
    pipelineLatencyMs() {
      const base = ctx?.baseLatency;
      const block = active === "basic" ? frames * 1.5 : active === "fast" ? WORKLET_FRAMES * 0.5 : 0;
      return (typeof base === "number" && base > 0 ? base * 1000 : 0) + (block * 1000) / (ctx?.sampleRate ?? 48000);
    },
    onStats(cb) {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
  };
}
