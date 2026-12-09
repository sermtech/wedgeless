import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AudioOutput } from "./audio-output";
import { fakeNet, MemoryStorage } from "./fake-socket";
import { JitterBuffer, type JitterPacket, type JitterStats } from "./jitter";
import { encodePacket } from "./packet";
import { createWsPlayer, type PeerFactory, type RtcChannelLike, type RtcPeerLike } from "./player";
import type { AudioTransport, BufferMode } from "./protocol";
import { WsClient } from "./ws-client";

const stats = (o: Partial<JitterStats> = {}): JitterStats => ({
  buffer_ms: 40, target_ms: 40, underruns: 1, late: 2, lost: 3, played: 100, headCaptureUs: null, filling: false, ...o,
});

/** `real` makes the output run a real jitter buffer, so the test can hear the samples the phone plays */
function fakeOutput(real?: JitterBuffer) {
  const cbs = new Set<(s: JitterStats) => void>();
  const out = {
    unlocked: 0, started: 0, stopped: 0, pushed: [] as JitterPacket[], modes: [] as string[], resets: 0,
    ramps: [] as { db: number; ms: number }[], log: [] as string[],
    unlock() { out.unlocked++; },
    async start() { out.unlock(); out.started++; },
    stop() { out.stopped++; },
    push(p: JitterPacket) { out.pushed.push(p); out.log.push("push"); real?.push(p); },
    setMode(m: string) { out.modes.push(m); real?.setMode(m as BufferMode); },
    reset() { out.resets++; out.log.push("reset"); real?.reset(); },
    ramp(db: number, ms: number) { out.ramps.push({ db, ms }); out.log.push("ramp"); real?.setRamp(db, ms); },
    outputLatencyMs: () => 10 as number | null,
    pipelineLatencyMs: () => 6,
    path: () => "fast" as const,
    onStats(cb: (s: JitterStats) => void) { cbs.add(cb); return () => cbs.delete(cb); },
    emit(s: JitterStats) { for (const cb of cbs) cb(s); },
    /** the next block the ear gets */
    pull(n = 128) { const l = new Float32Array(n), r = new Float32Array(n); real?.pull(l, r, n); return l; },
  };
  return out;
}

const state0 = { v: 1, type: "state", transport: { state: "stopped" }, setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null } };
const flush = () => vi.advanceTimersByTimeAsync(0);

async function setup(wakeLock: unknown = null, extra: { path?: "fast" | "basic"; storage?: MemoryStorage; audioPath?: AudioTransport; peer?: PeerFactory; sound?: boolean } = {}) {
  const ws = fakeNet(), audio = fakeNet();
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage: new MemoryStorage(), socket: ws.factory, now: () => 5_000_000 });
  const out = fakeOutput(extra.sound ? new JitterBuffer("balanced") : undefined);
  if (extra.path) out.path = () => extra.path as "fast";
  const player = createWsPlayer({ storage: extra.storage ?? null, client, createOutput: () => out as unknown as AudioOutput, socket: audio.factory, wakeLock: wakeLock as never, lostAfterMs: 10000, audioPath: extra.audioPath, peer: extra.peer });
  const states: string[] = [];
  player.onState((s) => states.push(s));
  // auto-answer join and audio.ticket
  const connecting = player.connect("https://pc:8843", "ana");
  const sock = ws.last();
  sock.open();
  sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
  let n = 0;
  const send = sock.send.bind(sock);
  sock.send = (d: string) => {
    send(d);
    const m = JSON.parse(d);
    if (m.type === "join") queueMicrotask(() => sock.receive({ v: 1, type: "ok", re: m.id, token: "k" }));
    if (m.type === "audio.ticket") queueMicrotask(() => sock.receive({ v: 1, type: "ok", re: m.id, ticket: "t-" + ++n }));
    if (m.type === "set_buffer") queueMicrotask(() => sock.receive({ v: 1, type: "ok", re: m.id }));
    if (m.type === "rtc.offer") queueMicrotask(() => sock.receive({ v: 1, type: "ok", re: m.id, sdp: "v=0 answer" }));
  };
  await vi.advanceTimersByTimeAsync(0);
  sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
  await connecting.catch(() => {});
  return { ws, audio, client, out, player, states, sock };
}
/** the parts of RTCPeerConnection the phone uses, so a test can hold the channel shut or open it */
class FakeChannel implements RtcChannelLike {
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(readonly label: string, readonly init: { ordered: boolean; maxRetransmits: number }) {}
  open() { this.onopen?.(); }
  receiveBinary(b: Uint8Array) { this.onmessage?.({ data: b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) }); }
}
class FakePeer implements RtcPeerLike {
  channels: FakeChannel[] = [];
  closed = 0;
  remote: { type: "answer"; sdp: string } | null = null;
  local: { sdp?: string } | null = null;
  iceGatheringState = "complete";
  onicegatheringstatechange: ((ev?: unknown) => void) | null = null;
  connectionState = "connected";
  iceConnectionState = "connected";
  onconnectionstatechange: ((ev?: unknown) => void) | null = null;
  oniceconnectionstatechange: ((ev?: unknown) => void) | null = null;
  /** the connection changed: `failed` and `closed` mean it is not carrying the sound */
  state(connection: string, ice = this.iceConnectionState) {
    this.connectionState = connection;
    this.iceConnectionState = ice;
    this.onconnectionstatechange?.();
    this.oniceconnectionstatechange?.();
  }
  constructor(readonly config: { iceServers: [] }) {}
  createDataChannel(label: string, init: { ordered: boolean; maxRetransmits: number }) {
    const c = new FakeChannel(label, init);
    this.channels.push(c);
    return c;
  }
  async createOffer() { return { type: "offer", sdp: "v=0 local" }; }
  async setLocalDescription(d: unknown) { this.local = d as { sdp?: string }; }
  get localDescription() { return this.local; }
  async setRemoteDescription(d: { type: "answer"; sdp: string }) { this.remote = d; }
  close() { this.closed++; }
}
function fakePeers() {
  const peers: FakePeer[] = [];
  return { peers, factory: ((config: { iceServers: [] }) => { const p = new FakePeer(config); peers.push(p); return p; }) as PeerFactory, last: () => peers[peers.length - 1] };
}
const audioPacket = (seq: number, flags = 0, level = 0) => encodePacket({ flags, frames: 128, seq, captureUs: 1000n, pcm: new Float32Array(256).fill(level) });
/** a packet the server sends when the mix is silent (Fade all ears, a quiet moment): the flag, no PCM */
const silentPacket = (seq: number, flags = 1) => encodePacket({ flags, frames: 128, seq, captureUs: 1000n });

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe("player", () => {
  it("creates the audio output inside the tap: start() and unlock() act before any await", async () => {
    const s = await setup();
    s.player.unlock();
    expect(s.out.unlocked).toBe(1);
    const p = s.player.start();
    expect(s.out.started).toBe(1); // synchronous, before the join/ticket round trips
    await flush();
    await p;
  });

  it("start opens /audio with a ticket; connecting until the first packet, then playing; packets reach the output with their flags", async () => {
    const s = await setup();
    const p = s.player.start();
    expect(s.states).toEqual(["connecting"]);
    await flush();
    await p;
    const a = s.audio.last();
    expect(a.url).toBe("wss://pc:8843/audio?ticket=t-1");
    expect(a.binaryType).toBe("arraybuffer");
    a.open();
    expect(s.out.resets).toBe(1);
    a.receiveBinary(audioPacket(10, 4));
    expect(s.states).toEqual(["connecting", "playing"]);
    expect(s.out.pushed[0]).toMatchObject({ seq: 10, frames: 128, discontinuity: true, silence: false });
  });

  it("loses /audio: reconnecting, a new ticket, playing again; server_lost after the limit while it keeps trying", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(1));
    s.audio.last().drop();
    expect(s.states.at(-1)).toBe("reconnecting");
    await vi.advanceTimersByTimeAsync(250);
    expect(s.audio.sockets).toHaveLength(2);
    expect(s.audio.last().url).toContain("ticket=t-2");
    for (let i = 0; i < 11; i++) { // still down: every new attempt fails
      s.audio.last().drop();
      await vi.advanceTimersByTimeAsync(1000);
    }
    expect(s.states.at(-1)).toBe("server_lost");
    s.audio.last().drop();
    await vi.advanceTimersByTimeAsync(3000);
    expect(s.audio.sockets.length).toBeGreaterThan(3);
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(50));
    expect(s.states.at(-1)).toBe("playing");
  });

  it("emits stats once a second from the output and sends them to the server as stats", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    const seen: unknown[] = [];
    s.player.onStats((x) => seen.push(x));
    s.out.emit(stats({ headCaptureUs: null }));
    expect(seen[0]).toMatchObject({ buffer_ms: 40, target_ms: 40, underruns: 1, late: 2, lost: 3, played: 100, latency_ms: null, output_latency_ms: 10, audio_path: "fast" });
    expect(s.sock.last("stats")).toMatchObject({ buffer_ms: 40, underruns: 1, lost: 3, output_latency_ms: 10 });
  });

  it("sends its own ear delay as latency_ms in stats, so the desk can name it", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    const now = 9_000_000;
    vi.spyOn(s.client, "serverNowUs").mockReturnValue(now);
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(1));
    s.out.emit(stats({ headCaptureUs: now - 30_000 }));
    // 30 ms in the buffer and on the way, 6 ms of browser pipeline, 10 ms of device
    expect(s.sock.last("stats").latency_ms).toBeCloseTo(30 + 6 + 10, 5);
    // no packets have arrived yet: the phone reports no figure at all
    const fresh = await setup();
    const p2 = fresh.player.start();
    await flush(); await p2;
    fresh.out.emit(stats({ headCaptureUs: null }));
    expect(fresh.sock.last("stats").latency_ms).toBeNull();
  });

  it("setBuffer sets the jitter target and tells the server; the saved mix buffer is applied too", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    s.player.setBuffer("safer");
    expect(s.out.modes.at(-1)).toBe("safer");
    expect(s.sock.last("set_buffer").mode).toBe("safer");
    s.sock.receive({ ...state0, mix: { sends: {}, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "faster" } });
    expect(s.out.modes.at(-1)).toBe("faster");
  });

  it("holds a screen wake lock while playing and releases it on stop", async () => {
    const release = vi.fn(async () => {});
    const request = vi.fn(async () => ({ release }));
    const s = await setup({ request });
    const p = s.player.start();
    await flush(); await p;
    expect(request).not.toHaveBeenCalled();
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(1));
    await flush();
    expect(request).toHaveBeenCalledTimes(1);
    s.player.stop();
    await flush();
    expect(release).toHaveBeenCalledTimes(1);
    expect(s.states.at(-1)).toBe("idle");
    expect(s.out.stopped).toBe(1);
  });

  it("basic audio (a plain-HTTP page) keeps Balanced; a phone an earlier build moved to Safer goes back once, and a later choice stays", async () => {
    const fresh = await setup(null, { path: "basic", storage: new MemoryStorage() });
    const p0 = fresh.player.start();
    await flush(); await p0;
    expect(fresh.sock.msgs().some((m) => m.type === "set_buffer")).toBe(false);

    const storage = new MemoryStorage();
    storage.setItem("wedgeless.basic_audio_safer", "1");
    const saferMix = { ...state0, mix: { sends: {}, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "safer" } };
    const s = await setup(null, { path: "basic", storage });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive(saferMix);
    expect(s.sock.last("set_buffer").mode).toBe("balanced");
    expect(s.out.modes.at(-1)).toBe("balanced");
    s.player.setBuffer("safer"); // the person picks Safer
    s.player.stop();
    const again = await setup(null, { path: "basic", storage });
    const p2 = again.player.start();
    await flush(); await p2;
    again.sock.receive(saferMix);
    expect(again.sock.msgs().some((m) => m.type === "set_buffer")).toBe(false);
  });

  it("the delay to the ears counts the buffer, the browser's pipeline and the device; no number while no packets arrive; a late listener gets the last stats", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    const seen: { latency_ms: number | null }[] = [];
    s.player.onStats((x) => seen.push(x));
    const now = 9_000_000;
    vi.spyOn(s.client, "serverNowUs").mockReturnValue(now);
    s.out.emit(stats({ headCaptureUs: now - 30_000 }));
    expect(seen[0].latency_ms).toBeNull(); // nothing received yet
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(1));
    s.out.emit(stats({ headCaptureUs: now - 30_000 }));
    expect(seen[1].latency_ms).toBeCloseTo(30 + 6 + 10, 5); // 30 ms in the buffer and on the way, 6 pipeline, 10 device
    const late: unknown[] = [];
    s.player.onStats((x) => late.push(x));
    expect(late).toHaveLength(1);
  });

  it("fast audio keeps the saved buffer", async () => {
    const s = await setup(null, { path: "fast", storage: new MemoryStorage() });
    const p = s.player.start();
    await flush(); await p;
    expect(s.sock.msgs().some((m) => m.type === "set_buffer")).toBe(false);
  });

  it("the stats say the sound is fading in while the packets carry the fade flag", async () => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 0 } }); // no ramp of its own
    s.audio.last().open();
    const seen: { fading_in?: boolean }[] = [];
    s.player.onStats((x) => seen.push(x));
    s.audio.last().receiveBinary(audioPacket(1, 2));
    s.out.emit(stats());
    s.audio.last().receiveBinary(audioPacket(2, 0));
    s.out.emit(stats());
    expect(seen.map((x) => x.fading_in)).toEqual([true, false]);
  });
});

// CORE-API section 11, the entry "2026-11-28 audio over WebRTC": the phone's mix on one unordered data channel, the
// same packets as /audio, and /audio itself as the fallback when the channel does not open.
describe("the WebRTC path", () => {
  const rtc = async () => {
    const peers = fakePeers();
    const s = await setup(null, { path: "fast", audioPath: "webrtc", peer: peers.factory });
    const p = s.player.start();
    await flush(); await p;
    return { ...s, peers, peer: peers.last(), channel: peers.last().channels[0] };
  };

  it("packets on the audio channel reach the output and the stats say webrtc, through the same code as /audio", async () => {
    const s = await rtc();
    expect(s.audio.sockets, "the WebRTC path opened /audio too").toHaveLength(0);
    expect(s.peer.channels).toHaveLength(1);
    expect(s.channel.label).toBe("audio");
    expect(s.channel.init).toEqual({ ordered: false, maxRetransmits: 0 });
    expect(s.channel.binaryType).toBe("arraybuffer");
    expect(s.peer.config.iceServers).toEqual([]);
    expect(s.sock.last("rtc.offer").sdp).toBe("v=0 local");
    expect(s.peer.remote).toEqual({ type: "answer", sdp: "v=0 answer" });
    s.channel.open();
    expect(s.out.resets).toBe(1);
    s.channel.receiveBinary(audioPacket(7, 4));
    expect(s.states).toEqual(["connecting", "playing"]);
    expect(s.out.pushed[0]).toMatchObject({ seq: 7, frames: 128, discontinuity: true, silence: false });
    // the gap timer runs as it does on /audio: a second without a packet while it listens is a gap
    await vi.advanceTimersByTimeAsync(1000);
    expect(s.states.at(-1)).toBe("reconnecting");
    s.out.emit(stats());
    expect(s.sock.last("stats")).toMatchObject({ transport: "webrtc" });
    const seen: { transport?: string; webrtc_failed?: boolean }[] = [];
    s.player.onStats((x) => seen.push(x));
    expect(seen.at(-1)).toMatchObject({ transport: "webrtc", webrtc_failed: false });
  });

  it("a channel that never opens falls back to /audio within 5 s, and the stats say so", async () => {
    const peers = fakePeers();
    const s = await setup(null, { path: "fast", audioPath: "webrtc", peer: peers.factory });
    const p = s.player.start();
    await flush(); await p;
    expect(peers.last().channels).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(4999);
    expect(s.audio.sockets, "the fallback came before 5 s").toHaveLength(0);
    await vi.advanceTimersByTimeAsync(2);
    expect(peers.last().closed).toBe(1);
    expect(s.audio.last().url).toContain("/audio?ticket=t-1");
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(1));
    expect(s.states.at(-1)).toBe("playing");
    s.out.emit(stats());
    expect(s.sock.last("stats")).toMatchObject({ transport: "websocket" });
    const seen: { transport?: string; webrtc_failed?: boolean }[] = [];
    s.player.onStats((x) => seen.push(x));
    expect(seen.at(-1)).toMatchObject({ transport: "websocket", webrtc_failed: true });
  });

  it("stop closes the peer connection like the /audio socket", async () => {
    const s = await rtc();
    s.channel.open();
    s.channel.receiveBinary(audioPacket(1));
    s.player.stop();
    expect(s.peer.closed).toBe(1);
    s.channel.receiveBinary(audioPacket(2)); // nothing listens on the closed channel
    expect(s.out.pushed).toHaveLength(1);
    expect(s.states.at(-1)).toBe("idle");
  });

  it("choosing another audio path restarts the audio on it", async () => {
    const s = await rtc();
    s.channel.open();
    s.channel.receiveBinary(audioPacket(1));
    s.player.setAudioPath("websocket");
    await flush();
    expect(s.peer.closed).toBe(1);
    expect(s.audio.sockets).toHaveLength(1);
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(2));
    expect(s.out.pushed).toHaveLength(2);
  });
});

// CORE-API section 11, the entry "2026-11-30 audio over WebRTC": every start of a stream, on either path, and every
// change of path starts the phone's own safe start, so nothing audible ever begins at full level.
describe("the phone's own safe start on every start", () => {
  const SAFETY = { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 };
  const LEVEL = 0.5;
  /** the balanced target is 40 ms: 16 packets fill it, so the first pull after them plays the stream */
  const FILL = 16;
  const play = (from: number, on: { receiveBinary(b: Uint8Array): void }) => {
    for (let i = 0; i < FILL; i++) on.receiveBinary(audioPacket(from + i, 0, LEVEL));
  };
  const safeLevel = LEVEL * Math.pow(10, SAFETY.safe_start_db / 20); // what -20 dB of the stream is

  it("a fresh start ramps the output: the first sound the phone plays is at the safe level", async () => {
    const s = await setup(null, { sound: true });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    const a = s.audio.last();
    a.open();
    expect(s.out.ramps, "a ramp before the sound arrives would be spent on the filling buffer").toEqual([]);
    play(1, a);
    expect(s.out.ramps).toEqual([{ db: -20, ms: 4000 }]);
    expect(s.out.log.slice(0, 3), "the ramp is set before the first sound packet is pushed").toEqual(["reset", "ramp", "push"]);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);
  });

  it("choosing another path ramps again: the first sound on each path is at the safe level", async () => {
    const peers = fakePeers();
    const s = await setup(null, { sound: true, audioPath: "websocket", peer: peers.factory });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    let a = s.audio.last();
    a.open();
    play(1, a);
    expect(s.out.ramps).toHaveLength(1);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);

    s.player.setAudioPath("webrtc");
    await flush(); await flush();
    const ch = peers.last().channels[0];
    ch.open();
    play(100, ch);
    expect(s.out.ramps, "the change to WebRTC did not ramp the output").toHaveLength(2);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);

    s.player.setAudioPath("websocket");
    await flush(); await flush();
    a = s.audio.last();
    a.open();
    play(200, a);
    expect(s.out.ramps, "the change back to /audio did not ramp the output").toHaveLength(3);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);
  });

  it("an RTC reconnect ramps again: the first sound on the new channel is at the safe level", async () => {
    const peers = fakePeers();
    const s = await setup(null, { sound: true, audioPath: "webrtc", peer: peers.factory });
    let p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    peers.last().channels[0].open();
    play(1, peers.last().channels[0]);
    expect(s.out.ramps).toHaveLength(1);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);

    s.player.stop();
    p = s.player.start();
    await flush(); await p;
    const ch = peers.last().channels[0];
    ch.open();
    play(300, ch);
    expect(s.out.ramps, "the reconnected channel did not ramp the output").toHaveLength(2);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);
  });

  it("a phone that slept 30 s with its timers frozen ramps when the packets come back", async () => {
    const s = await setup(null, { sound: true });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    let clock = 1000;
    vi.spyOn(performance, "now").mockImplementation(() => clock);
    const a = s.audio.last();
    a.open();
    play(1, a);
    expect(s.out.ramps).toHaveLength(1);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);

    clock += 30000; // the phone slept: performance.now runs on, no timer fired
    play(100, a);
    expect(s.out.ramps, "the phone did not ramp after the sleep").toHaveLength(2);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);
  });

  it("a phone that slept 30 s with performance.now stopped ramps on the wall clock's 30 s", async () => {
    const s = await setup(null, { sound: true });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    let clock = 1000;
    vi.spyOn(performance, "now").mockImplementation(() => clock);
    vi.setSystemTime(1_000_000);
    const a = s.audio.last();
    a.open();
    play(1, a);
    expect(s.out.ramps).toHaveLength(1);

    clock += 100; // the CPU slept: performance.now barely moved
    vi.setSystemTime(1_000_000 + 30000); // the wall clock did
    play(100, a);
    expect(s.out.ramps, "the phone did not ramp after the sleep").toHaveLength(2);
  });

  it("a wall clock that steps back an hour with normal arrivals is no gap: no ramp", async () => {
    const s = await setup(null, { sound: true });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    const a = s.audio.last();
    a.open();
    play(1, a);
    expect(s.out.ramps).toHaveLength(1);

    vi.setSystemTime(Date.now() - 3600_000); // the phone's clock was corrected backwards
    play(100, a);
    expect(s.out.ramps, "a clock stepped back cancelled the phone's own gap").toHaveLength(1);
  });
});

// CORE-API section 11, the entry "2026-11-30 audio over WebRTC": a channel that dies after it opened (3 s without a
// packet, a failed connection or ICE) is dropped by the phone itself, and /audio carries the sound from then on.
describe("the WebRTC path that dies", () => {
  const SAFETY = { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 };
  const LEVEL = 0.5;
  const safeLevel = LEVEL * Math.pow(10, SAFETY.safe_start_db / 20);
  const play = (from: number, on: { receiveBinary(b: Uint8Array): void }, n = 16) => {
    for (let i = 0; i < n; i++) on.receiveBinary(audioPacket(from + i, 0, LEVEL));
  };
  /** listening on the WebRTC path, the channel open and one packet through it */
  const live = async () => {
    const peers = fakePeers();
    const s = await setup(null, { sound: true, audioPath: "webrtc", peer: peers.factory });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    const channel = peers.last().channels[0];
    channel.open();
    channel.receiveBinary(audioPacket(1, 0, LEVEL));
    return { ...s, peers, peer: peers.last(), channel };
  };
  const quiet = (s: { player: { onStats(cb: (x: { transport?: string; webrtc_failed?: boolean }) => void): () => void }; out: { emit(x: JitterStats): void } }) => {
    s.out.emit(stats());
    const seen: { transport?: string; webrtc_failed?: boolean }[] = [];
    s.player.onStats((x) => seen.push(x));
    return seen.at(-1);
  };

  it("3 s without a packet on the open channel: /audio takes over, through the ramp, and the stats say so", async () => {
    const s = await live();
    await vi.advanceTimersByTimeAsync(2999);
    expect(s.audio.sockets, "the fallback came before 3 s").toHaveLength(0);
    await vi.advanceTimersByTimeAsync(2);
    expect(s.peer.closed).toBe(1);
    expect(s.audio.sockets).toHaveLength(1);
    s.audio.last().open();
    play(100, s.audio.last());
    expect(s.out.ramps.length, "the fallback did not ramp the output").toBe(2);
    expect(s.out.pull()[0]).toBeCloseTo(safeLevel, 3);
    const st = quiet(s);
    expect(s.sock.last("stats"), "the phone does not tell the server it went back").toMatchObject({ transport: "websocket" });
    expect(st, "the phone does not say it went back").toMatchObject({ transport: "websocket", webrtc_failed: true });
  });

  it("a failed connection, or failed ICE, sends it back at once like 3 s of silence", async () => {
    const a = await live();
    a.peer.state("failed");
    await flush();
    expect(a.peer.closed).toBe(1);
    expect(a.audio.sockets).toHaveLength(1);
    a.audio.last().open();
    play(100, a.audio.last());
    expect(a.out.ramps.length).toBe(2);
    expect(a.out.pull()[0]).toBeCloseTo(safeLevel, 3);
    expect(quiet(a)).toMatchObject({ transport: "websocket", webrtc_failed: true });

    const b = await live();
    b.peer.state(b.peer.connectionState, "failed");
    await flush();
    expect(b.audio.sockets, "failed ICE did not send it back").toHaveLength(1);
    expect(b.peer.closed).toBe(1);
  });

  it("after the fallback, stop and Listen again stays on /audio until WebRTC is chosen again", async () => {
    const s = await live();
    s.peer.state("failed");
    await flush();
    expect(s.audio.sockets).toHaveLength(1);
    s.player.stop();
    const p = s.player.start();
    await flush(); await p;
    expect(s.peers.peers, "stop() silently retried WebRTC").toHaveLength(1);
    expect(s.audio.sockets).toHaveLength(2);
    s.audio.last().open();
    s.audio.last().receiveBinary(audioPacket(9, 0, LEVEL));
    expect(s.states.at(-1)).toBe("playing");

    s.player.setAudioPath("webrtc"); // the musician chooses it again
    await flush(); await flush();
    expect(s.peers.peers).toHaveLength(2);
  });
});

// CORE-API section 8 and 11 (the entry "2026-11-27 Sunday wave 3"): the sound gap of a phone that listens. A musician's
// state carries its own safety settings, and its phone ramps its own output when the sound comes back by itself.
describe("a sound gap", () => {
  const SAFETY = { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 };
  /** listening, /audio open, no packet yet */
  const listen = async (safety: unknown = SAFETY) => {
    const s = await setup();
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety });
    s.audio.last().open();
    return s;
  };

  it("says reconnecting after 1 s without a packet, and playing again when the packets come back", async () => {
    const s = await listen();
    s.audio.last().receiveBinary(audioPacket(1));
    expect(s.states.at(-1)).toBe("playing");
    await vi.advanceTimersByTimeAsync(900);
    expect(s.states.at(-1)).toBe("playing");
    await vi.advanceTimersByTimeAsync(200);
    expect(s.states.at(-1)).toBe("reconnecting");
    s.audio.last().receiveBinary(audioPacket(2));
    expect(s.states.at(-1)).toBe("playing");
  });

  it("packets back without the fade flag ramp the phone's own output from safe start to its level over fade_in_ms", async () => {
    const s = await listen({ ceiling_db: -6, safe_start_db: -20, fade_in_ms: 1500 });
    s.audio.last().receiveBinary(audioPacket(1));
    expect(s.out.ramps).toEqual([{ db: -20, ms: 1500 }]); // the fresh start ramps as well (2026-11-30)
    await vi.advanceTimersByTimeAsync(2000);
    expect(s.out.ramps).toHaveLength(1); // a gap under 1 s has not happened yet
    s.audio.last().receiveBinary(audioPacket(2));
    expect(s.out.ramps).toEqual([{ db: -20, ms: 1500 }, { db: -20, ms: 1500 }]); // and one more when the sound is back
    const seen: (boolean | undefined)[] = [];
    s.player.onStats((x) => seen.push(x.fading_in));
    s.out.emit(stats());
    await vi.advanceTimersByTimeAsync(1600);
    s.out.emit(stats());
    expect(seen).toEqual([true, false]); // fading_in while it ramps, and not after fade_in_ms
  });

  it("the default settings ramp the phone when its state has none", async () => {
    const s = await listen(undefined);
    s.audio.last().receiveBinary(audioPacket(1));
    await vi.advanceTimersByTimeAsync(1200);
    s.audio.last().receiveBinary(audioPacket(2));
    expect(s.out.ramps).toEqual([{ db: -20, ms: 4000 }, { db: -20, ms: 4000 }]); // one at the start, one after the gap
  });

  it("packets that carry the fade flag after a gap are ramped too: the server's own fade-in may be nearly over", async () => {
    const s = await listen();
    s.audio.last().receiveBinary(audioPacket(1));
    await vi.advanceTimersByTimeAsync(1500);
    s.audio.last().receiveBinary(silentPacket(2, 3)); // a silent packet of that fade-in does not use the ramp up
    expect(s.out.ramps).toHaveLength(1);
    s.audio.last().receiveBinary(audioPacket(3, 2));
    expect(s.out.ramps).toEqual([{ db: -20, ms: 4000 }, { db: -20, ms: 4000 }]);
  });

  it.each([["a start", false], ["a gap", true]])("%s that meets the end of the server's fade-in begins at the safe level, and both ramps end at full level", async (_, gap) => {
    const LEVEL = 0.5;
    const s = await setup(null, { sound: true });
    const p = s.player.start();
    await flush(); await p;
    s.sock.receive({ ...state0, safety: SAFETY });
    const a = s.audio.last();
    a.open();
    let seq = 1;
    const send = (level: number, flags = 0) => a.receiveBinary(audioPacket(seq++, flags, level));
    const peak = () => s.out.pull().reduce((m, x) => Math.max(m, Math.abs(x)), 0);
    if (gap) {
      for (let i = 0; i < 1700; i++) { send(LEVEL); s.out.pull(); } // past the start's own 4 s
      expect(peak()).toBeCloseTo(LEVEL, 4);
      for (let i = 0; i < 60; i++) s.out.pull(); // the buffer runs dry
      await vi.advanceTimersByTimeAsync(1500);
    }
    seq += 1462; // what the server sent meanwhile and never arrived
    let first = 0;
    for (let i = 0; i < 38 || first === 0; i++) { // the server is 0.1 s from the end of its own fade-in
      send(LEVEL * Math.pow(10, -0.5 / 20), 2);
      first ||= peak();
    }
    expect(first).toBeGreaterThan(0);
    expect(first, "the first sound is not at the safe level").toBeLessThan(LEVEL * 0.15);
    let last = 0;
    for (let i = 0; i < 1700; i++) {
      send(LEVEL);
      last = peak();
      expect(last).toBeLessThanOrEqual(LEVEL + 1e-4);
    }
    expect(last, "the level stays off for good").toBeCloseTo(LEVEL, 4);
  });

  it("a gap that ends between songs holds the ramp for the next sound: silence packets do not use it up", async () => {
    const s = await listen({ ceiling_db: -6, safe_start_db: -20, fade_in_ms: 1500 });
    s.audio.last().receiveBinary(audioPacket(1));
    await vi.advanceTimersByTimeAsync(1200); // the sound stopped
    expect(s.states.at(-1)).toBe("reconnecting");
    for (let i = 2; i <= 8; i++) { // 3 s of silence packets, no fade flag: the song after this one is not here yet
      s.audio.last().receiveBinary(silentPacket(i, 0));
      await vi.advanceTimersByTimeAsync(400);
    }
    expect(s.out.ramps).toHaveLength(1); // the start ramp only: the ramp waits for the sound
    s.audio.last().receiveBinary(audioPacket(9));
    expect(s.out.ramps).toHaveLength(2); // it starts at the sound packet, before that packet is pushed
    expect(s.out.pushed.at(-1)?.seq).toBe(9);
    expect(s.out.pushed.filter((p) => p.seq === 9)).toHaveLength(1);
  });

  it("a gap under 1 s is ordinary jitter: no reconnecting, no ramp", async () => {
    const s = await listen();
    s.audio.last().receiveBinary(audioPacket(1));
    await vi.advanceTimersByTimeAsync(500);
    s.audio.last().receiveBinary(audioPacket(2));
    expect(s.states).not.toContain("reconnecting");
    expect(s.out.ramps).toHaveLength(1); // the start ramp only
  });

  it("a fade-all-ears silence is not a gap: silence packets keep coming", async () => {
    const s = await listen();
    for (let i = 1; i <= 6; i++) {
      s.audio.last().receiveBinary(silentPacket(i)); // silent, every 500 ms
      await vi.advanceTimersByTimeAsync(500);
    }
    expect(s.states).not.toContain("reconnecting");
    expect(s.out.ramps).toEqual([]);
  });

  it("the delay gives no number while no packets arrive: the buffer head only ages", async () => {
    const s = await listen();
    s.audio.last().receiveBinary(audioPacket(1));
    const now = 9_000_000;
    vi.spyOn(s.client, "serverNowUs").mockReturnValue(now);
    const seen: { latency_ms: number | null }[] = [];
    s.player.onStats((x) => seen.push(x));
    s.out.emit(stats({ headCaptureUs: now - 30_000 }));
    expect(seen.at(-1)?.latency_ms).toBeGreaterThan(0);
    await vi.advanceTimersByTimeAsync(1200); // the sound stops
    s.out.emit(stats({ headCaptureUs: now - 30_000 }));
    expect(seen.at(-1)?.latency_ms).toBeNull();
  });
});
