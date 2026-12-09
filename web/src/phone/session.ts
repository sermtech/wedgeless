// What the phone UI needs from the app layer. Player, MixApi and LeaderApi are the frozen core/api.ts interfaces;
// the rest (state the server pushes, meters, the leader PIN) has no frozen interface yet, so it is listed here.
// A real implementation (lane B4) or the fake in fake.ts provides it.

import type { LeaderApi, MixApi, Player, PlayerStats, PlayerState } from "../core/api";
import type { Core, CoreState } from "../core/types";
import type { AudioTransport, CatalogArrangement, CatalogSection, MessageSeenPush, MusicianInfo, MusicianRole, PadSound, PadState, PhoneMessage, SetlistState, Transport } from "../core/protocol";

export interface SourceInfo { id: string; name: string; role: string; stereo: boolean }
export interface SongInfo {
  id: string; title: string; artist: string; key?: string | null; bpm?: number; length_samples?: number;
  sections: CatalogSection[];
  /** the song's arrangements, each block with its length (CORE-API 11, 2026-11-30 player phase 5) */
  arrangements?: CatalogArrangement[];
}
export interface GroupInfo { id: string; name: string; db: number | null }

export interface PhoneView {
  /** true when the numbers come from a fake or sample source: the UI labels them */
  sample: boolean;
  baseUrl: string;
  /** the musician this phone holds from its stored token (set before join after a reload), else null */
  ownId: string | null;
  /** the setlists a leader can load */
  setlists: { id: string; name: string }[];
  serverName: string;
  musicians: MusicianInfo[];
  musician: { id: string; name: string; role: MusicianRole } | null;
  /** the leader PIN was accepted: leader controls show */
  isLeader: boolean;
  /** channel names and roles for the sources in the mix (the engineer's patch names) */
  sources: SourceInfo[];
  /** stem groups with their house level */
  groups: GroupInfo[];
  /** each library group's house mute (tracks.set_group_mute, CORE-API 11, 2026-11-30) */
  group_mutes: Record<string, boolean>;
  transport: Transport;
  setlist: SetlistState;
  songs: Record<string, SongInfo>;
  /** the pad sounds in the library and the pad's own state: the leader's phone gets them, a musician's does not
   * (CORE-API 11, 2026-11-30 player phase 4) */
  pads?: PadSound[];
  pad?: PadState;
  ears_faded: boolean;
  /** the engineer freed this phone's name (the /ws socket closed with 4001): pick a name again */
  released: boolean;
  stage_locked: boolean;
  /** a fade-in is running (packet flag bit1) */
  fading_in: boolean;
  device: { ok: boolean; reason: string | null };
}

/** CORE-API section 3: the phone's own meters at 10 Hz */
export interface PhoneMeters { sources: Record<string, number>; mix: [number, number] }

/** the phone's player: unlock() runs inside the tap, audioState() says what the browser's audio is doing */
export interface PhonePlayer extends Player {
  /** must be the first call inside the Start listening tap (before any await): iOS creates the AudioContext there */
  unlock(): void;
  /** "running (playback)" once the sound runs; null before that, or from a source that cannot say (the mock core) */
  audioState?(): string | null;
  /** the audio path this phone uses, and the way to switch it (CORE-API 11, 2026-11-28); a fake session has neither */
  audioPath?(): AudioTransport;
  setAudioPath?(p: AudioTransport): void;
}

export interface PhoneSession {
  player: PhonePlayer;
  mix: MixApi;
  leader: LeaderApi;
  getView(): PhoneView;
  onView(cb: (v: PhoneView) => void): () => void;
  onMeters(cb: (m: PhoneMeters) => void): () => void;
  /** typed address or QR text; rejects with a named reason ("not on this Wi-Fi") */
  setServer(address: string): Promise<void>;
  /** asks the server for the musicians list again (the Join screen while the list is empty) */
  refreshMusicians(): Promise<void>;
  /** the band password remembered on this phone; null until it was typed once */
  getBandPassword(): string | null;
  setBandPassword(password: string): void;
  /** takes the seat (hello + join), then Player.connect; rejects with code password_wrong when the band password is not right */
  join(musicianId: string): Promise<void>;
  /** gives the seat back at once (`leave`, CORE-API 5.1); the remembered token stays, so joining again needs no password */
  leave(): Promise<void>;
  /** pin {role: "leader"}; rejects with code pin_wrong or pin_locked */
  enterLeaderPin(pin: string): Promise<void>;
  /** back to the engineer's mix (S37) */
  engineersMix(): Promise<void>;
  /** message.seen: this phone has shown the message, so the socket that sent it hears back (a leader sends one
   * with `leader.sendMessage`, CORE-API 11, 2026-11-27 wave 3) */
  messageSeen(messageId: string): Promise<void>;
  /** the `message` push: a message to show over the top of the screen for 5 s */
  onMessage(cb: (m: PhoneMessage) => void): () => void;
  /** the `message_seen` push: a phone has shown the message this one (the leader's) sent */
  onMessageSeen(cb: (m: MessageSeenPush) => void): () => void;
}

export const errorCode = (e: unknown): string | null =>
  typeof e === "object" && e !== null && typeof (e as { code?: unknown }).code === "string" ? (e as { code: string }).code : null;

/** where a call was made, so a code that means different things gets the right words */
export type NoteContext = "me" | "play" | "join";

export const errorText = (e: unknown, ctx?: NoteContext): string => {
  const code = errorCode(e);
  if (code === "stage_locked") return "The engineer has locked stage control.";
  if (code === "not_playing") return "Nothing is playing yet.";
  if (code === "busy") return ctx === "join" ? "Someone else is listening as this name. Ask the engineer to free it, or pick another name." : "Already playing.";
  if (code === "not_found") {
    if (ctx === "me") return "Mark your own sound first: open a channel and turn on This is me.";
    if (ctx === "play") return "Nothing to play yet. Load a setlist first.";
    return "That is not available right now.";
  }
  if (code === "out_of_range") return "That is outside what the mixer allows.";
  if (code === "device_error") return "The audio on the PC is not working. Tell the engineer.";
  if (code === "pin_wrong") return "That PIN is not right.";
  if (code === "pin_locked") return "Too many wrong tries from this phone. Wait a few minutes, or ask the engineer.";
  if (code === "pin_not_set") return "No leader PIN is set yet. Ask the engineer to set one on the desk.";
  if (code === "password_wrong") return "That band password is not right. Ask the engineer for it.";
  if (e instanceof Error && e.name === "ConnectionLostError") return "Not connected to the server. Wait a moment and try again.";
  if (e instanceof Error && e.name === "RequestTimeoutError") return "The server did not answer. Try again.";
  return e instanceof Error ? e.message : "Something went wrong.";
};

export type { PlayerState, PlayerStats };

const STOPPED: Transport = {
  state: "stopped", song_id: null, setlist_id: null, index: null, item_id: null, position: 0, section_id: null, bar: null,
  beat: null, queue: [], repeat: null, pending: null, by: null,
};
const NO_SETLIST: SetlistState = { id: null, index: null, items: [] };
/** a silent meter bar (the push sends null for silence) */
const SILENT_DB = -120;

const titleCase = (s: string) => s.slice(0, 1).toUpperCase() + s.slice(1);

/** the name a source gets when the state carries none: made from the source id */
function sourceInfo(id: string): SourceInfo {
  if (id.startsWith("in:")) return { id, name: "Input " + id.slice(3), role: "other", stereo: false };
  if (id.startsWith("grp:")) return { id, name: titleCase(id.slice(4)), role: "tracks", stereo: true };
  if (id.startsWith("fx:")) return { id, name: titleCase(id.slice(3)), role: "other", stereo: true };
  return { id, name: titleCase(id), role: id === "click" || id === "guide" ? "tracks" : "other", stereo: false };
}

/** the sources of the mix in one fixed order (the state's list, then any other mix key sorted), named by the engineer when the state says so */
function sourceList(st: CoreState | null, keys: string[]): SourceInfo[] {
  const named = (st as { sources?: { source: string; name: string; role: string }[] } | null)?.sources ?? [];
  const out: SourceInfo[] = [];
  for (const n of named) {
    if (!keys.includes(n.source)) continue;
    const base = sourceInfo(n.source);
    out.push({ ...base, name: n.name, role: n.source === "click" || n.source === "guide" ? "click" : n.source.startsWith("fx:") ? "fx" : base.role === "tracks" ? "tracks" : n.role });
  }
  const have = new Set(out.map((x) => x.id));
  for (const id of keys.filter((k) => !have.has(k)).sort()) out.push(sourceInfo(id));
  return out;
}

export interface LivePhoneOptions {
  /** the server the page was loaded from by default */
  baseUrl?: string;
  /** opens another server's page (typed address or QR); default: location.assign */
  navigate?: (url: string) => void;
}

/** "192.168.1.20:8843" or "https://pc:8843/" to "https://192.168.1.20:8843"; throws when it is not an address */
export function parseServerAddress(text: string): string {
  const t = text.trim();
  if (!/^(https?:\/\/)?[\w.-]+(:\d+)?\/?$/.test(t)) throw new Error("That does not look like an address.");
  return (/^https?:\/\//.test(t) ? t : "https://" + t).replace(/\/+$/, "");
}

/**
 * The phone session over a Core (CORE-API sections 3 and 10): hello on creation, join + Player.connect on join(),
 * the view from the state push, meters from the meters push.
 */
export function createPhoneSession(core: Core, opts: LivePhoneOptions = {}): PhoneSession {
  let baseUrl = opts.baseUrl ?? globalThis.location.origin;
  const navigate = opts.navigate ?? ((url: string) => globalThis.location.assign(url));
  const viewCbs = new Set<(v: PhoneView) => void>();
  const meterCbs = new Set<(m: PhoneMeters) => void>();

  function buildView(): PhoneView {
    const st: CoreState | null = core.getState();
    const mix = st?.mix;
    const role = core.getRole();
    const songs: Record<string, SongInfo> = {};
    for (const s of st?.catalog?.songs ?? []) {
      songs[s.id] = { id: s.id, title: s.title, artist: s.artist, key: s.key, bpm: s.bpm, length_samples: s.length_samples, sections: s.sections, arrangements: s.arrangements };
    }
    const sources = sourceList(st, Object.keys(mix?.sends ?? {}));
    const levels = st?.group_levels ?? {};
    const groupIds = sources.filter((x) => x.id.startsWith("grp:")).map((x) => x.id.slice(4));
    for (const id of Object.keys(levels)) if (!groupIds.includes(id)) groupIds.push(id);
    return {
      sample: core.mock,
      baseUrl,
      ownId: core.getWelcome()?.musician_id ?? null,
      setlists: st?.catalog?.setlists ?? [],
      serverName: "Wedgeless on " + new URL(baseUrl).hostname,
      musicians: core.getWelcome()?.musicians ?? [],
      musician: st?.musician ?? null,
      isLeader: role === "leader" || role === "engineer",
      sources,
      // a group whose house level was never set is at 0 dB
      groups: groupIds.map((id) => ({ id, name: sources.find((x) => x.id === "grp:" + id)?.name ?? titleCase(id), db: id in levels ? levels[id] : 0 })),
      group_mutes: st?.group_mutes ?? {},
      transport: st?.transport ?? STOPPED,
      setlist: st?.setlist ?? NO_SETLIST,
      songs,
      pads: st?.pads,
      pad: st?.pad,
      ears_faded: st?.ears_faded ?? false,
      released: core.getConnection() === "released",
      stage_locked: st?.stage_locked ?? false,
      fading_in: false,
      device: st?.device ?? { ok: true, reason: null },
    };
  }
  let view = buildView();
  const emit = () => {
    view = buildView();
    for (const cb of viewCbs) cb(view);
  };
  core.onState(emit);
  core.onConnection((status) => {
    // the engineer freed this phone's name: the sound stops and the Join screen takes over
    if (status === "released") core.player.stop();
    emit();
  });
  core.onMeters((m) => {
    if (!("sources" in m)) return;
    const down = (x: number | null) => x ?? SILENT_DB;
    const out: PhoneMeters = {
      sources: Object.fromEntries(Object.entries(m.sources).map(([k, x]) => [k, down(x)])),
      mix: [down(m.mix[0]), down(m.mix[1])],
    };
    for (const cb of meterCbs) cb(out);
  });
  core.open(baseUrl).then(emit, (e: unknown) => console.error(e)); // the welcome carries the names the Join screen lists

  return {
    player: core.player,
    mix: core.mix,
    leader: core.leader,
    getView: () => view,
    onView: (cb) => { viewCbs.add(cb); return () => viewCbs.delete(cb); },
    onMeters: (cb) => { meterCbs.add(cb); return () => meterCbs.delete(cb); },
    messageSeen: (messageId) => core.messageSeen(messageId),
    onMessage: (cb) => core.onMessage(cb),
    onMessageSeen: (cb) => core.onMessageSeen(cb),
    async setServer(address) {
      const url = parseServerAddress(address);
      if (url === baseUrl) return;
      navigate(url); // the page must come from the server it talks to (same origin, its certificate)
    },
    async refreshMusicians() {
      await core.refreshWelcome();
      emit();
    },
    getBandPassword: () => core.getBandPassword(),
    setBandPassword: (password) => core.setBandPassword(password),
    async join(musicianId) {
      await core.player.connect(baseUrl, musicianId);
      emit();
    },
    leave: () => core.leave(),
    async enterLeaderPin(pin) {
      await core.pin("leader", pin);
      emit();
    },
    engineersMix: () => core.mix.resetMix(),
  };
}
