import { afterEach, describe, expect, it, vi } from "vitest";
import { createAudioOutput } from "./audio-output";

afterEach(() => vi.unstubAllGlobals());

/** an AudioContext stand-in that records which audio path the output builds */
function stubAudio(opts: { secure: boolean; worklet: boolean }) {
  const seen = {
    scriptFrames: 0, addModule: 0, resumes: 0,
    nodes: [] as { onaudioprocess: ((ev: unknown) => void) | null }[],
    ctx: null as null | { currentTime: number; state: string; onstatechange: (() => void) | null },
  };
  class FakeContext {
    sampleRate = 48000;
    baseLatency = 0.01;
    currentTime = 0;
    state = "running";
    destination = {};
    onstatechange: (() => void) | null = null;
    audioWorklet = opts.worklet ? { addModule: () => { seen.addModule++; return Promise.resolve(); } } : undefined;
    constructor() { seen.ctx = this; }
    resume() { seen.resumes++; return Promise.resolve(); }
    close() { return Promise.resolve(); }
    createScriptProcessor(frames: number) {
      seen.scriptFrames = frames;
      const node = { connect() {}, disconnect() {}, onaudioprocess: null };
      seen.nodes.push(node);
      return node;
    }
  }
  vi.stubGlobal("AudioContext", FakeContext);
  vi.stubGlobal("isSecureContext", opts.secure);
  return seen;
}
/** the system suspends or interrupts the context (a locked screen, a call): the context reports it */
function setState(seen: ReturnType<typeof stubAudio>, state: string) {
  seen.ctx!.state = state;
  seen.ctx!.onstatechange?.();
}

/** one ScriptProcessor callback at context time `now` whose block should have played at `playbackTime` */
function block(seen: ReturnType<typeof stubAudio>, now: number, playbackTime: number) {
  seen.ctx!.currentTime = now;
  const ch = new Float32Array(seen.scriptFrames);
  seen.nodes.at(-1)!.onaudioprocess!({ playbackTime, outputBuffer: { length: ch.length, getChannelData: () => ch } });
}

describe("audio output path", () => {
  it("plain HTTP page (not a secure context): ScriptProcessor, no worklet; 256 frames, 512 in the safer mode", async () => {
    const seen = stubAudio({ secure: false, worklet: true });
    const out = createAudioOutput("balanced");
    await out.start();
    expect(out.path()).toBe("basic");
    expect(seen).toMatchObject({ scriptFrames: 256, addModule: 0 });
    // what the delay number adds for this path: baseLatency (10 ms) and one and a half blocks (8 ms)
    expect(out.pipelineLatencyMs()).toBeCloseTo(10 + (256 * 1.5) / 48, 5);
    out.setMode("safer");
    expect(seen.scriptFrames).toBe(512);
    out.stop();
  });

  it("basic audio: blocks that miss their play time count as dropouts, and two within 30 s double the block", async () => {
    vi.useFakeTimers();
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } });
    const seen = stubAudio({ secure: false, worklet: true });
    const out = createAudioOutput("faster");
    await out.start();
    const stats: { underruns: number }[] = [];
    out.onStats((s) => stats.push(s));
    block(seen, 0.1, 0.05); // right after the start: not judged
    block(seen, 1, 1.005); // in time
    block(seen, 2, 1.99); // late
    vi.advanceTimersByTime(1000);
    expect(stats.at(-1)!.underruns).toBe(1);
    expect(seen.scriptFrames).toBe(256);
    block(seen, 20, 19.99); // late again within 30 s
    vi.advanceTimersByTime(1000);
    expect(stats.at(-1)!.underruns).toBe(2);
    expect(seen.scriptFrames).toBe(512);
    out.setMode("balanced"); // the larger block stays
    expect(seen.nodes).toHaveLength(2);
    out.stop();
    // and this phone starts with it next time
    expect(store.get("wedgeless.script_frames")).toBe("512");
    const next = createAudioOutput("balanced");
    await next.start();
    expect(seen.scriptFrames).toBe(512);
    next.stop();
    vi.useRealTimers();
  });

  it("basic audio: two start-up clicks that double the block do not keep it there; a stable minute steps it back down", async () => {
    vi.useFakeTimers();
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } });
    const seen = stubAudio({ secure: false, worklet: true });
    const out = createAudioOutput("faster");
    await out.start();
    block(seen, 1, 0.99); // two start-up clicks
    block(seen, 2, 1.99);
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(512);
    expect(out.pipelineLatencyMs()).toBeCloseTo(10 + (512 * 1.5) / 48, 5); // the figure follows the block in use
    block(seen, 30, 30.005); // in time
    block(seen, 61.5, 61.505); // 59.5 s after the last click: not yet
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(512);
    block(seen, 63.5, 63.505); // a stable minute
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(256);
    expect(out.pipelineLatencyMs()).toBeCloseTo(10 + (256 * 1.5) / 48, 5);
    expect(store.get("wedgeless.script_frames")).toBe("0"); // the next start does not begin at 512 either
    out.stop();
    vi.useRealTimers();
  });

  it("basic audio: a phone that really needs the larger block grows again after a step down and then stays there (no click storm)", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
    const seen = stubAudio({ secure: false, worklet: true });
    const out = createAudioOutput("faster");
    await out.start();
    block(seen, 1, 0.99);
    block(seen, 2, 1.99);
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(512);
    block(seen, 70, 70.005); // stable: back to 256
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(256);
    block(seen, 71, 70.99); // clicks again: 512 for good
    block(seen, 72, 71.99);
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(512);
    block(seen, 200, 200.005); // a long stable time: it stays
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(512);
    // sustained underruns still grow the block step by step
    block(seen, 201, 200.99);
    block(seen, 202, 201.99);
    vi.advanceTimersByTime(10);
    expect(seen.scriptFrames).toBe(1024);
    out.stop();
    vi.useRealTimers();
  });

  it("a secure page whose AudioContext has no audioWorklet also uses the ScriptProcessor", async () => {
    const seen = stubAudio({ secure: true, worklet: false });
    const out = createAudioOutput();
    await out.start();
    expect(out.path()).toBe("basic");
    expect(seen.scriptFrames).toBe(256);
    out.stop();
  });
});

describe("sound with the screen off", () => {
  it("start asks the system for a playback audio session and says so", async () => {
    stubAudio({ secure: false, worklet: true });
    const session = { type: "auto" };
    vi.stubGlobal("navigator", { audioSession: session });
    const out = createAudioOutput();
    await out.start();
    // WebKit treats a page's audio as ambient otherwise: the sound stops when the screen locks
    expect(session.type).toBe("playback");
    expect(out.audioState()).toBe("running (playback)");
    out.stop();
  });

  it("a statechange to interrupted or suspended while it should run resumes the context", async () => {
    const seen = stubAudio({ secure: false, worklet: true });
    vi.stubGlobal("navigator", { audioSession: { type: "playback" } });
    const out = createAudioOutput();
    await out.start();
    expect(seen.resumes).toBe(1); // unlock() resumed it once
    setState(seen, "interrupted");
    expect(seen.resumes).toBe(2);
    setState(seen, "suspended");
    expect(seen.resumes).toBe(3);
    setState(seen, "running"); // already running: no second resume
    expect(seen.resumes).toBe(3);
    out.stop();
  });

  it("after stop() a statechange resumes nothing", async () => {
    const seen = stubAudio({ secure: false, worklet: true });
    const out = createAudioOutput();
    await out.start();
    setState(seen, "suspended");
    expect(seen.resumes).toBe(2); // it should run: taken back
    out.stop();
    setState(seen, "suspended");
    expect(seen.resumes).toBe(2); // stopped on purpose: left alone
  });

  it("a browser with no audioSession starts all the same", async () => {
    const seen = stubAudio({ secure: false, worklet: true });
    vi.stubGlobal("navigator", {});
    const out = createAudioOutput();
    await out.start();
    expect(out.path()).toBe("basic");
    expect(out.audioState()).toBe("running");
    out.stop();
  });
});
