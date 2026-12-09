// Small fake of the phone session, for dev (?mock=1) and tests. All numbers are sample data (view.sample = true).

import type { LeaderApi, MixApi, PadChange, Player, PlayerState, PlayerStats } from "../core/api";
import type { CatalogArrangement, MessageSeenPush, Mix, PendingAction, PhoneMessage, QueueEntry, Section, Transport, Waveform } from "../core/protocol";
import { blockSpans, placeBlocks, sectionSpans } from "../core/waveform";
import type { PhoneMeters, PhoneSession, PhoneView, SourceInfo } from "./session";

const BAR = 160_000; // 4 beats at 72 bpm, 48 kHz

/** the pad's twelve keys, as the desk names them (CORE-API 11, 2026-11-30 player phase 4) */
const PAD_KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];

/** sections laid back to back on the bar grid from bar 1: [id, kind, label, bars] */
function lay(rows: [string, Section["kind"], string, number][]): Section[] {
  let bar = 1;
  return rows.map(([id, kind, label, bars]) => {
    const start_sample = 48000 + (bar - 1) * BAR;
    bar += bars;
    return { id, kind, label, start_sample, end_sample: 48000 + (bar - 1) * BAR };
  });
}

/** the first song of the sample setlist: 5:04 and 14 sections, where the phone's player screens are designed */
const SONG1: Section[] = lay([
    ["intro", "intro", "Intro", 5], ["verse-1", "verse", "Verse 1", 6], ["pre-chorus-1", "pre_chorus", "Pre-chorus", 4],
    ["chorus-1", "chorus", "Chorus 1", 6], ["verse-2", "verse", "Verse 2", 8], ["pre-chorus-2", "pre_chorus", "Pre-chorus", 4],
    ["chorus-2", "chorus", "Chorus 2", 8], ["interlude", "interlude", "Interlude", 4], ["bridge-1", "bridge", "Bridge", 6],
    ["bridge-2", "bridge", "Bridge 2", 6], ["chorus-3", "chorus", "Chorus 3", 8], ["tag", "tag", "Tag", 4],
    ["outro", "outro", "Outro", 5], ["prayer", "custom", "Prayer", 15],
  ]); // the last second and a half is the outro tail: no section there

/** how long a section of the sample song is */
function spanLength(sections: Section[], id: string): number {
  const s = sections.find((x) => x.id === id);
  return s ? (s.end_sample ?? 0) - (s.start_sample ?? 0) : 0;
}

/** the sample length of a fake song: the end of its last section, or the length it is known by */
const songLength = (sections: { end_sample?: number }[]): number =>
  sections.length ? sections[sections.length - 1].end_sample ?? 0 : 0;
/** the songs whose last section ends before the end of them: 5:04 with an outro tail, and one with no sections */
const LENGTHS: Record<string, number> = { gg: 14_592_000, qh: 12_096_000 };

/** the waveform the engine sends: 1000 peaks 0..255 with a real-looking envelope, a shape per song */
function fakeWaveform(id: string, length: number): Waveform {
  let seed = 3;
  for (const ch of id) seed = (seed * 31 + ch.charCodeAt(0)) % 9973;
  const next = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
  return {
    length_samples: length, bins: 1000,
    peaks: Array.from({ length: 1000 }, (_, i) => {
      const swell = 0.55 + 0.45 * Math.abs(Math.sin(i / 130)); // the song's own shape
      return Math.round(Math.max(4, Math.min(255, 238 * swell * (0.7 + 0.4 * next()))));
    }),
  };
}

const SOURCES: SourceInfo[] = [
  { id: "in:1", name: "Kick", role: "drums", stereo: false },
  { id: "in:2", name: "Snare", role: "drums", stereo: false },
  { id: "in:6", name: "Bass DI", role: "bass", stereo: false },
  { id: "in:7", name: "Electric Gtr", role: "guitar", stereo: false },
  { id: "in:9", name: "Keys", role: "keys", stereo: true },
  { id: "grp:tracks", name: "Tracks", role: "tracks", stereo: true },
  { id: "click", name: "Click", role: "tracks", stereo: false },
  { id: "in:12", name: "Lead Vox", role: "vocals", stereo: false },
  { id: "in:13", name: "BGV 1", role: "vocals", stereo: false },
];

export interface FakeOptions { /** every start waits this long for its audio (CORE-API 11, 2026-11-30 a start waits for its audio) */ waitMs?: number; /** the first setlist row plays this arrangement of its song (CORE-API 11, 2026-11-30 player phase 5) */ arrangement?: string; /** the Me sources of the mix (default: Lead Vox) */ me?: string[]; /** the first stats of the player */ stats?: Partial<PlayerStats>; /** this phone holds the seat already (a reload with the stored token) */ ownSeat?: boolean; role?: "musician" | "leader"; stageLocked?: boolean; pin?: string; seatTaken?: boolean; /** the password the server wants */ bandPassword?: string; /** already remembered on this phone */ storedPassword?: string }
export interface FakeSession extends PhoneSession {
  /** every API call as "name(args as JSON)" */
  calls: string[];
  setPlayerState(s: PlayerState): void;
  setStats(s: Partial<PlayerStats>): void;
  patchView(p: Partial<PhoneView>): void;
  pushMeters(m: PhoneMeters): void;
  /** a `message` push, as the engine sends it to a phone */
  pushMessage(m: PhoneMessage): void;
  /** a `message_seen` push, as the engine sends it to the socket that sent the message */
  pushMessageSeen(m: { message_id: string; musician_id: string }): void;
  mixNow(): Mix;
}

const stopped: Transport = {
  state: "stopped", song_id: null, setlist_id: "sun", index: 0, item_id: "i1", position: 0, section_id: null, bar: null,
  beat: null, queue: [], repeat: null, pending: null, by: null,
};

/** the song the sample pages show, and the five beside it in the setlist */
const SONGS: Record<string, Section[]> = {
  gg: SONG1,
  ml: lay([["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8], ["bridge", "bridge", "Bridge", 4]]),
  sr: lay([["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 4], ["chorus-1", "chorus", "Chorus", 4], ["tag", "tag", "Tag", 2]]),
  qh: [], // no sections and no key: an older import whose tempo is only a guess
  amd: lay([["intro", "intro", "Intro", 2], ["verse-1", "verse", "Verse 1", 6], ["chorus-1", "chorus", "Chorus", 6], ["outro", "outro", "Outro", 4]]),
  oh: lay([["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8], ["outro", "outro", "Outro", 4]]),
};
/** the sample song's two arrangements (CORE-API 11, 2026-11-30 player phase 5): a short Sunday order and everything */
const ARRANGEMENTS: Record<string, CatalogArrangement[]> = {
  gg: [
    { id: "short", name: "Sunday short", blocks: ["intro", "verse-1", "chorus-1"].map((sid, i) => ({
      id: ["b-intro", "b-verse", "b-chorus"][i]!, section_id: sid, length_samples: spanLength(SONG1, sid),
    })) },
    { id: "full", name: "The whole song", blocks: SONG1.map((s, i) => ({ id: "b-" + (i + 1), section_id: s.id, length_samples: spanLength(SONG1, s.id) })) },
  ],
};
const SONG_INFO: Record<string, { title: string; key: string | null; bpm: number | null }> = {
  gg: { title: "Gentle Hill", key: "G", bpm: 72 },
  ml: { title: "Morning Light", key: "D", bpm: 78 },
  sr: { title: "Steady River", key: "A", bpm: 84 },
  qh: { title: "Quiet Harbor", key: null, bpm: 76 },
  amd: { title: "All My Days", key: "Bb", bpm: 68 },
  oh: { title: "Open Hands", key: "E", bpm: 96 },
};

export function createFakeSession(opts: FakeOptions = {}): FakeSession {
  const calls: string[] = [];
  const rec = (n: string, ...a: unknown[]) => { calls.push(n + "(" + a.map((x) => JSON.stringify(x)).join(",") + ")"); };
  let bandPassword: string | null = opts.storedPassword ?? null;
  const sends: Mix["sends"] = {};
  SOURCES.forEach((s, i) => { sends[s.id] = { db: -12 + (i % 4) * 3, mute: false, pan: 0 }; });
  let mix: Mix = { sends, me: opts.me ?? ["in:12"], master_db: -20, tone: "natural", ceiling_db: -6, buffer: "balanced" };
  let view: PhoneView = {
    sample: true, ownId: opts.ownSeat ? "ana" : null, setlists: [{ id: "sun", name: "Sunday" }], baseUrl: "https://192.168.1.20:8843", serverName: "Wedgeless on Stage PC",
    musicians: [
      { id: "ana", name: "Ana", role: "leader", joined: !!opts.seatTaken },
      { id: "ben", name: "Ben", role: "musician", joined: false },
    ],
    musician: { id: "ana", name: "Ana", role: opts.role ?? "musician" },
    isLeader: false,
    sources: SOURCES,
    groups: [{ id: "tracks", name: "Tracks", db: 0 }, { id: "pads", name: "Pads", db: -3 }],
    transport: { ...stopped, song_id: "gg", index: 0 },
    // six songs, the transitions mixed (SONG-PACKAGE 5)
    setlist: { id: "sun", index: 0, items: [
      { id: "i1", song_id: "gg", count_in_bars: 1, start_section: null, transition: "stop", arrangement_id: opts.arrangement, notes: "" },
      { id: "i2", song_id: "ml", count_in_bars: 1, start_section: null, transition: "auto_next", notes: "segue from the pad" },
      { id: "i3", song_id: "sr", count_in_bars: 0, start_section: "intro", transition: "stop", notes: "" },
      { id: "i4", song_id: "qh", count_in_bars: 1, start_section: null, transition: "auto_next", notes: "the tempo is a guess" },
      { id: "i5", song_id: "amd", count_in_bars: 2, start_section: null, transition: "stop", notes: "" },
      { id: "i6", song_id: "oh", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
    ] },
    songs: Object.fromEntries(Object.keys(SONGS).map((id) => [id, {
      id, title: SONG_INFO[id]!.title, artist: "Sample", key: SONG_INFO[id]!.key, bpm: SONG_INFO[id]!.bpm ?? undefined, sections: SONGS[id]!,
      arrangements: ARRANGEMENTS[id],
    }])),
    group_mutes: { tracks: false, pads: false },
    // the pad's sounds and its state (CORE-API 11, 2026-11-30 player phase 4): follows the song, silent at the start
    pads: [{ id: "strings", keys: PAD_KEYS }, { id: "warm", keys: PAD_KEYS.slice(0, 7) }],
    pad: { on: false, pad_id: "strings", key: "follow", db: -12, fade_ms: 5000, now_key: "G", problem: null },
    ears_faded: false, released: false, stage_locked: !!opts.stageLocked, fading_in: false, device: { ok: true, reason: null },
  };
  const viewCbs = new Set<(v: PhoneView) => void>();
  const mixCbs = new Set<(m: Mix) => void>();
  const meterCbs = new Set<(m: PhoneMeters) => void>();
  const messageCbs = new Set<(m: PhoneMessage) => void>();
  const seenCbs = new Set<(m: MessageSeenPush) => void>();
  const stateCbs = new Set<(s: PlayerState) => void>();
  const statsCbs = new Set<(s: PlayerStats) => void>();
  /** the messages this phone sent, as the server keeps them for message.seen */
  const sentMessages: string[] = [];
  const throwNotJoined = (): never => { throw Object.assign(new Error("Join a musician entry first."), { code: "not_allowed" }); };
  let pstate: PlayerState = "idle";
  let stats: PlayerStats = { buffer_ms: 40, target_ms: 40, underruns: 0, late: 0, lost: 0, played: 0, rtt_ms: 8, latency_ms: 24, output_latency_ms: 12, ...opts.stats };
  const emitView = () => viewCbs.forEach((f) => f(view));
  const emitMix = () => mixCbs.forEach((f) => f(mix));
  const setState = (s: PlayerState) => { pstate = s; stateCbs.forEach((f) => f(s)); };
  const locked = () => (view.stage_locked
    ? Promise.reject(Object.assign(new Error("The engineer has locked stage control."), { code: "stage_locked" }))
    : null);
  const lead = <T extends unknown[]>(n: string, f: (...a: T) => void) => (...a: T): Promise<void> => {
    rec("leader." + n, ...a);
    const l = locked();
    if (l) return l;
    try {
      f(...a);
    } catch (e) {
      return Promise.reject(e);
    }
    return Promise.resolve();
  };

  const player: Player & { unlock(): void; audioState(): string | null } = {
    unlock: () => { rec("player.unlock"); },
    audioState: () => (pstate === "idle" ? null : "running (playback)"),
    connect: async (b, id) => { rec("player.connect", b, id); setState("connecting"); },
    start: async () => { rec("player.start"); setState("playing"); },
    stop: () => { rec("player.stop"); setState("idle"); },
    setBuffer: (m) => { rec("player.setBuffer", m); mix = { ...mix, buffer: m }; emitMix(); },
    onState: (cb) => { stateCbs.add(cb); cb(pstate); return () => { stateCbs.delete(cb); }; },
    onStats: (cb) => { statsCbs.add(cb); cb(stats); return () => { statsCbs.delete(cb); }; },
  };
  const setSendLocal = (source: string, p: Partial<Mix["sends"][string]>) => {
    mix = { ...mix, sends: { ...mix.sends, [source]: { ...mix.sends[source], ...p } } }; emitMix();
  };
  const mixApi: MixApi = {
    getMix: () => mix,
    setSend: async (s, db) => { rec("mix.setSend", s, db); setSendLocal(s, { db }); return db; },
    setMute: async (s, on) => { rec("mix.setMute", s, on); setSendLocal(s, { mute: on }); },
    setMe: async (s) => { rec("mix.setMe", s); mix = { ...mix, me: s }; emitMix(); },
    setPan: async (s, pos) => { rec("mix.setPan", s, pos); setSendLocal(s, { pan: pos }); return pos; },
    setMaster: async (db) => { rec("mix.setMaster", db); mix = { ...mix, master_db: db }; emitMix(); return db; },
    moreMe: async (step) => { rec("mix.moreMe", step); },
    setTone: async (t) => { rec("mix.setTone", t); mix = { ...mix, tone: t }; emitMix(); },
    resetMix: async () => { rec("mix.resetMix"); },
    onMix: (cb) => { mixCbs.add(cb); return () => { mixCbs.delete(cb); }; },
  };
  const spansOf = (id: string) => sectionSpans(view.songs[id]?.sections ?? []);
  const lengthOf = (id: string): number => LENGTHS[id] ?? songLength(spansOf(id));
  /** the arrangement the item plays, laid out in song time (CORE-API 11, 2026-11-30 player phase 5) */
  const laidArrOf = (t: Transport) => {
    const it = view.setlist.items[t.index ?? view.setlist.index ?? -1];
    const arr = it?.arrangement_id ? (view.songs[it.song_id]?.arrangements ?? []).find((a) => a.id === it.arrangement_id) : undefined;
    if (!it || !arr) return null;
    const spans = blockSpans({ sections: spansOf(it.song_id) }, arr.blocks);
    return spans.length > 0 ? { spans, ...placeBlocks(spans.map((sp) => ({ id: sp.id, section_id: sp.section_id, length_samples: sp.length_samples }))) } : null;
  };
  /** a transport push carries the block that plays and the position in arrangement time (player phase 5) */
  const setT = (p: Partial<Transport>) => {
    const next = { ...view.transport, ...p };
    const laid = laidArrOf(next);
    if (laid) {
      let i = -1;
      laid.spans.forEach((sp, k) => { if (next.position >= sp.start_sample) i = k; });
      const span = i >= 0 ? laid.spans[i]! : null;
      const place = laid.blocks[Math.max(0, i)]!;
      next.block = span ? { id: span.id, index: i, count: laid.spans.length } : null;
      next.arr_length = laid.length_samples;
      next.arr_position = Math.round(span ? place.start * laid.length_samples + Math.min(Math.max(next.position - span.start_sample, 0), span.length_samples) : 0);
    }
    view = { ...view, transport: next };
    emitView();
  };
  // ---- the queue beside the transport (CORE-API 11, 2026-11-30 player phase 2) ----
  let queueId = 0;
  const groupMutes: Record<string, boolean> = { tracks: false, pads: false };
  type NewEntry =
    | { type: "jump"; section_id: string; at_sample: number }
    | { type: "stop"; at_sample: number }
    | { type: "next_item"; index: number; item_id: string; song_id: string }
    | { type: "go_next"; item_id: string; song_id: string }
    | { type: "fade_out"; ms_left: number };
  /** at most one jump or stop (the last press replaces the other), one next_item and one fade_out */
  const enqueue = (e: NewEntry): void => {
    const drop = e.type === "jump" || e.type === "stop" ? ["jump", "stop"] : [e.type];
    const entry = { ...e, id: ++queueId, by: "You (leader)", bars_left: e.type === "fade_out" ? null : 1 } as QueueEntry;
    setT({ queue: [...view.transport.queue.filter((q) => !drop.includes(q.type)), entry], pending: pendingOf(entry), by: "You (leader)" });
  };
  /** the old `pending` mirrors the first queue entry (it stays in the push for one release) */
  const pendingOf = (q: QueueEntry): PendingAction =>
    q.type === "jump" ? { type: "jump", section_id: q.section_id, at_sample: q.at_sample, by: q.by }
      : q.type === "stop" ? { type: "stop", at_sample: q.at_sample, by: q.by }
      : q.type === "next_item" ? { type: "next_item", index: q.index, item_id: q.item_id, song_id: q.song_id, by: q.by }
      : q.type === "go_next" ? { type: "go_next", item_id: q.item_id, song_id: q.song_id, by: q.by }
      : { type: "fade_out", by: q.by, ms_left: q.ms_left };

  /** the go_next waits for this bar line and crossfades over this many ms (CORE-API 11, 2026-11-30 player phase 3) */
  let goAt = 0;
  let goMs = 3000;
  const barLine = (pos: number) => 48000 + (Math.floor((pos - 48000) / BAR) + 1) * BAR;
  /** the incoming item becomes the playing one, from its start, without a count-in (player phase 3) */
  const startCross = (i: number, kind: "crossfade" | "overlap", ms: number): void => {
    const it = view.setlist.items[i];
    if (!it) return;
    const transition = { kind, from_song_id: view.transport.song_id ?? "", ms_left: ms };
    view = { ...view, transport: { ...view.transport, index: i, item_id: it.id ?? null, song_id: it.song_id, position: 48000,
      section_id: view.songs[it.song_id]?.sections[0]?.id ?? null, bar: 1, beat: 1, transition,
      queue: view.transport.queue.filter((q) => q.type !== "go_next" && q.type !== "next_item") } };
    emitView();
  };
  let waitLeft = 0;
  // the phone's sample clock: four transport pushes a second while the song plays, so a page never says "No news"
  const clock = setInterval(() => {
    const tr = view.transport;
    if (tr.waiting) { waitLeft -= 250; setT({ waiting: waitLeft > 0 }); return; } // the same position, pushed again
    if (tr.state !== "playing" && tr.state !== "looping" && tr.state !== "vamping") return;
    if (tr.queue.some((q) => q.type === "fade_out")) return;
    const pos = tr.position + 12000; // 250 ms
    const go = tr.queue.find((q) => q.type === "go_next");
    if (go && go.type === "go_next" && pos >= goAt) {
      startCross(view.setlist.items.findIndex((it) => it.id === go.item_id), "crossfade", goMs);
      return;
    }
    const i = tr.index ?? -1;
    const it = view.setlist.items[i];
    const endAt = lengthOf(tr.song_id ?? "");
    if (!tr.transition && it && (it.transition === "crossfade" || it.transition === "overlap") && view.setlist.items[i + 1]) {
      const ms = it.transition_ms ?? 5000;
      const startAt = Math.max(48000, 48000 + Math.floor((endAt - ms * 48 - 48000) / BAR) * BAR);
      if (pos >= startAt) {
        startCross(i + 1, it.transition, ms);
        return;
      }
    }
    if (endAt > 0 && pos >= endAt) {
      const next = view.setlist.items[i + 1];
      if (it?.transition === "click_on") { setT({ state: "click", position: endAt, queue: [], transition: null }); return; }
      if (it?.transition === "auto_next" && next) {
        setT({ index: i + 1, item_id: next.id ?? null, song_id: next.song_id, position: 48000, transition: null, queue: [] });
        return;
      }
      setT({ state: "stopped", position: endAt, queue: [], transition: null });
      return;
    }
    const sec = spansOf(tr.song_id ?? "").find((x) => pos >= x.start_sample && pos < x.end_sample) ?? null;
    setT({
      ...(tr.transition ? { transition: tr.transition.ms_left > 250 ? { ...tr.transition, ms_left: tr.transition.ms_left - 250 } : null } : {}),
      position: pos, section_id: sec?.id ?? null, bar: Math.max(1, Math.floor((pos - 48000) / BAR) + 1),
      beat: Math.floor(((pos - 48000) % BAR) / (BAR / 4)) + 1, by: "Engine",
    });
  }, 250);

  const leader: LeaderApi = {
    play: lead("play", () => { waitLeft = opts.waitMs ?? 0; setT({ state: "playing", waiting: waitLeft > 0, transition: null, position: 48000, section_id: view.songs[view.transport.song_id ?? ""]?.sections[0]?.id ?? null, bar: 1, beat: 1 }); }),
    cue: lead("cue", (id: string) => setT({ song_id: id })),
    stop: lead("stop", (when: string, fadeMs?: number) => {
      // every form of stop ends a start that waits (CORE-API 11, 2026-11-30)
      if (when === "now" || view.transport.waiting) return setT({ state: "stopped", queue: [], repeat: null, pending: null, transition: null, waiting: false });
      enqueue(when === "fade" ? { type: "fade_out", ms_left: fadeMs ?? 3000 } : { type: "stop", at_sample: view.transport.position });
    }),
    // a block of the playing item's arrangement (CORE-API 11, 2026-11-30 player phase 5)
    jumpBlock: lead("jumpBlock", (blockId: string, at: string) => {
      const block = laidArrOf(view.transport)?.spans.find((sp) => sp.id === blockId);
      if (!block) throw Object.assign(new Error("No block " + blockId + "."), { code: "not_found" });
      if (at === "now") setT({ queue: [], repeat: null, pending: null, position: block.start_sample, section_id: block.section_id });
      else enqueue({ type: "jump", section_id: block.section_id, at_sample: block.start_sample });
    }),
    goNext: lead("goNext", (fadeMs?: number) => {
      if (view.transport.state === "stopped" || view.transport.state === "click") {
        throw Object.assign(new Error("Nothing is playing."), { code: "not_playing" });
      }
      if (view.transport.transition) throw Object.assign(new Error("A transition is running."), { code: "busy" });
      const next = view.setlist.items[(view.transport.index ?? -1) + 1];
      if (!next) throw Object.assign(new Error("No next item."), { code: "not_found" });
      goMs = fadeMs ?? 3000;
      goAt = barLine(view.transport.position);
      enqueue({ type: "go_next", item_id: next.id ?? "", song_id: next.song_id });
    }),
    setClick: lead("setClick", (on: boolean, bpm?: number, beats?: number) => {
      if (bpm !== undefined && (bpm < 20 || bpm > 300)) throw Object.assign(new Error("The click's tempo is 20 to 300 bpm."), { code: "out_of_range" });
      if (beats !== undefined && (beats < 2 || beats > 12)) throw Object.assign(new Error("The click is 2 to 12 beats to a bar."), { code: "out_of_range" });
      if (on) {
        // stopped starts it, state click changes its tempo (CORE-API 11, 2026-11-30 player phase 3)
        if (view.transport.state !== "stopped" && view.transport.state !== "click") {
          throw Object.assign(new Error("The click runs when nothing plays."), { code: "busy" });
        }
        setT({ state: "click", queue: [], repeat: null, pending: null, transition: null });
      } else {
        if (view.transport.state !== "click") throw Object.assign(new Error("The click is not on."), { code: "not_playing" });
        setT({ state: "stopped" });
      }
    }),
    setPad: lead("setPad", (change: PadChange) => {
      const pad = view.pad ?? { on: false, pad_id: null, key: "follow", db: -12, fade_ms: 5000, now_key: null, problem: null };
      const next = {
        ...pad,
        ...(change.on === undefined ? {} : { on: change.on }),
        ...(change.padId === undefined ? {} : { pad_id: change.padId }),
        ...(change.key === undefined ? {} : { key: change.key }),
        ...(change.db === undefined ? {} : { db: change.db }),
        ...(change.fadeMs === undefined ? {} : { fade_ms: change.fadeMs }),
      };
      next.now_key = next.key === "follow" ? pad.now_key : next.key;
      view = { ...view, pad: next };
      emitView();
    }),
    jump: lead("jump", (section_id: string, at: string) => {
      if (at === "now") return setT({ queue: [], repeat: null, pending: null, section_id });
      enqueue({ type: "jump", section_id, at_sample: view.transport.position + 1 });
    }),
    loop: lead("loop", (id: string, on: boolean) =>
      setT({ state: on ? "looping" : "playing", repeat: on ? { section_id: id, mode: "keep", passes: 1 } : null })),
    cancelQueued: lead("cancelQueued", (id: number) => {
      const q = view.transport.queue.find((x) => x.id === id);
      if (!q) throw Object.assign(new Error("That has already happened."), { code: "not_found" });
      if (q!.type === "fade_out") throw Object.assign(new Error("A fade out cannot be cancelled: use Unfade."), { code: "busy" });
      setT({ queue: view.transport.queue.filter((x) => x.id !== id), pending: null });
    }),
    repeat: lead("repeat", (mode: "off" | "once" | "keep", sectionId?: string) =>
      setT({
        state: mode === "keep" ? "looping" : "playing",
        repeat: mode === "off" ? null : { section_id: sectionId ?? view.transport.section_id ?? "", mode, passes: 1 },
      })),
    unfade: lead("unfade", () => {
      if (!view.transport.queue.some((q) => q.type === "fade_out")) {
        throw Object.assign(new Error("The tracks are not fading out."), { code: "not_playing" });
      }
      setT({ queue: view.transport.queue.filter((q) => q.type !== "fade_out"), pending: null });
    }),
    seek: lead("seek", (position: number) => {
      const len = lengthOf(view.transport.song_id ?? "");
      setT({ position: Math.min(len, Math.max(0, Math.round(position))), pending: null });
    }),
    // transport.seek by arrangement position (CORE-API 11, 2026-11-30 player phase 5)
    seekArr: lead("seekArr", (position: number) => {
      const laid = laidArrOf(view.transport);
      if (!laid) throw Object.assign(new Error("No arrangement plays."), { code: "not_found" });
      const k = Math.max(0, laid.blocks.findIndex((b) => position < b.end * laid.length_samples));
      const span = laid.spans[k]!;
      const place = laid.blocks[k]!;
      const pos = span.start_sample + Math.min(span.length_samples, Math.max(0, Math.round(position - place.start * laid.length_samples)));
      setT({ position: Math.round(pos), pending: null });
    }),
    // song.waveform is a read: no stage lock, as in the contract
    waveform: async (id: string) => {
      rec("leader.waveform", id);
      if (!view.songs[id]) throw Object.assign(new Error("No song " + id + "."), { code: "not_found" });
      return fakeWaveform(id, lengthOf(id));
    },
    vamp: lead("vamp", (on: boolean) => setT({ state: on ? "vamping" : "playing" })),
    selectSetlistItem: lead("selectSetlistItem", (_id: string, index: number) => {
      view = { ...view, setlist: { ...view.setlist, index }, transport: { ...view.transport, index, item_id: view.setlist.items[index]?.id ?? null } };
      emitView();
    }),
    selectSetlistItemById: lead("selectSetlistItemById", (_id: string, itemId: string) => {
      const index = view.setlist.items.findIndex((it) => it.id === itemId);
      if (index < 0) throw Object.assign(new Error("No setlist item " + itemId + "."), { code: "not_found" });
      view = { ...view, setlist: { ...view.setlist, index }, transport: { ...view.transport, index, item_id: itemId } };
      emitView();
    }),
    nextItem: lead("nextItem", () => undefined),
    prevItem: lead("prevItem", () => undefined),
    setGroupLevel: lead("setGroupLevel", (g: string, db: number | null) => {
      view = { ...view, groups: view.groups.map((x) => (x.id === g ? { ...x, db } : x)) }; emitView();
    }),
    // the house mute of a group: silent in the house, the level kept (CORE-API 11, 2026-11-30)
    setGroupMute: lead("setGroupMute", (g: string, on: boolean) => {
      if (!(g in groupMutes)) throw Object.assign(new Error("No group " + g + "."), { code: "not_found" });
      groupMutes[g] = on;
      view = { ...view, group_mutes: { ...view.group_mutes, [g]: on } }; emitView();
    }),
    // message.send is not stage control: the stage lock does not apply (CORE-API 11, 2026-11-27 wave 3)
    sendMessage: async (to: string | null, text: string) => {
      rec("leader.sendMessage", to, text);
      if (!view.isLeader) throw Object.assign(new Error("Only the leader can message the phones."), { code: "not_allowed" });
      if (text.trim().length === 0 || text.trim().length > 80) throw Object.assign(new Error("A message is 1 to 80 characters."), { code: "out_of_range" });
      if (to !== null && !view.musicians.some((m) => m.id === to)) throw Object.assign(new Error("No musician " + to + "."), { code: "not_found" });
      const targets = (to === null ? view.musicians.filter((m) => m.joined && m.id !== view.ownId).map((m) => m.id) : [to])
        .filter((id) => view.musicians.some((m) => m.id === id && m.joined));
      const message_id = "m-" + (sentMessages.length + 1);
      sentMessages.push(message_id);
      return { message_id, to: targets };
    },
  };

  return {
    player, mix: mixApi, leader, calls,
    getView: () => view,
    onView: (cb) => { viewCbs.add(cb); return () => { viewCbs.delete(cb); }; },
    onMeters: (cb) => { meterCbs.add(cb); return () => { meterCbs.delete(cb); }; },
    setServer: async (a) => {
      rec("setServer", a);
      if (!/^[\w.-]+(:\d+)?$/.test(a.replace(/^https?:\/\//, ""))) throw new Error("That does not look like an address.");
    },
    refreshMusicians: async () => { rec("refreshMusicians"); },
    getBandPassword: () => bandPassword,
    setBandPassword: (p) => { rec("setBandPassword", p); bandPassword = p; },
    join: async (id) => {
      rec("join", id);
      if (opts.bandPassword !== undefined && bandPassword !== opts.bandPassword) throw Object.assign(new Error("password"), { code: "password_wrong" });
      await player.connect(view.baseUrl, id);
    },
    leave: async () => {
      rec("leave");
      view = { ...view, musician: null, ownId: null }; emitView();
    },
    enterLeaderPin: async (pin) => {
      rec("enterLeaderPin", pin);
      if (pin !== (opts.pin ?? "1234")) throw Object.assign(new Error("pin"), { code: "pin_wrong" });
      view = { ...view, isLeader: true }; emitView();
    },
    engineersMix: async () => { rec("engineersMix"); await mixApi.resetMix(); },
    setPlayerState: setState,
    setStats: (s) => { stats = { ...stats, ...s }; statsCbs.forEach((f) => f(stats)); },
    patchView: (p) => { view = { ...view, ...p }; emitView(); },
    pushMeters: (m) => meterCbs.forEach((f) => f(m)),
    messageSeen: async (id) => {
      rec("messageSeen", id);
      const me = view.musician ?? throwNotJoined();
      if (!sentMessages.includes(id)) return;
      seenCbs.forEach((f) => f({ v: 1, type: "message_seen", message_id: id, musician_id: me.id }));
    },
    onMessage: (cb) => { messageCbs.add(cb); return () => { messageCbs.delete(cb); }; },
    onMessageSeen: (cb) => { seenCbs.add(cb); return () => { seenCbs.delete(cb); }; },
    pushMessage: (m) => messageCbs.forEach((f) => f(m)),
    pushMessageSeen: (m) => seenCbs.forEach((f) => f({ v: 1, type: "message_seen", ...m })),
    mixNow: () => mix,
  };
}
