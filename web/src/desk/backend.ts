// What the desk UI needs from the engine connection. createDeskBackend (below) runs it over the core (live or mock);
// fake.ts implements it in memory for the tests.
// Commands are the DeskApi plus the stage-control commands of CORE-API 5.2 (an engineer has leader rights).

import type { DeskApi, LeaderApi } from "../core/api";
import type { Core } from "../core/types";
import type {
  AlertMsg, CatalogSong, DeviceInfo, EngineerMeters, EngineerState, ErrorCode, Library, LibraryGroup, MessageSeenPush, MidiPorts,
  PhoneStats, Setlist, Song,
} from "../core/protocol";

/** DeskApi and LeaderApi plus the two engineer commands the core does not wrap yet: `song.get {song_id}` and `settings.set {join_host}` */
export interface DeskApiX extends DeskApi, LeaderApi {
  getSong(songId: string): Promise<Song>;
  getSetlist(setlistId: string): Promise<Setlist>;
  setJoinHost(host: string): Promise<void>;
}

export type { EngineerMeters };

/** The lists the engine pushes in `state.catalog`, `devices` and `midi_ports` (CORE-API section 11). */
export interface Catalog {
  /** from the engineer state's `library_groups` (id and name) */
  library: Library;
  songs: CatalogSong[];
  setlists: { id: string; name: string }[];
  devices: DeviceInfo[];
  midiPorts: MidiPorts;
}

export interface DeskSnapshot {
  connected: boolean;
  state: EngineerState;
  phones: PhoneStats[];
  alerts: AlertMsg[];
  catalog: Catalog;
  /** http://<pc>:8842, the plain address phones open (`join.http_url`) */
  joinUrl: string;
  wifiName: string | null;
}

export interface DeskBackend {
  api: DeskApiX;
  getSnapshot(): DeskSnapshot;
  subscribe(cb: () => void): () => void;
  /** the engineer meters, 15 Hz: kept beside the snapshot, so a push re-renders only what reads them */
  getMeters(): EngineerMeters;
  subscribeMeters(cb: () => void): () => void;
  /** the `message_seen` push (CORE-API 11, 2026-11-27 wave 3): a phone has shown a message this desk sent */
  onMessageSeen(cb: (m: MessageSeenPush) => void): () => void;
}

/** A command that the engine refused: the reply's error code and extra fields sit on the error itself. */
export class ApiError extends Error {
  readonly code: ErrorCode;
  readonly token?: string;
  readonly outputs?: number[];
  constructor(code: ErrorCode, message: string, extra: { token?: string; outputs?: number[] } = {}) {
    super(message);
    this.code = code;
    this.token = extra.token;
    this.outputs = extra.outputs;
  }
}

/** what to tell the engineer when the engine's message is only the bare code (or nothing) */
const PLAIN: Record<string, string> = {
  not_found: "That was not found. If you pressed Play, load a setlist on the Playback page first.",
  bad_message: "The engine did not accept that change.",
  not_allowed: "That is not allowed from this screen.",
  stage_locked: "The stage is locked. Unlock it on the Safety page first.",
  unknown_source: "The engine does not know that sound.",
  out_of_range: "That number is outside what the engine or the audio device has.",
  busy: "That is busy right now. Try again in a moment.",
  not_playing: "Nothing is playing.",
  device_error: "The audio device could not play. Check the device on the Inputs page.",
  needs_review: "Pick a role for every stem before saving.",
  needs_confirm: "This needs your confirm first.",
};
const plainMessage = (code: string, message: string) =>
  message.trim() === "" || message === code || /^[a-z]+(_[a-z]+)*$/.test(message) ? PLAIN[code] ?? "The engine refused that (" + code + ")." : message;

export function errorInfo(e: unknown): { code: string; message: string; token?: string; outputs?: number[] } {
  const x = e as { code?: unknown; message?: unknown; token?: unknown; outputs?: unknown };
  const code = typeof x?.code === "string" ? x.code : "error";
  return {
    code,
    message: typeof x?.message === "string" ? plainMessage(code, x.message) : String(e),
    token: typeof x?.token === "string" ? x.token : undefined,
    outputs: Array.isArray(x?.outputs) ? (x.outputs as number[]) : undefined,
  };
}

export type { LibraryGroup };

const MAX_ALERTS = 50;
const STATE_WAIT_MS = 5000;

const emptyMeters = (): EngineerMeters => ({ inputs: {}, groups: {}, mixes: {}, limiter_gr: {} });

/** the engineer state with the stem group list the engine sends beside `group_levels` (CORE-API section 11) */
type EngineerStateG = EngineerState & { library_groups?: LibraryGroup[] };

/** the snapshot's catalog from an engineer state; throws when the engine's state lacks what the desk lists */
function catalogOf(s: EngineerStateG): Catalog {
  if (!s.library_groups) throw new Error("The engine's state has no library_groups.");
  return {
    library: { schema: 1, groups: s.library_groups },
    songs: s.catalog.songs,
    setlists: s.catalog.setlists,
    devices: s.devices,
    midiPorts: s.midi_ports,
  };
}

/**
 * The desk over a Core: opens /ws, waits for the engineer's first `state`, then keeps one snapshot that every
 * state, stats, alert and connection change replaces; the meters live beside it and notify their own subscribers.
 * Rejects when the engine does not answer as the engineer (a page not opened from the PC itself, CORE-API section 2).
 */
export async function createDeskBackend(core: Core, baseUrl = ""): Promise<DeskBackend> {
  await core.open(baseUrl);
  const subs = new Set<() => void>();
  const meterSubs = new Set<() => void>();
  let meters = emptyMeters();
  let phones: PhoneStats[] = [];
  let alerts: AlertMsg[] = [];
  let snap: DeskSnapshot | null = null;
  const rebuild = () => {
    const s = core.getState();
    if (!s || !s.mixes) return;
    const state = s as EngineerStateG;
    snap = {
      connected: core.getConnection() === "open", state, phones, alerts, catalog: catalogOf(state),
      joinUrl: state.join.http_url, wifiName: state.join.wifi_name,
    };
    for (const f of subs) f();
  };
  core.onState(rebuild);
  core.onConnection(rebuild);
  core.onPhoneStats((p) => { phones = p; rebuild(); });
  core.onAlert((a) => { alerts = [...alerts, a].slice(-MAX_ALERTS); rebuild(); });
  core.onMeters((m) => {
    if (!("inputs" in m)) return;
    meters = m;
    for (const f of meterSubs) f();
  });
  rebuild();
  if (!snap) {
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        off();
        reject(new Error("The engine did not send the engineer's state. Open the desk page on the PC that runs Wedgeless."));
      }, STATE_WAIT_MS);
      const off = core.onState(() => { if (snap) { clearTimeout(timer); off(); resolve(); } });
    });
  }
  const extra = core.desk as Partial<Pick<DeskApiX, "getSong" | "setJoinHost">>;
  const missing = (name: string) => () => Promise.reject(new Error("The core has no " + name + " command yet."));
  return {
    api: {
      ...core.desk,
      ...core.leader,
      getSong: extra.getSong ?? missing("getSong"),
      setJoinHost: extra.setJoinHost ?? missing("setJoinHost"),
    },
    getSnapshot: () => snap as DeskSnapshot,
    subscribe: (cb) => { subs.add(cb); return () => subs.delete(cb); },
    getMeters: () => meters,
    subscribeMeters: (cb) => { meterSubs.add(cb); return () => meterSubs.delete(cb); },
    onMessageSeen: (cb) => core.onMessageSeen(cb),
  };
}
