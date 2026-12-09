// The Player (CORE-API section 10) over the shared ws client and an AudioOutput.
//
// Differences from the doc comment on Player.connect, on purpose:
// - connect() does /ws hello + join only. The audio ticket is single use and lives 30 s, so it is fetched by start()
//   (and again after every audio reconnect), right before /audio is opened.
// - unlock() is an extra, synchronous method: the phone calls it FIRST inside the tap (iOS wants the AudioContext
//   created and resumed inside the gesture); start() calls it too, before its first await.

import type { Player, PlayerState, PlayerStats } from "./api";
import { decodePacket } from "./packet";
import type { AudioTransport, BufferMode, SafetySettings } from "./protocol";
import type { AudioOutput } from "./audio-output";
import type { JitterStats } from "./jitter";
import { createKeepAwakeVideo, type KeepAwake } from "./keep-awake";
import { ServerError, wsUrl, defaultSocketFactory, type SocketFactory, type SocketLike, type StorageLike, type WsClient } from "./ws-client";

export interface WakeLockSentinelLike {
  release(): Promise<void>;
  addEventListener?(type: "release", cb: () => void): void;
}
export interface WakeLockLike {
  request(type: "screen"): Promise<WakeLockSentinelLike>;
}

export interface PlayerOptions {
  client: WsClient;
  createOutput: (mode: BufferMode) => AudioOutput;
  /** socket factory for /audio */
  socket?: SocketFactory;
  /** the audio path: "websocket" (/audio) or "webrtc" (the data channel); default: this phone's saved choice */
  audioPath?: AudioTransport;
  /** RTCPeerConnection, for the WebRTC path; default: the browser's */
  peer?: PeerFactory;
  /** default: navigator.wakeLock when the browser has it */
  wakeLock?: WakeLockLike | null;
  /** used while the browser has no wake lock; default: a silent looping video (needs a document) */
  keepAwake?: KeepAwake | null;
  /** where the one-time move of basic audio from Safer back to Balanced is remembered; default: localStorage */
  storage?: StorageLike | null;
  /** reconnecting for this long -> server_lost (it keeps trying) */
  lostAfterMs?: number;
  backoffBaseMs?: number;
  backoffMaxMs?: number;
}

export interface WsPlayer extends Player {
  unlock(): void;
  /** what the browser's audio is doing ("running (playback)"), for the Connection sheet; null before start() */
  audioState(): string | null;
  getState(): PlayerState;
  /** the audio path this phone uses (CORE-API 11, 2026-11-28) */
  audioPath(): AudioTransport;
  /** switches the audio path and starts the audio on it at once (the Settings sheet) */
  setAudioPath(p: AudioTransport): void;
  /** failures with no caller (a refused set_buffer, a wake lock that failed) */
  onError(cb: (e: unknown) => void): () => void;
}

// ---- the WebRTC path (CORE-API 11, 2026-11-28): the parts of RTCPeerConnection and its channel the phone uses ----

export interface RtcChannelLike {
  binaryType: string;
  onopen: (() => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
  onclose: (() => void) | null;
}
export interface RtcPeerLike {
  createDataChannel(label: string, init: { ordered: boolean; maxRetransmits: number }): RtcChannelLike;
  createOffer(): Promise<{ type?: string; sdp?: string }>;
  setLocalDescription(desc: unknown): Promise<void>;
  setRemoteDescription(desc: { type: "answer"; sdp: string }): Promise<void>;
  readonly localDescription: { sdp?: string } | null;
  readonly iceGatheringState: string;
  onicegatheringstatechange: ((ev?: unknown) => void) | null;
  /** `failed` or `closed` means the channel is not carrying the sound any more */
  readonly connectionState: string;
  onconnectionstatechange: ((ev?: unknown) => void) | null;
  readonly iceConnectionState: string;
  oniceconnectionstatechange: ((ev?: unknown) => void) | null;
  close(): void;
}
export type PeerFactory = (config: { iceServers: [] }) => RtcPeerLike;
const defaultPeerFactory: PeerFactory = (config) => new RTCPeerConnection(config) as unknown as RtcPeerLike;

/** set by the build that started basic audio on Safer (the buffer did not adapt then) */
const BASIC_SAFER_KEY = "wedgeless.basic_audio_safer";
const BASIC_BALANCED_KEY = "wedgeless.basic_audio_balanced";
/** where this phone keeps its audio path choice (the Settings sheet) */
export const AUDIO_PATH_KEY = "wedgeless.audio_path";
/** no audio packet for this long while it listens: the sound stopped (CORE-API 8, 11 wave 3) */
const GAP_MS = 1000;
/** the WebRTC channel must open within this long, else /audio carries the sound (CORE-API 11, 2026-11-28) */
const RTC_OPEN_MS = 5000;
/** an open WebRTC channel with no packet for this long is dead (ICE failed, a WiFi roam): /audio takes over */
const RTC_STALL_MS = 3000;
/** the server answers without trickle: the offer waits for ICE gathering, but never this long */
const RTC_ICE_MS = 2000;
/** before any state arrives: CORE-API section 8's defaults */
const DEFAULT_SAFETY: SafetySettings = { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 };

/** the audio path this phone uses: the URL's `?audio=` for a test, else the choice saved on this phone */
export function readAudioPath(storage: StorageLike | null = globalThis.localStorage ?? null): AudioTransport {
  const q = new URLSearchParams(globalThis.location?.search ?? "").get("audio");
  if (q === "webrtc" || q === "websocket") return q;
  return storage?.getItem(AUDIO_PATH_KEY) === "webrtc" ? "webrtc" : "websocket";
}

/** a phone's `state.safety` is its own numbers; the engineer's is the book (a phone never reads that) */
function ownSafety(v: unknown): SafetySettings | null {
  const s = v as Partial<SafetySettings> | null | undefined;
  if (!s || typeof s !== "object") return null;
  if (typeof s.ceiling_db !== "number" || typeof s.safe_start_db !== "number" || typeof s.fade_in_ms !== "number") return null;
  return { ceiling_db: s.ceiling_db, safe_start_db: s.safe_start_db, fade_in_ms: s.fade_in_ms };
}

export function createWsPlayer(opts: PlayerOptions): WsPlayer {
  const { client, createOutput } = opts;
  const socketFactory = opts.socket ?? defaultSocketFactory;
  const createPeer = opts.peer ?? defaultPeerFactory;
  const wakeLock = opts.wakeLock === undefined ? ((globalThis.navigator as { wakeLock?: WakeLockLike } | undefined)?.wakeLock ?? null) : opts.wakeLock;
  const keepAwake = opts.keepAwake !== undefined ? opts.keepAwake : wakeLock || !globalThis.document ? null : createKeepAwakeVideo(globalThis.document);
  const lostAfterMs = opts.lostAfterMs ?? 10000;
  const backoffBase = opts.backoffBaseMs ?? 250;
  const backoffMax = opts.backoffMaxMs ?? 3000;

  let state: PlayerState = "idle";
  let baseUrl: string | null = null;
  let mode: BufferMode = "balanced";
  let fading = false;
  const storage = opts.storage === undefined ? (globalThis.localStorage ?? null) : opts.storage;
  /** the path this phone chose; a WebRTC channel that does not open falls back to /audio for the session */
  let audioPath: AudioTransport = opts.audioPath ?? readAudioPath(storage);
  /** the path the audio arrives on now (its `stats.transport`) */
  let transport: AudioTransport = "websocket";
  /** WebRTC was chosen but its channel did not open, or it died: /audio carries the sound (the Connection sheet says so) */
  let webrtcFailed = false;
  let output: AudioOutput | null = null;
  let offStats: (() => void) | null = null;
  let audio: SocketLike | null = null;
  let peer: RtcPeerLike | null = null;
  let channel: RtcChannelLike | null = null;
  let rtcTimer: ReturnType<typeof setTimeout> | null = null;
  /** the open WebRTC channel's watchdog: it is dropped when no packet comes */
  let rtcStallTimer: ReturnType<typeof setTimeout> | null = null;
  /** when the last packet arrived, on the phone's own clock and on the wall clock (the gap is the larger) */
  let lastPacketAt: number | null = null;
  let lastPacketWall = 0;
  let wanted = false;
  let gotPacket = false;
  let attempt = 0;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let lostTimer: ReturnType<typeof setTimeout> | null = null;
  let lock: WakeLockSentinelLike | null = null;
  let lockWanted = false;
  let lastStats: PlayerStats | null = null;
  /** the phone's own hearing-safety settings (CORE-API 8): what its own safe start ramps by */
  let safety: SafetySettings = DEFAULT_SAFETY;
  /** the sound stopped (no packet for GAP_MS) and has not come back yet */
  let soundGap = false;
  /** the phone's own safe start is running */
  let ramping = false;
  /** a ramp that waits for the first sound packet (silence packets do not use it up) */
  let rampHeld = false;
  let gapTimer: ReturnType<typeof setTimeout> | null = null;
  let rampTimer: ReturnType<typeof setTimeout> | null = null;
  const stateCbs = new Set<(s: PlayerState) => void>();
  const statsCbs = new Set<(s: PlayerStats) => void>();
  const errorCbs = new Set<(e: unknown) => void>();

  const report = (e: unknown) => {
    if (errorCbs.size === 0) console.error(e);
    for (const cb of errorCbs) cb(e);
  };

  const setState = (s: PlayerState) => {
    if (state === s) return;
    state = s;
    for (const cb of stateCbs) cb(s);
    lockWanted = s === "playing";
    syncLock();
  };

  function syncLock() {
    if (lockWanted && !lock && wakeLock) {
      wakeLock
        .request("screen")
        .then((l) => {
          if (!lockWanted) {
            void l.release();
            return;
          }
          lock = l;
          l.addEventListener?.("release", () => {
            if (lock === l) lock = null;
          });
        })
        .catch(report);
    } else if (!lockWanted && lock) {
      const l = lock;
      lock = null;
      l.release().catch(report);
    }
  }
  // the browser drops the lock when the page is hidden; take it again when it is back
  globalThis.document?.addEventListener?.("visibilitychange", () => {
    if (globalThis.document.visibilityState === "visible") syncLock();
  });

  // the saved mix carries the buffer mode: follow it (also set by setBuffer through the server), and keep this
  // musician's own safety settings, so the phone can ramp itself after a sound gap (CORE-API 8, 11 wave 3)
  client.onState((s) => {
    const b = s.mix?.buffer;
    if (b && b !== mode) {
      mode = b;
      output?.setMode(b);
      leaveForcedSafer();
    }
    safety = ownSafety(s.safety) ?? safety;
  });

  // an earlier build put basic audio (a plain-HTTP page) on Safer by itself. The buffer adapts now, so Balanced is the
  // default there too: a phone that was moved to Safer goes back once; a choice made after that stays.
  function leaveForcedSafer() {
    if (output?.path() !== "basic" || mode !== "safer" || !storage?.getItem(BASIC_SAFER_KEY) || storage.getItem(BASIC_BALANCED_KEY)) return;
    player.setBuffer("balanced");
  }

  const clearTimers = () => {
    if (retryTimer) clearTimeout(retryTimer);
    if (lostTimer) clearTimeout(lostTimer);
    if (gapTimer) clearTimeout(gapTimer);
    if (rampTimer) clearTimeout(rampTimer);
    if (rtcStallTimer) clearTimeout(rtcStallTimer);
    retryTimer = lostTimer = gapTimer = rampTimer = rtcStallTimer = null;
  };

  /** the sound is expected: one more second without a packet means it stopped */
  function armedGap(): void {
    if (gapTimer) clearTimeout(gapTimer);
    gapTimer = setTimeout(onGap, GAP_MS);
  }

  /** no packet for a second while listening: say so, and ramp the output when the sound comes back */
  function onGap(): void {
    gapTimer = null;
    if (!wanted) return;
    soundGap = true;
    if (state === "playing" || state === "connecting") setState("reconnecting");
  }

  /** the phone's own safe start: from `safe_start_db` below its level back up over `fade_in_ms` (no click) */
  function startRamp(): void {
    const out = output;
    const db = safety.safe_start_db;
    const ms = Math.round(safety.fade_in_ms);
    if (!out || !(db < 0) || !(ms > 0)) return;
    out.ramp(db, ms);
    ramping = true;
    if (rampTimer) clearTimeout(rampTimer);
    rampTimer = setTimeout(() => {
      rampTimer = null;
      ramping = false;
    }, ms);
  }

  /**
   * The sound starts here: a fresh start, a change of path, a fallback. The buffer is dropped and refilled, and the
   * phone's own safe start is armed: it runs from the first sound packet, so nothing audible begins at full level.
   */
  function armStart(): void {
    output?.reset();
    rampHeld = true;
    armedGap();
  }

  /** the sound stopped with the socket up (a WiFi drop); it is not a loss of /audio */
  function forgetGap(): void {
    if (gapTimer) clearTimeout(gapTimer);
    gapTimer = null;
    soundGap = false;
  }

  /** the open WebRTC channel had no packet for 3 s: it is dead, /audio carries the sound from here on */
  function armedRtcStall(): void {
    if (rtcStallTimer) clearTimeout(rtcStallTimer);
    rtcStallTimer = setTimeout(() => {
      rtcStallTimer = null;
      fallbackToAudio();
    }, RTC_STALL_MS);
  }

  function closeAudio() {
    const s = audio;
    audio = null;
    if (s) {
      s.onopen = s.onmessage = s.onclose = s.onerror = null;
      try {
        s.close();
      } catch {
        // already closed
      }
    }
  }

  function closeRtc() {
    if (rtcTimer) clearTimeout(rtcTimer);
    rtcTimer = null;
    if (rtcStallTimer) clearTimeout(rtcStallTimer);
    rtcStallTimer = null;
    const p = peer, ch = channel;
    peer = null;
    channel = null;
    if (ch) ch.onopen = ch.onmessage = ch.onclose = null;
    if (p) {
      p.onicegatheringstatechange = null;
      p.onconnectionstatechange = null;
      p.oniceconnectionstatechange = null;
      try {
        p.close();
      } catch {
        // already closed
      }
    }
  }

  /** one audio packet (CORE-API 6): the same decode, gap timer, phone ramp and push on both paths */
  function onAudioPacket(data: ArrayBuffer) {
    let p;
    try {
      p = decodePacket(data);
    } catch (e) {
      report(e); // the sequence gap of the next packet counts it as lost
      return;
    }
    fading = p.fade;
    // a gap is measured when the next packet lands, not only by the timer: a phone whose timers were frozen
    // (a sleep) wakes with the gap timer unrun, and this catches it
    const now = performance.now();
    const wall = Date.now();
    // performance.now may stop while the CPU sleeps (Safari, Chrome on Android), so the wall clock covers that. The
    // larger of the two wins: a clock that steps forward only costs one extra ramp, and one that steps back never
    // cancels the phone's own gap.
    const slept = lastPacketAt !== null && Math.max(now - lastPacketAt, wall - lastPacketWall) >= GAP_MS;
    lastPacketAt = now;
    lastPacketWall = wall;
    const back = soundGap || slept;
    soundGap = false;
    armedGap();
    if (channel) armedRtcStall(); // the open WebRTC channel is alive
    if (!gotPacket || back) {
      gotPacket = true;
      if (lostTimer) clearTimeout(lostTimer);
      lostTimer = null;
      setState("playing");
    }
    // The phone ramps at every start of a stream, at every change of path, and after any gap of 1 s or more, whatever
    // the packet carries: the fade flag does not say how far the server's own fade-in is (its last 0.1 s is near full
    // level, and the packets before it may have been lost). The two ramps together are only quieter, and each ends at
    // full level. A silent packet (the gap ended between songs) holds the ramp for the first sound packet.
    if (back) rampHeld = true;
    if (rampHeld && !p.silence) {
      rampHeld = false;
      startRamp();
    }
    output?.push({
      seq: p.seq, frames: p.frames, silence: p.silence, discontinuity: p.discontinuity,
      captureUs: Number(p.captureUs), pcm: p.pcm,
    });
  }

  /** the WebRTC channel is not coming, or died: /audio takes over, and the phone says so (CORE-API 11, 2026-11-28, 11-30) */
  function fallbackToAudio() {
    if (webrtcFailed) return;
    webrtcFailed = true;
    closeRtc();
    // /audio arms the phone's own safe start when it opens, so the fallback goes through the ramp as well
    openAudio().catch(onOpenFailure);
  }

  /** waits for ICE gathering to finish, but no longer than ms (the server answers without trickle) */
  function waitIce(p: RtcPeerLike, ms: number): Promise<void> {
    if (p.iceGatheringState === "complete") return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        p.onicegatheringstatechange = null;
        resolve();
      };
      const timer = setTimeout(done, ms);
      p.onicegatheringstatechange = () => {
        if (p.iceGatheringState === "complete") done();
      };
    });
  }

  /** the phone's mix on one unordered data channel: the same packets as /audio (CORE-API 11, 2026-11-28) */
  async function openRtc(): Promise<void> {
    const p = createPeer({ iceServers: [] });
    peer = p;
    const ch = p.createDataChannel("audio", { ordered: false, maxRetransmits: 0 });
    ch.binaryType = "arraybuffer";
    channel = ch;
    ch.onmessage = (ev) => {
      if (channel !== ch || !(ev.data instanceof ArrayBuffer)) return;
      onAudioPacket(ev.data);
    };
    ch.onopen = () => {
      if (channel !== ch) return;
      if (rtcTimer) clearTimeout(rtcTimer);
      rtcTimer = null;
      attempt = 0;
      transport = "webrtc";
      armStart();
      armedRtcStall(); // an open channel that carries no sound is dead (CORE-API 11, 2026-11-30)
    };
    ch.onclose = () => {
      if (channel === ch) fallbackToAudio(); // the channel went: /audio carries the sound
    };
    // a connection that failed or closed, or ICE that failed, is the channel not carrying the sound any more
    const died = () => {
      if (peer !== p) return;
      if (p.connectionState === "failed" || p.connectionState === "closed" || p.iceConnectionState === "failed") fallbackToAudio();
    };
    p.onconnectionstatechange = died;
    p.oniceconnectionstatechange = died;
    rtcTimer = setTimeout(() => {
      rtcTimer = null;
      if (channel !== ch || transport === "webrtc") return;
      fallbackToAudio();
    }, RTC_OPEN_MS);
    try {
      const offer = await p.createOffer();
      await p.setLocalDescription(offer);
      await waitIce(p, RTC_ICE_MS);
      if (peer !== p || !wanted) return;
      const answer = await client.rtcOffer(p.localDescription?.sdp ?? "");
      if (peer !== p || !wanted) return;
      await p.setRemoteDescription({ type: "answer", sdp: answer });
    } catch (e) {
      if (peer !== p) return; // the fallback or stop() already took over
      fallbackToAudio();
      report(e);
    }
  }

  /** one path at a time: the chosen one, and /audio after a WebRTC channel that did not open */
  async function openChosen(): Promise<void> {
    if (audioPath === "webrtc" && !webrtcFailed) {
      await openRtc();
      return;
    }
    await openAudio();
  }

  /** another audio path was chosen: the sound starts again on it (CORE-API 11, 2026-11-28) */
  function restartAudio() {
    if (!wanted) return;
    closeAudio();
    closeRtc();
    gotPacket = false;
    attempt = 0;
    if (retryTimer) clearTimeout(retryTimer);
    retryTimer = null;
    openChosen().catch(onOpenFailure);
  }

  function onStats(js: JitterStats) {
    const out = output;
    if (!out) return;
    const rtt = client.rttMs() ?? 0;
    const outLat = out.outputLatencyMs();
    const now = client.serverNowUs();
    // from the capture of the frame at the head of the buffer to the ear: its age now, the way through the browser
    // (the pull block and baseLatency) and the device's own delay. No number while no packets arrive: the head only ages.
    const sample = !soundGap && gotPacket && now !== null && js.headCaptureUs !== null
      ? (now - js.headCaptureUs) / 1000 + out.pipelineLatencyMs() + (outLat ?? 0)
      : null;
    // one reading catches the buffer anywhere between two pulls: smooth it, so the number shown is the usual delay
    const prev = lastStats?.latency_ms ?? null;
    const latency = sample === null || prev === null || Math.abs(sample - prev) > 40 ? sample : prev + (sample - prev) * 0.3;
    const stats: PlayerStats = {
      buffer_ms: js.buffer_ms, target_ms: js.target_ms, underruns: js.underruns, late: js.late, lost: js.lost,
      played: js.played, rtt_ms: rtt, latency_ms: latency, output_latency_ms: outLat, audio_path: out.path() ?? undefined, fading_in: fading || ramping,
      transport, webrtc_failed: webrtcFailed,
    };
    lastStats = stats;
    for (const cb of statsCbs) cb(stats);
    if (client.isOpen) {
      client.send("stats", {
        buffer_ms: stats.buffer_ms, target_ms: stats.target_ms, underruns: stats.underruns, late: stats.late,
        lost: stats.lost, played: stats.played, rtt_ms: stats.rtt_ms, output_latency_ms: stats.output_latency_ms,
        latency_ms: stats.latency_ms, transport: stats.transport,
      });
    }
  }

  function lostAudio() {
    if (!wanted) return;
    closeAudio();
    closeRtc();
    if (state !== "server_lost") setState("reconnecting");
    gotPacket = false;
    forgetGap();
    rampHeld = false;
    if (rampTimer) clearTimeout(rampTimer);
    rampTimer = null;
    ramping = false;
    if (!lostTimer) lostTimer = setTimeout(() => wanted && setState("server_lost"), lostAfterMs);
    const delay = Math.min(backoffMax, backoffBase * 2 ** attempt);
    attempt++;
    retryTimer = setTimeout(() => {
      retryTimer = null;
      openChosen().catch(onOpenFailure);
    }, delay);
  }

  function onOpenFailure(e: unknown) {
    if (!wanted) return;
    if (e instanceof ServerError) {
      // the server refuses (busy, not_allowed, ...): retrying cannot fix it
      player.stop();
      report(e);
      return;
    }
    lostAudio();
  }

  async function openAudio(): Promise<void> {
    const ticket = await client.audioTicket();
    if (!wanted) return;
    const sock = socketFactory(wsUrl(baseUrl as string, "/audio") + "?ticket=" + encodeURIComponent(ticket));
    sock.binaryType = "arraybuffer";
    audio = sock;
    sock.onopen = () => {
      if (audio !== sock) return;
      attempt = 0;
      transport = "websocket";
      armStart();
    };
    sock.onmessage = (ev) => {
      if (audio !== sock || !(ev.data instanceof ArrayBuffer)) return;
      onAudioPacket(ev.data);
    };
    sock.onclose = () => {
      if (audio === sock) lostAudio();
    };
    sock.onerror = () => {};
  }

  const player: WsPlayer = {
    async connect(url, musicianId) {
      baseUrl = url;
      await client.connect(url);
      await client.join(musicianId);
    },
    unlock() {
      keepAwake?.start(report);
      output ??= createOutput(mode);
      output.unlock();
    },
    async start() {
      if (wanted) return;
      if (baseUrl === null) throw new Error("connect() first");
      wanted = true;
      keepAwake?.start(report);
      setState("connecting");
      const out = (output ??= createOutput(mode));
      const ready = out.start(); // creates and resumes the AudioContext before any await
      offStats = out.onStats(onStats);
      try {
        await ready;
      } catch (e) {
        player.stop();
        throw e;
      }
      leaveForcedSafer();
      try {
        await openChosen();
      } catch (e) {
        if (e instanceof ServerError) {
          player.stop();
          throw e;
        }
        lostAudio(); // the network is down: retry with backoff
      }
    },
    stop() {
      wanted = false;
      clearTimers();
      closeAudio();
      closeRtc();
      offStats?.();
      offStats = null;
      output?.stop();
      output = null;
      keepAwake?.stop();
      gotPacket = false;
      fading = false;
      attempt = 0;
      lastStats = null;
      forgetGap();
      lastPacketAt = null;
      // a phone that fell back to /audio stays there: the WebRTC choice is the musician's, not a stop's
      transport = "websocket";
      rampHeld = false;
      if (rampTimer) clearTimeout(rampTimer);
      rampTimer = null;
      ramping = false;
      setState("idle");
    },
    setBuffer(m) {
      if (storage?.getItem(BASIC_SAFER_KEY)) storage.setItem(BASIC_BALANCED_KEY, "1"); // from here on the mode is this phone's choice
      mode = m;
      output?.setMode(m);
      client.request("set_buffer", { mode: m }).catch(report);
    },
    onState(cb) {
      stateCbs.add(cb);
      return () => stateCbs.delete(cb);
    },
    onStats(cb) {
      statsCbs.add(cb);
      if (lastStats) cb(lastStats); // a screen that opens between two ticks shows the last numbers at once
      return () => statsCbs.delete(cb);
    },
    getState: () => state,
    audioState: () => output?.audioState() ?? null,
    audioPath: () => audioPath,
    setAudioPath(p) {
      if (audioPath === p && !webrtcFailed) return;
      audioPath = p;
      webrtcFailed = false; // a fresh choice tries its own path (also the way back from a fallback)
      restartAudio();
    },
    onError(cb) {
      errorCbs.add(cb);
      return () => errorCbs.delete(cb);
    },
  };
  return player;
}
