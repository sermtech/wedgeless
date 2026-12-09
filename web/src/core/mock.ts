// Mock server: the same Core as the live one, in memory, no network. Used by the UI lanes with ?mock=1.
// Sample band from docs/mocks (16 channels, Ana..Fe) and a playing song with sections (fixtures/song-valid.json).
// It follows the contract's rules where a UI shows them (stage lock, busy, not_playing, needs_confirm, applied
// values), not the audio.

import type { DeskApi, LeaderApi, MixApi, Player, PlayerState, PlayerStats } from "./api";
import type {
  AlertMsg, Arrangement, AudioTransport, BufferMode, CatalogState, Device, DeviceInfo, EngineerState, ErrorCode, FxName, MessageSeenPush, Mix, MusicianInfo, MusicianRole, Patch, PadState, PhoneMessage,
  MidiInput, PhoneStats, QueueEntry, Role, Section, Setlist, SetlistItem, Song, StemLevels, Tone, Transport, TransitionState, WelcomeMsg,
} from "./protocol";
import { WINDOWS_DEFAULT } from "./protocol";
import { TARGET_MS } from "./jitter";
import type { Core, ConnectionStatus, CoreState, Meters } from "./types";
import { ServerError } from "./ws-client";

const fail = (code: ErrorCode, message: string, extra: Record<string, unknown> = {}): never => {
  throw new ServerError({ v: 1, type: "error", re: null, code, message, ...extra });
};

const CHANNELS: [string, string, boolean, number][] = [
  ["Kick", "drums", false, 80], ["Snare", "drums", false, 70], ["Hi-hat", "drums", false, 50], ["Toms", "drums", false, 55],
  ["Overheads", "drums", true, 50], ["Bass DI", "bass", false, 70], ["Electric Gtr", "guitars", false, 60],
  ["Acoustic Gtr", "guitars", false, 50], ["Keys", "keys", true, 55], ["Tracks/Pads", "tracks", true, 50],
  ["Click", "tracks", false, 40], ["Lead Vox", "vocals", false, 75], ["BGV 1", "vocals", false, 50],
  ["BGV 2", "vocals", false, 50], ["Pastor mic", "speech", false, 45], ["Talkback", "talkback", false, 20],
];
const BASE: Record<string, number> = { drums: 50, bass: 55, guitars: 48, keys: 52, tracks: 45, vocals: 52, speech: 18, talkback: 50 };
// [id, name, role, "Me" channels (0-based), joined]
const BAND: [string, string, MusicianRole, number[], boolean][] = [
  ["ana", "Ana", "leader", [11], true], ["ben", "Ben", "musician", [8], true], ["caio", "Caio", "musician", [0, 1, 2, 3, 4], true],
  ["dani", "Dani", "musician", [5], true], ["eli", "Eli", "musician", [6], false], ["fe", "Fe", "musician", [12], true],
];
const pctToDb = (pct: number): number | null => (pct === 0 ? null : Math.round((pct - 80) * 5) / 10);
const SOURCES = [...CHANNELS.map((_, i) => `in:${i + 1}`), "click", "guide", "fx:reverb"];

function mkMix(me: number[]): Mix {
  const sends: Mix["sends"] = {};
  CHANNELS.forEach(([, role, , lvl], i) => {
    sends[`in:${i + 1}`] = { db: me.includes(i) ? 0 : pctToDb(role === "tracks" && lvl === 40 ? 0 : BASE[role]), mute: false, pan: 0 };
  });
  sends.click = { db: -12, mute: false, pan: 0 };
  sends.guide = { db: -6, mute: false, pan: 0 };
  sends["fx:reverb"] = { db: -18, mute: false, pan: 0 };
  return { sends, me: me.map((i) => `in:${i + 1}`), master_db: -6, tone: "natural", ceiling_db: -6, buffer: "balanced" };
}

const FIRST_DOWNBEAT = 48000;
const SAMPLES_PER_BEAT = 40000; // 72 bpm at 48 kHz
const BAR = 4 * SAMPLES_PER_BEAT; // 4/4
const SONG_END = 14_592_000; // 5:04: the first song of the sample setlist
const FADE_OUT_MS = 3000; // the show setting (CORE-API 11, 2026-11-30 player phase 2)
const LEARN_MS = 30_000; // MIDI learn ends by itself after this (CORE-API 11, 2026-11-30)

/** sections laid back to back on the bar grid from bar 1: [id, kind, label, bars] */
function lay(rows: [string, Section["kind"], string, number][]): Section[] {
  let bar = 1;
  return rows.map(([id, kind, label, bars]) => {
    const start_sample = FIRST_DOWNBEAT + (bar - 1) * BAR;
    bar += bars;
    return { id, kind, label, start_sample, end_sample: FIRST_DOWNBEAT + (bar - 1) * BAR };
  });
}

const STEM = (id: string, name: string, channels: 1 | 2, role: Song["stems"][number]["role"], group: string | null, db: number, pan: number, house: boolean) =>
  ({ id, file: name + ".wav", name, channels, role, group, default_db: db, pan, house });
const SONG_STEMS = (): Song["stems"] => [
  STEM("click", "Click Track", 1, "click", null, 0, 0, false), STEM("guide", "Guide", 1, "guide", null, 0, 0, false),
  STEM("drums", "Drums", 2, "drums", "drums", 0, 0, true), STEM("percussion", "Percussion", 1, "percussion", "percussion", -3, 0, true),
  STEM("bass", "Bass", 1, "bass", "bass", -2, 0, true),
  STEM("keys-1", "Keys 1", 2, "keys", "keys", -3, 0, true), STEM("keys-2", "Keys 2", 2, "keys", "keys", -5, 0, true),
  STEM("eg", "Electric Gtr", 1, "guitar", "guitars", -4, -0.3, true), STEM("ag", "Acoustic Gtr", 1, "guitar", "guitars", -4, 0.3, true),
  STEM("lead-vox", "Lead Vox", 1, "vocals", "bgv", -3, 0, true), STEM("bgv-1", "BGV 1", 2, "vocals", "bgv", -6, 0, true),
  STEM("bgv-2", "BGV 2", 2, "vocals", "bgv", -6, 0, true),
  STEM("pad", "Pad", 2, "pad", "pads", -8, 0, true), STEM("fx", "FX", 2, "fx", "pads", -10, 0, true),
];

/** one sample song: its key, its tempo, its sections and its arrangements (a made-up title, no real song) */
interface SongDef { id: string; title: string; key: string | null; bpm: number; length: number; sections: Section[]; arrangements?: Arrangement[] }
const def = (id: string, title: string, key: string | null, bpm: number, sections: Section[], length?: number, arrangements?: Arrangement[]): SongDef =>
  ({ id, title, key, bpm, sections, arrangements, length: length ?? (sections.length ? sections[sections.length - 1]!.end_sample : SONG_END) });

// 5:04, 14 sections: the song the sample setlist opens with, and the one the playback screens are designed on
const SONG1_SECTIONS: Section[] = lay([
    ["intro", "intro", "Intro", 5], ["verse-1", "verse", "Verse 1", 6], ["pre-chorus-1", "pre_chorus", "Pre-chorus", 4],
    ["chorus-1", "chorus", "Chorus 1", 6], ["verse-2", "verse", "Verse 2", 8], ["pre-chorus-2", "pre_chorus", "Pre-chorus", 4],
    ["chorus-2", "chorus", "Chorus 2", 8], ["interlude", "interlude", "Interlude", 4], ["bridge-1", "bridge", "Bridge", 6],
    ["bridge-2", "bridge", "Bridge 2", 6], ["chorus-3", "chorus", "Chorus 3", 8], ["tag", "tag", "Tag", 4],
    ["outro", "outro", "Outro", 5], ["prayer", "custom", "Prayer", 15],
  ]); // the last second and a half is the outro tail: no section there

const SONG_DEFS: SongDef[] = [
  // two arrangements (CORE-API 11, 2026-11-30 player phase 5): a short Sunday order and the whole song
  def("gentle-hill", "Gentle Hill", "G", 72, SONG1_SECTIONS, SONG_END, [
    { id: "short", name: "Sunday short", blocks: ["intro", "verse-1", "chorus-1"].map((sid, i) => ({ id: ["b-intro", "b-verse", "b-chorus"][i]!, section_id: sid })) },
    { id: "full", name: "The whole song", blocks: SONG1_SECTIONS.map((s, i) => ({ id: `b-${i + 1}`, section_id: s.id })) },
  ]),
  def("paper-boats", "Paper Boats", "A", 76, lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8],
    ["bridge", "bridge", "Bridge", 4], ["outro", "outro", "Outro", 4],
  ])),
  def("morning-light", "Morning Light", "D", 78, lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8],
    ["verse-2", "verse", "Verse 2", 8], ["chorus-2", "chorus", "Chorus", 8], ["bridge", "bridge", "Bridge", 4], ["outro", "outro", "Outro", 4],
  ])),
  def("steady-river", "Steady River", "A", 84, lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 4], ["chorus-1", "chorus", "Chorus", 4],
    ["verse-2", "verse", "Verse 2", 4], ["chorus-2", "chorus", "Chorus", 4], ["tag", "tag", "Tag", 2],
  ])),
  // no sections and no key: an older import whose tempo is only a guess
  def("quiet-harbor", "Quiet Harbor", null, 76, []),
  def("all-my-days", "All My Days", "Bb", 68, lay([
    ["intro", "intro", "Intro", 2], ["verse-1", "verse", "Verse 1", 6], ["chorus-1", "chorus", "Chorus", 6],
    ["verse-2", "verse", "Verse 2", 6], ["chorus-2", "chorus", "Chorus", 6], ["outro", "outro", "Outro", 4],
  ])),
];

const songOf = (d: SongDef): Song => ({
  schema: 1, id: d.id, title: d.title, artist: "Sample data", key: d.key, sample_rate: 48000, length_samples: d.length,
  first_downbeat_sample: FIRST_DOWNBEAT, tempo_map: [{ at_sample: FIRST_DOWNBEAT, bpm: d.bpm, ts: [4, 4] }],
  stems: SONG_STEMS(), sections: d.sections.map((s) => ({ ...s })), midi: { program: null },
  source: { kind: "import", from: "mock (sample data)", imported_at: "2026-11-26" },
  ...(d.arrangements ? { arrangements: structuredClone(d.arrangements) } : {}),
});
/** a song the mock makes up for an imported folder or a saved draft */
const sampleSong = (id: string, title: string): Song => songOf(def(id, title, "G", 72, SONG1_SECTIONS));

const GROUPS = [
  ["drums", "Drums"], ["percussion", "Percussion"], ["bass", "Bass"], ["keys", "Keys"], ["guitars", "Guitars"],
  ["bgv", "Backing vocals"], ["pads", "Pads and FX"], ["other", "Other"],
].map(([id, name]) => ({ id, name }));

const chain = (): Record<string, unknown> => {
  const m = (id: string, params: Record<string, number>) => ({ kind: "module", module: { id, type_id: id, activity: "active", params } });
  return {
    schema: 1, name: "first-chain", path: "insert",
    items: [
      m("trim", { gain_db: 0, invert: 0 }), m("cut", { hp_hz: 90, hp_slope: 18, lp_hz: 18000, lp_slope: 0 }),
      m("gate", { threshold_db: -50, range_db: 20, attack_ms: 1, hold_ms: 50, release_ms: 200 }),
      m("eq", { b1_freq_hz: 120, b1_gain_db: 0, b1_q: 1 }), m("comp", { threshold_db: -18, ratio: 3, attack_ms: 10, release_ms: 120 }),
    ],
  };
};

const mkPatch = (): Patch => ({
  schema: 1,
  device: { driver: "asio", input_name: "X-USB ASIO Driver (sample name)", output_name: "X-USB ASIO Driver (sample name)", block: 128 },
  inputs: CHANNELS.map(([name, , stereo], i) => ({ in: i + 1, name, role: "other", color: null, stereo })),
  outputs: [
    ...["drums", "percussion", "bass", "keys", "guitars", "bgv", "pads", "other"].map((g, i) => ({
      out: i + 1, stereo: false, kind: "house" as const, source: `grp:${g}`,
    })),
    { out: 31, stereo: true, kind: "listen" as const, source: "solo" },
  ],
  house_delay_ms: 8,
});

const DEVICES: DeviceInfo[] = [
  // first when the PC has a default output (CORE-API 11, 2026-11-30): practice at this PC, output only
  { driver: "wasapi", name: WINDOWS_DEFAULT, inputs: 0, outputs: 2, rates: [44100, 48000], exclusive: "shared_only" },
  { driver: "asio", name: "X-USB ASIO Driver (sample name)", inputs: 18, outputs: 18, rates: [44100, 48000], exclusive: "driver" },
  { driver: "asio", name: "FlexASIO", inputs: 2, outputs: 2, rates: [48000], exclusive: "settable" },
  { driver: "wasapi", name: "Speakers (sample name)", inputs: 0, outputs: 2, rates: [48000], exclusive: "shared_only" },
];

const clamp = (x: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, x));
/** the twelve keys a pad sound has a WAV for (CORE-API 11, 2026-11-30 player phase 4: sharps read as flats) */
const PAD_KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];
/** a song key as a pad key: its root note, sharps read as flats (a minor key uses its root) */
function padKeyOf(key: string | null): string | null {
  if (!key) return null;
  const root = key.trim().slice(0, 1).toUpperCase() + (/[#b]/.test(key.slice(1, 2)) ? key.slice(1, 2) : "");
  const flats: Record<string, string> = { "C#": "Db", "D#": "Eb", "F#": "Gb", "G#": "Ab", "A#": "Bb" };
  return flats[root] ?? root;
}
/** the key a rendered copy is in, -6..6 semitones away (CORE-API 11, 2026-11-30 player phase 6) */
function shiftKey(key: string, semitones: number): string {
  const i = PAD_KEYS.indexOf(padKeyOf(key) ?? "C");
  return PAD_KEYS[(i + semitones + 12) % 12]!;
}

/** each kind's place in the song, as the peak it draws round */
const KIND_LEVEL: Record<Section["kind"], number> = {
  intro: 105, verse: 170, pre_chorus: 195, chorus: 232, bridge: 185, interlude: 140, tag: 205, vamp: 165, outro: 120, custom: 80,
};

/** a made-up waveform (1000 peaks 0..255) that differs per song: its sections' levels, a swell inside each, and jitter */
function peaksOf(id: string, length: number, sections: Section[]): number[] {
  let seed = 7;
  for (const ch of id) seed = (seed * 31 + ch.charCodeAt(0)) % 9973;
  const next = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
  return Array.from({ length: 1000 }, (_, i) => {
    const at = (i / 1000) * length;
    const s = sections.find((x) => at >= x.start_sample && at < x.end_sample);
    const swell = s ? 0.84 + 0.22 * Math.sin(((at - s.start_sample) / (s.end_sample - s.start_sample)) * Math.PI) : 0.95;
    return Math.round(Math.max(3, Math.min(255, (s ? KIND_LEVEL[s.kind] : 175) * swell * (0.72 + 0.4 * next()))));
  });
}

export interface MockCore extends Core {
  /** stops the mock's timers */
  dispose(): void;
  /** a `message` push, as the engine sends it to a phone (a mock page has no other screens to send from) */
  pushMessage(m: PhoneMessage): void;
  /** a `message_seen` push, as the engine sends it to the socket that sent the message */
  pushMessageSeen(m: { message_id: string; musician_id: string }): void;
  /** a `midi.input` push, as the engine sends it to the engineers while MIDI learn is on */
  pushMidiInput(m: MidiInput): void;
}

/** an item without an id gets one: i1, i2, ... by position, skipping ids in use (SONG-PACKAGE 5) */
function withIds(l: Setlist): Setlist {
  const used = new Set(l.items.map((it) => it.id).filter((x): x is string => typeof x === "string"));
  let n = 0;
  const items = l.items.map((it) => {
    if (typeof it.id === "string") return it;
    let id = "i" + ++n;
    while (used.has(id)) id = "i" + ++n;
    used.add(id);
    return { ...it, id };
  });
  return { ...l, items };
}

/** the row of that item id, else the nearest position that still exists (rows may move or go while a song plays) */
function refindIndex(items: SetlistItem[], id: string | null, fallback: number | null): number | null {
  if (items.length === 0) return null;
  const at = id === null ? -1 : items.findIndex((it) => it.id === id);
  if (at >= 0) return at;
  return Math.max(0, Math.min(fallback ?? items.length - 1, items.length - 1));
}

/** waitMs: every transport.play waits this long for its audio, as a cold song does (CORE-API 11, 2026-11-30) */
export function createMockCore(opts: { waitMs?: number } = {}): MockCore {
  const setlist: Setlist = {
    schema: 1, id: "2026-11-29", name: "Sunday Set A",
    items: [
      { id: "i1", song_id: "gentle-hill", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
      { id: "i2", song_id: "paper-boats", count_in_bars: 1, start_section: null, transition: "auto_next", notes: "segue from the pad" },
      { id: "i3", song_id: "morning-light", count_in_bars: 0, start_section: "intro", transition: "stop", notes: "" },
      { id: "i4", song_id: "steady-river", count_in_bars: 1, start_section: null, transition: "auto_next", notes: "" },
      { id: "i5", song_id: "quiet-harbor", count_in_bars: 1, start_section: null, transition: "stop", notes: "the tempo is a guess" },
      { id: "i6", song_id: "all-my-days", count_in_bars: 2, start_section: null, transition: "stop", notes: "" },
    ],
  };
  const setlists = new Map<string, Setlist>([[setlist.id, setlist]]);
  /** the saved songs (a song saved from the editor joins them; song.delete removes one) */
  const savedFrom = new Map<string, string>(); // import path -> the saved song, for library.browse
  const songList = SONG_DEFS.map(({ id, title }) => ({ id, title }));
  /** the sample song, or the one the desk made up and saved */
  function songFor(id: string): Song | null {
    const d = SONG_DEFS.find((x) => x.id === id);
    const made = d ? null : songList.find((s) => s.id === id);
    const song = d ? songOf(d) : made ? sampleSong(made.id, made.title) : null;
    if (!song) return null;
    const saved = model.stem_saves[song.id];
    if (!saved) return song;
    // a song keeps the stem levels the engineer kept for it (tracks.keep_stems, player phase 4)
    return { ...song, stems: song.stems.map((st) => (saved[st.id] ? { ...st, default_db: saved[st.id]!.db, mute: saved[st.id]!.mute } : st)) };
  }
  const model = {
    musicians: BAND.map(([id, name, role, , joined]): MusicianInfo => ({ id, name, role, joined })),
    mixes: Object.fromEntries(BAND.map(([id, , , me]) => [id, mkMix(me)])) as Record<string, Mix>,
    // the sample setlist of six songs (made-up titles) playing its first one, where design screenshots start
    transport: {
      state: "playing", song_id: "gentle-hill", setlist_id: setlist.id, index: 0, item_id: "i1", position: 3_500_000,
      section_id: "verse-2", bar: 22, beat: 3, queue: [], repeat: null, pending: null, by: "Ana (leader)",
    } as Transport,
    setlistId: setlist.id as string | null, index: 0 as number | null,
    ears_faded: false, stage_locked: false,
    /** the show's fade length and the spoken cues (settings.set player) */
    player: { fade_ms: FADE_OUT_MS, cues: { on: false, pack: "words", db: -6 } } as { fade_ms: number; cues: { on: boolean; pack: string; db: number | null } },
    /** the cue packs the library's cues folder offers, names sorted (CORE-API 11, 2026-11-30 player phase 5) */
    cue_packs: ["words"] as string[],
    /** the pad sounds in the library, and the pad itself: silent at start (CORE-API 11, 2026-11-30 player phase 4) */
    pads: [{ id: "ambient", keys: PAD_KEYS }, { id: "strings", keys: PAD_KEYS }],
    pad: { on: false, pad_id: "ambient", key: "follow", db: -12, fade_ms: 5000, now_key: null, problem: null } as PadState,
    /** live stem levels, and the ones kept into a song (player phase 4) */
    stem_levels: {} as StemLevels,
    stem_saves: {} as StemLevels,
    /** the arrangement the playing item uses, and a running crossfade or overlap (phases 5 and 3) */
    arrangement: null as Arrangement | null,
    transition: null as TransitionState | null,
    /** the click's own tempo and beats while it runs alone (phase 3) */
    click: { bpm: 72, beats: 4 },
    group_mutes: Object.fromEntries(GROUPS.map((g) => [g.id, false])) as Record<string, boolean>,
    strips: Object.fromEntries(CHANNELS.map((_, i) => [String(i + 1), chain()])) as Record<string, Record<string, unknown>>,
    fx: { reverb: { flavor: "plate", params: { size: 0.5, decay_s: 1.8 } }, delay: { flavor: "tape", params: { time_ms: 375, feedback: 0.3 } } } as EngineerState["fx"],
    fx_sends: Object.fromEntries(CHANNELS.map((_, i) => [String(i + 1), { reverb: i === 11 ? -14 : null, delay: i === 11 ? -24 : null }])) as Record<string, Record<FxName, number | null>>,
    group_levels: Object.fromEntries(GROUPS.map((g) => [g.id, 0])) as Record<string, number | null>,
    patch: mkPatch(),
    safety: { default: { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 } } as EngineerState["safety"],
    midi: { in_port: null, out_port: null, learning: false, map: { schema: 1, in: [], out: { channel: 15, song_program: true, section_cc: 102, kind_cc: 103, stop_cc: 104 } } } as EngineerState["midi"],
    library_path: "E:/Music/Wedgeless",
    groups: GROUPS,
  };
  /** what "Engineer's mix" returns to; a new musician's default is the mix it was created with */
  const defaults: Record<string, Mix> = Object.fromEntries(Object.entries(model.mixes).map(([id, m]) => [id, structuredClone(m)]));
  let joinedId: string | null = null;
  let bandPassword = "grace42";
  let joinHost: string | null = null;
  let phonePassword: string | null = null;
  let role: Role | null = null;
  let status: ConnectionStatus = "closed";
  let opened = false;
  let snapshot: CoreState | null = null;
  let pendingConfirm: { token: string; patch: Patch } | null = null;
  let nextConfirm = 1;
  const timers: ReturnType<typeof setInterval>[] = [];
  const stateCbs = new Set<(s: CoreState) => void>();
  const connCbs = new Set<(s: ConnectionStatus) => void>();
  const alertCbs = new Set<(a: AlertMsg) => void>();
  const meterCbs = new Set<(m: Meters) => void>();
  const statsCbs = new Set<(p: PhoneStats[]) => void>();
  const messageCbs = new Set<(m: PhoneMessage) => void>();
  const seenCbs = new Set<(m: MessageSeenPush) => void>();
  const midiCbs = new Set<(m: MidiInput) => void>();
  /** the messages this page sent, as the server keeps them for message.seen */
  const sentMessages: string[] = [];
  let nextMessage = 1;

  const catalog = (): CatalogState => ({
    songs: songList.map(({ id, title }) => {
      const s = songFor(id)!;
      return {
        id, title, artist: s.artist, key: s.key, bpm: s.tempo_map[0]?.bpm ?? 0, length_samples: s.length_samples,
        sections: s.sections.map((x) => ({ ...x })),
        // the blocks in order, each with its length, as the catalog names them (player phase 5)
        ...(s.arrangements ? { arrangements: s.arrangements.map((a) => ({
          id: a.id, name: a.name, blocks: a.blocks.map((b) => ({ id: b.id, section_id: b.section_id, length_samples: blockLength(s, b) })),
        })) } : {}),
      };
    }),
    setlists: [...setlists.values()].map((l) => ({ id: l.id, name: l.name })),
  });
  const setlistState = () => ({ id: model.setlistId, index: model.index, items: setlists.get(model.setlistId ?? "")?.items ?? [] });

  function build(): CoreState {
    const me = model.musicians.find((m) => m.id === joinedId);
    const s: CoreState = {
      ...(me ? { musician: { id: me.id, name: me.name, role: me.role }, mix: model.mixes[me.id] } : {}),
      // a musician's state carries its own safety settings (CORE-API 8, 11 wave 3), so its phone can ramp itself
      ...(me ? { safety: model.safety[me.id] ?? model.safety.default } : {}),
      transport: model.transport, setlist: setlistState(), ears_faded: model.ears_faded, stage_locked: model.stage_locked,
      device: { ok: true, reason: null },
      // the catalog names the song that plays: every joined phone's state carries it (CORE-API 11)
      ...(me || role === "engineer" ? { catalog: catalog() } : {}),
    };
    // the engineer and the leader see the house mutes and the show's settings (CORE-API 11, 2026-11-30)
    if (role === "engineer" || me?.role === "leader") Object.assign(s, { group_mutes: model.group_mutes, player: model.player, cue_packs: model.cue_packs, pads: model.pads, pad: model.pad });
    if (role === "engineer") {
      Object.assign(s, {
        mixes: model.mixes, strips: model.strips, fx: model.fx, fx_sends: model.fx_sends, group_levels: model.group_levels, patch: model.patch,
        safety: model.safety, musicians: model.musicians, midi: model.midi, library_path: model.library_path, import_roots: [model.library_path],
        stem_levels: model.stem_levels,
        devices: DEVICES, midi_ports: { in: ["USB MIDI 1 (sample)"], out: ["USB MIDI 1 (sample)"] },
        join: { url: "https://192.168.1.20:8843", http_url: "http://192.168.1.20:8842", wifi_name: "Stage WiFi (sample)", band_password: bandPassword, join_host: joinHost },
        library_groups: [...new Map(sampleSong("x", "x").stems.map((s) => [s.group, { id: s.group, name: s.group }])).values()],
      });
    }
    return s;
  }
  function publish(): void {
    padNow();
    syncTransport();
    pruneStems();
    snapshot = structuredClone(build());
    for (const cb of stateCbs) cb(snapshot);
  }
  const setStatus = (s: ConnectionStatus) => {
    status = s;
    for (const cb of connCbs) cb(s);
  };
  const welcome = (): WelcomeMsg => ({
    v: 1, type: "welcome", server_version: "mock", protocol: 1, musicians: structuredClone(model.musicians), role, musician_id: joinedId,
  });

  const byName = () => {
    const me = model.musicians.find((m) => m.id === joinedId);
    return me ? `${me.name}${me.role === "leader" ? " (leader)" : ""}` : "Desk";
  };
  /** stage control: a leader (or the engineer) only; the lock stops the leader, never the engineer */
  function stageGuard(): void {
    if (role === "engineer") return;
    const me = model.musicians.find((m) => m.id === joinedId);
    if (!me || me.role !== "leader") fail("not_allowed", "Only a leader can do that.");
    if (model.stage_locked) fail("stage_locked", "The engineer has locked stage control.");
  }
  function deskGuard(): void {
    if (role !== "engineer") fail("not_allowed", "Only the engineer can do that.");
  }
  function mixOf(id: string | null): Mix {
    if (!id) return fail("not_allowed", "Join a musician entry first.");
    return model.mixes[id] ?? fail("not_found", `No musician ${id}.`);
  }
  const sendOf = (mix: Mix, source: string) => mix.sends[source] ?? fail("unknown_source", `Unknown source ${source}.`);

  // ---- messages to phones (CORE-API 11, 2026-11-27 wave 3) ----
  /** message.send: engineer or leader (a message is not stage control, so the lock does not apply); `to: null` is
   * every joined phone except the sender's own. The push to those phones carries no screen here (mock). */
  function sendMessage(to: string | null, text: string): { message_id: string; to: string[] } {
    if (role !== "engineer" && role !== "leader") fail("not_allowed", "Only the engineer or the leader can message the phones.");
    const t = text.trim();
    if (t.length === 0 || t.length > 80) fail("out_of_range", "A message is 1 to 80 characters.");
    if (to !== null) mus(to);
    const to2 = to === null ? model.musicians.filter((m) => m.joined && m.id !== joinedId).map((m) => m.id) : [to];
    const targets = to2.filter((id) => mus(id).joined);
    const message_id = `m-${nextMessage++}`;
    sentMessages.push(message_id);
    if (sentMessages.length > 200) sentMessages.shift();
    return { message_id, to: targets };
  }

  // ---- mix ----
  const setSend = (mix: Mix, source: string, db: number | null) => {
    const a = db === null ? null : Math.min(10, db);
    sendOf(mix, source).db = a;
    publish();
    return a;
  };
  const setPan = (mix: Mix, source: string, pos: number) => {
    const a = clamp(pos, -1, 1);
    sendOf(mix, source).pan = a;
    publish();
    return a;
  };
  const setMaster = (mix: Mix, db: number | null) => {
    const a = db === null ? null : Math.min(0, db);
    mix.master_db = a;
    publish();
    return a;
  };
  const patchMix = (mix: Mix, f: (m: Mix) => void) => {
    f(mix);
    publish();
  };

  const mixApi: MixApi = {
    getMix: () => mixOf(joinedId),
    async setSend(source, db) { return setSend(mixOf(joinedId), source, db); },
    async setMute(source, on) { const m = mixOf(joinedId); sendOf(m, source).mute = on; publish(); },
    async setMe(sources) { patchMix(mixOf(joinedId), (m) => { m.me = [...sources]; }); },
    async setPan(source, pos) { return setPan(mixOf(joinedId), source, pos); },
    async setMaster(db) { return setMaster(mixOf(joinedId), db); },
    async moreMe(step) {
      const m = mixOf(joinedId);
      if (m.me.length === 0) fail("not_found", "No \"Me\" sources are set.");
      for (const [src, s] of Object.entries(m.sends)) {
        if (s.db === null) continue;
        s.db = Math.min(10, s.db + (m.me.includes(src) ? 2 : -1) * step);
      }
      publish();
    },
    async setTone(t: Tone) { patchMix(mixOf(joinedId), (m) => { m.tone = t; }); },
    async resetMix() {
      const id = joinedId ?? fail("not_allowed", "Join a musician entry first.");
      model.mixes[id] = structuredClone(defaults[id]);
      publish();
    },
    onMix(cb) {
      let last = JSON.stringify(joinedId ? model.mixes[joinedId] : null);
      const off = (s: CoreState) => {
        const j = JSON.stringify(s.mix ?? null);
        if (s.mix && j !== last) cb(s.mix);
        last = j;
      };
      stateCbs.add(off);
      return () => stateCbs.delete(off);
    },
  };

  // ---- transport ----
  const sectionsOf = (songId: string | null): Section[] => (songId ? songFor(songId)?.sections ?? [] : []);
  const sectionAt = (pos: number) => sectionsOf(model.transport.song_id).find((s) => pos >= s.start_sample && pos < s.end_sample) ?? null;
  function setPos(pos: number): void {
    const t = model.transport;
    t.position = pos;
    const rel = pos - FIRST_DOWNBEAT;
    t.bar = rel < 0 ? 0 : Math.floor(rel / BAR) + 1;
    t.beat = rel < 0 ? 0 : Math.floor((rel % BAR) / SAMPLES_PER_BEAT) + 1;
    t.section_id = sectionAt(pos)?.id ?? null;
  }
  const songEnd = () => songFor(model.transport.song_id ?? "")?.length_samples ?? SONG_END;
  /** the first bar line after the playhead */
  const nextBar = () => FIRST_DOWNBEAT + (Math.floor((model.transport.position - FIRST_DOWNBEAT) / BAR) + 1) * BAR;
  /** the bar line at or before a sample (a transition starts on one, CORE-API 11, 2026-11-30 player phase 3) */
  const barAtOrBefore = (at: number) => FIRST_DOWNBEAT + Math.floor((at - FIRST_DOWNBEAT) / BAR) * BAR;

  // ---- arrangements (CORE-API 11, 2026-11-30 player phase 5) ----
  /** a block's span in the song, trimmed on its bar lines; null when the section is unknown or the bars are empty */
  function blockSpan(song: Song, b: Arrangement["blocks"][number]): { start: number; end: number } | null {
    const sec = song.sections.find((x) => x.id === b.section_id);
    if (!sec) return null;
    const start = Math.max(sec.start_sample, FIRST_DOWNBEAT + ((b.from_bar ?? 1) - 1) * BAR);
    const end = Math.min(sec.end_sample, b.to_bar === undefined ? sec.end_sample : FIRST_DOWNBEAT + b.to_bar * BAR);
    return end > start ? { start, end } : null;
  }
  const blockLength = (song: Song, b: Arrangement["blocks"][number]): number => { const sp = blockSpan(song, b); return sp ? sp.end - sp.start : 0; };
  /** an arrangement laid out: each block's span and where it starts in arrangement time */
  type Laid = { id: string; name: string; blocks: { id: string; section_id: string; start: number; end: number; arrStart: number }[]; length: number };
  function layArrangement(song: Song, a: Arrangement): Laid {
    let at = 0;
    const blocks: Laid["blocks"] = [];
    for (const b of a.blocks) {
      const sp = blockSpan(song, b);
      if (!sp) continue;
      blocks.push({ id: b.id, section_id: b.section_id, start: sp.start, end: sp.end, arrStart: at });
      at += sp.end - sp.start;
    }
    return { id: a.id, name: a.name, blocks, length: at };
  }
  /** the arrangement the playing item uses, laid out, and that item's arrangement (null: the recording as it is) */
  let laid: Laid | null = null;
  function setArrangement(songId: string, arrangementId: string | null | undefined): void {
    const song = songFor(songId);
    const a = song?.arrangements?.find((x) => x.id === arrangementId);
    model.arrangement = a ?? null;
    laid = song && a ? layArrangement(song, a) : null;
  }
  const blockAt = (pos: number) => laid?.blocks.find((b) => pos >= b.start && pos < b.end) ?? null;
  /** the block that plays at a sample: the one that holds it, else the last one that ended (a gap between blocks) */
  const blockIndexAt = (pos: number): number =>
    laid ? laid.blocks.reduce((best, b, i) => (pos >= b.start ? i : best), -1) : -1;
  function arrPositionOf(pos: number): number | null {
    const i = blockIndexAt(pos);
    if (!laid || i < 0) return laid ? 0 : null;
    const b = laid.blocks[i]!;
    return b.arrStart + clamp(pos - b.start, 0, b.end - b.start);
  }
  function songPosOf(arrPos: number): number | null {
    if (!laid || laid.blocks.length === 0) return null;
    const b = laid.blocks.find((x) => arrPos >= x.arrStart && arrPos < x.arrStart + (x.end - x.start)) ?? laid.blocks[laid.blocks.length - 1]!;
    return b.start + clamp(arrPos - b.arrStart, 0, b.end - b.start);
  }
  const itemNow = () => itemAt(model.index);
  function itemStartSample(it: SetlistItem | undefined): number {
    const song = it ? songFor(it.song_id) : null;
    if (!song) return FIRST_DOWNBEAT;
    if (it!.start_section) return song.sections.find((s) => s.id === it!.start_section)?.start_sample ?? FIRST_DOWNBEAT;
    return FIRST_DOWNBEAT;
  }
  /** where the item ends: the end of its `end_section`, else the arrangement's end, else the song's end */
  function itemEndSample(): number {
    const it = itemNow();
    if (it?.end_section) {
      const s = sectionsOf(it.song_id).find((x) => x.id === it.end_section);
      if (s) return s.end_sample;
    }
    if (laid && laid.blocks.length > 0) return laid.blocks[laid.blocks.length - 1]!.end;
    return songEnd();
  }
  /** the end of the section that plays: the next section's start (or the block's end), else the song's end */
  function sectionEnd(): number {
    const t = model.transport;
    const b = blockAt(t.position);
    if (b && laid) {
      const i = laid.blocks.indexOf(b);
      return i === laid.blocks.length - 1 ? b.end : laid.blocks[i + 1]!.start;
    }
    const cur = sectionAt(t.position);
    if (cur) return cur.end_sample;
    const next = sectionsOf(t.song_id).find((s) => s.start_sample > t.position);
    return next ? next.start_sample : songEnd();
  }
  const section = (id: string) => sectionsOf(model.transport.song_id).find((s) => s.id === id)
    ?? SONG_DEFS.flatMap((d) => d.sections).find((s) => s.id === id) ?? fail("not_found", `No section ${id}.`);
  const playing = () => model.transport.state !== "stopped" && model.transport.state !== "click";
  const needPlaying = () => { if (!playing()) fail("not_playing", "Nothing is playing."); };
  const setSong = (songId: string) => { model.transport.song_id = songId; };
  const itemAt = (i: number | null) => (i === null ? undefined : setlistState().items[i]);
  /** the item id of the playing or ready row (null for a cued song, CORE-API 11, 2026-11-30) */
  const itemIdNow = () => itemAt(model.index)?.id ?? null;

  // ---- the queue (CORE-API 11, 2026-11-30 player phase 2) ----
  let nextQueueId = 1;
  /** the single go_next waits for this bar line and runs over this many ms (phase 3) */
  let goNextAt: number | null = null;
  let goNextMs = FADE_OUT_MS;
  type NewEntry =
    | { type: "jump"; section_id: string; at_sample: number }
    | { type: "stop"; at_sample: number }
    | { type: "next_item"; index: number; item_id: string; song_id: string }
    | { type: "go_next"; item_id: string; song_id: string }
    | { type: "fade_out"; ms_left: number };
  /** at most one jump or stop (the last press replaces the other), one next_item and one fade_out */
  function enqueue(entry: NewEntry): QueueEntry {
    const t = model.transport;
    const drop = entry.type === "jump" || entry.type === "stop" ? ["jump", "stop"] : [entry.type];
    const e = { ...entry, id: nextQueueId++, by: byName(), bars_left: null } as QueueEntry;
    t.queue = [...t.queue.filter((q) => !drop.includes(q.type)), e];
    return e;
  }
  const dropQueued = (id: number) => { model.transport.queue = model.transport.queue.filter((q) => q.id !== id); };
  /** `bars_left` follows the playhead, and the old `pending` mirrors the first entry (it stays for one release) */
  function syncTransport(): void {
    const t = model.transport;
    const target = (e: QueueEntry): number | null =>
      e.type === "next_item" ? (songFor(e.song_id)?.length_samples ?? null)
        : e.type === "go_next" ? goNextAt
        : e.type === "fade_out" ? null : e.at_sample;
    t.queue = t.queue.map((q) => {
      const at = target(q);
      return { ...q, bars_left: at === null ? null : Math.max(0, Math.floor((at - t.position) / BAR)) };
    });
    const q = t.queue[0];
    t.pending = !q ? (t.state === "vamping" ? { type: "vamp_exit" } : null)
      : q.type === "jump" ? { type: "jump", section_id: q.section_id, at_sample: q.at_sample, by: q.by }
      : q.type === "stop" ? { type: "stop", at_sample: q.at_sample, by: q.by }
      : q.type === "next_item" ? { type: "next_item", index: q.index, item_id: q.item_id, song_id: q.song_id, by: q.by }
      : q.type === "go_next" ? { type: "go_next", item_id: q.item_id, song_id: q.song_id, by: q.by }
      : { type: "fade_out", by: q.by, ms_left: q.ms_left };
    // the transition, the block and the arrangement position are part of every transport push (phases 3 and 5)
    t.transition = model.transition;
    const bi = blockIndexAt(t.position);
    t.block = laid && bi >= 0 ? { id: laid.blocks[bi]!.id, index: bi, count: laid.blocks.length } : null;
    t.arr_position = arrPositionOf(t.position);
    t.arr_length = laid ? laid.length : null;
  }

  // ---- stems and the pad (CORE-API 11, 2026-11-30 player phase 4) ----
  /** live stem levels are kept for the playing, ready or next song only */
  function pruneStems(): void {
    const t = model.transport;
    const keep = new Set([t.song_id, itemAt(model.index)?.song_id ?? null, itemAt((model.index ?? 0) + 1)?.song_id ?? null]);
    for (const id of Object.keys(model.stem_levels)) if (!keep.has(id)) delete model.stem_levels[id];
  }
  const stemOf = (songId: string, stemId: string) => {
    const song = songFor(songId) ?? fail("not_found", `No song ${songId}.`);
    return song!.stems.find((s) => s.id === stemId) ?? fail("not_found", `No stem ${stemId} in ${songId}.`);
  };
  const liveStem = (songId: string, stemId: string) =>
    model.stem_levels[songId]?.[stemId] ?? { db: stemOf(songId, stemId).default_db, mute: stemOf(songId, stemId).mute ?? false };
  /** the pad follows the playing, else the ready song; a song without a key keeps the last one and says so */
  function padNow(): void {
    const p = model.pad;
    const songId = playing() ? model.transport.song_id : (itemAt(model.index)?.song_id ?? model.transport.song_id);
    if (p.key !== "follow") {
      p.now_key = padKeyOf(p.key) ?? p.key;
      p.problem = null;
      return;
    }
    const songKey = padKeyOf(songId ? songFor(songId)?.key ?? null : null);
    if (songKey) {
      p.now_key = songKey;
      p.problem = null;
    } else {
      p.problem = songId ? "The song has no key: the pad keeps the last key." : "No song: the pad keeps the last key.";
    }
  }

  /** selecting while playing only sets the NEXT item; a stopped transport loads it (CORE-API 5.2) */
  function selectIndex(i: number): void {
    const items = setlistState().items;
    if (i < 0 || i >= items.length) fail("out_of_range", "No such setlist item.");
    if (playing()) {
      const it = items[i]!;
      enqueue({ type: "next_item", index: i, item_id: it.id ?? "", song_id: it.song_id });
      return;
    }
    model.index = i;
    model.transport.index = i;
    model.transport.item_id = items[i]!.id ?? null;
    setSong(items[i]!.song_id);
    // the ready item's arrangement, and its first bar where it starts (player phase 5)
    setArrangement(items[i]!.song_id, items[i]!.arrangement_id);
    setPos(itemStartSample(items[i]));
  }
  const t = () => { model.transport.by = byName(); return model.transport; };
  /** when a fade out reaches silence */
  let fadeEnd = 0;
  /** what is left of a start's wait for its audio, in ms */
  let waitLeft = 0;
  /** the vamp waits for the section end before it leaves */
  let vampExit = false;
  /** when MIDI learn ends by itself */
  let learnEnd = 0;

  const leaderApi: LeaderApi = {
    async play(from) {
      stageGuard();
      if (playing()) fail("busy", "Already playing.");
      const tr = t();
      tr.state = "playing";
      waitLeft = opts.waitMs ?? 0;
      tr.waiting = waitLeft > 0;
      tr.queue = [];
      tr.repeat = null;
      model.transition = null;
      goNextAt = null;
      vampExit = false;
      fadeEnd = 0;
      setArrangement(tr.song_id ?? "", itemNow()?.arrangement_id);
      setPos(from ? section(from).start_sample : laid && laid.blocks.length > 0 ? laid.blocks[0]!.start : FIRST_DOWNBEAT);
      publish();
    },
    async cue(songId, from) {
      stageGuard();
      if (playing()) fail("busy", "Stop first.");
      if (!songFor(songId)) fail("not_found", `No song ${songId}.`);
      setSong(songId);
      setArrangement(songId, null);
      // a cued song is no setlist row (CORE-API 11, 2026-11-30)
      model.index = null;
      model.transport.index = null;
      model.transport.item_id = null;
      setPos(from ? section(from).start_sample : FIRST_DOWNBEAT);
      t();
      publish();
    },
    async stop(when, fadeMs) {
      stageGuard();
      const tr = t();
      // every form of stop ends a start that waits (CORE-API 11, 2026-11-30)
      if (when === "now" || tr.waiting) {
        tr.state = "stopped";
        tr.waiting = false;
        tr.queue = [];
        tr.repeat = null;
        model.transition = null;
        goNextAt = null;
        fadeEnd = 0;
      } else {
        needPlaying();
        if (when === "fade") {
          const ms = fadeMs ?? model.player.fade_ms;
          fadeEnd = Date.now() + ms;
          enqueue({ type: "fade_out", ms_left: ms });
        } else enqueue({ type: "stop", at_sample: when === "bar" ? nextBar() : sectionEnd() });
      }
      publish();
    },
    async jump(sectionId, at) {
      stageGuard();
      needPlaying();
      const s = section(sectionId);
      const tr = t();
      if (at === "now") {
        tr.repeat = null;
        setPos(s.start_sample);
      } else {
        // section_end: the end of the section that plays (in no section: the next section start, else the song's end)
        enqueue({ type: "jump", section_id: sectionId, at_sample: at === "section_end" ? sectionEnd() : s.start_sample });
      }
      publish();
    },
    // a block of the playing item's arrangement (CORE-API 11, 2026-11-30 player phase 5)
    async jumpBlock(blockId, at) {
      stageGuard();
      needPlaying();
      const b = laid?.blocks.find((x) => x.id === blockId) ?? fail("not_found", `No block ${blockId}.`);
      const tr = t();
      if (at === "now") {
        tr.repeat = null;
        setPos(b!.start);
      } else enqueue({ type: "jump", section_id: b!.section_id, at_sample: b!.start });
      publish();
    },
    // a crossfade to the next item now, at the next bar line (CORE-API 11, 2026-11-30 player phase 3)
    async goNext(fadeMs) {
      stageGuard();
      needPlaying();
      if (model.transition) fail("busy", "A transition is running.");
      const i = nextItemIndex();
      if (i === null) fail("not_found", "No next item.");
      const it = itemAt(i)!;
      goNextMs = fadeMs ?? model.player.fade_ms;
      goNextAt = nextBar();
      enqueue({ type: "go_next", item_id: it.id ?? "", song_id: it.song_id });
      publish();
    },
    // the click alone, stopped only (CORE-API 11, 2026-11-30 player phase 3)
    async setClick(on, bpm, beats) {
      stageGuard();
      if (bpm !== undefined && (bpm < 20 || bpm > 300)) fail("out_of_range", "The click's tempo is 20 to 300 bpm.");
      if (beats !== undefined && (beats < 2 || beats > 12)) fail("out_of_range", "The click is 2 to 12 beats to a bar.");
      const tr = t();
      if (on) {
        if (playing()) fail("busy", "The click runs when nothing plays.");
        model.click = { bpm: bpm ?? model.click.bpm, beats: beats ?? model.click.beats };
        tr.state = "click";
        tr.queue = [];
        tr.repeat = null;
      } else {
        if (tr.state !== "click") fail("not_playing", "The click is not on.");
        tr.state = "stopped";
      }
      publish();
    },
    // the pad (CORE-API 11, 2026-11-30 player phase 4)
    async setPad(change) {
      stageGuard();
      const p = model.pad;
      if (change.padId !== undefined && !model.pads.some((x) => x.id === change.padId)) fail("not_found", `No pad sound ${change.padId}.`);
      if (change.db !== undefined && change.db !== null && (change.db < -60 || change.db > 0)) fail("out_of_range", "The pad is up to 0 dB.");
      if (change.fadeMs !== undefined && (change.fadeMs < 500 || change.fadeMs > 15_000)) fail("out_of_range", "The pad fade is 0.5 to 15 s.");
      if (change.on !== undefined) p.on = change.on;
      if (change.padId !== undefined) p.pad_id = change.padId;
      if (change.key !== undefined) p.key = change.key;
      if (change.db !== undefined) p.db = change.db;
      if (change.fadeMs !== undefined) p.fade_ms = change.fadeMs;
      publish();
    },
    // the playhead moves at once and a queued jump, stop or fade out is dropped (CORE-API section 11)
    async seek(position) {
      stageGuard();
      needPlaying();
      const tr = t();
      tr.queue = [];
      tr.repeat = null;
      model.transition = null;
      goNextAt = null;
      fadeEnd = 0;
      setPos(Math.round(clamp(position, 0, songEnd())));
      publish();
    },
    // transport.seek by arrangement position (CORE-API 11, 2026-11-30 player phase 5)
    async seekArr(position) {
      stageGuard();
      needPlaying();
      if (!laid) fail("not_found", "No arrangement plays.");
      const tr = t();
      tr.queue = [];
      tr.repeat = null;
      model.transition = null;
      goNextAt = null;
      fadeEnd = 0;
      setPos(songPosOf(clamp(Math.round(position), 0, laid!.length)) ?? FIRST_DOWNBEAT);
      publish();
    },
    async loop(sectionId, on) {
      stageGuard();
      needPlaying();
      const tr = t();
      if (on) {
        tr.state = "looping";
        tr.repeat = { section_id: sectionId, mode: "keep", passes: 1 };
        setPos(section(sectionId).start_sample);
      } else {
        tr.state = "playing";
        tr.repeat = null;
      }
      publish();
    },
    // the waveform is a read: no stage guard, as in the contract (leader and engineer)
    async waveform(songId) {
      const song = songFor(songId) ?? fail("not_found", `No song ${songId}.`);
      return { length_samples: song!.length_samples, bins: 1000, peaks: peaksOf(songId, song!.length_samples, song!.sections) };
    },
    async vamp(on) {
      stageGuard();
      needPlaying();
      const tr = t();
      if (on) {
        tr.state = "vamping";
        tr.repeat = { section_id: tr.section_id ?? "", mode: "keep", passes: 1 };
        vampExit = false;
      } else {
        tr.repeat = { section_id: tr.section_id ?? "", mode: "keep", passes: 1 };
        vampExit = true;
        tr.state = "playing";
      }
      publish();
    },
    async repeat(mode, sectionId) {
      stageGuard();
      needPlaying();
      const tr = t();
      if (mode === "off") {
        tr.repeat = null;
        tr.state = "playing";
        vampExit = false;
        publish();
        return;
      }
      const id = sectionId ?? tr.section_id ?? fail("not_found", "No section is playing.");
      const s = section(id);
      if (id !== tr.section_id) setPos(s.start_sample);
      tr.repeat = { section_id: id, mode, passes: 1 };
      tr.state = mode === "keep" ? "looping" : "playing";
      publish();
    },
    async unfade() {
      stageGuard();
      needPlaying();
      const tr = t();
      if (!tr.queue.some((q) => q.type === "fade_out")) fail("not_playing", "The tracks are not fading out.");
      tr.queue = tr.queue.filter((q) => q.type !== "fade_out");
      fadeEnd = 0;
      publish();
    },
    async cancelQueued(queueId) {
      stageGuard();
      const tr = model.transport;
      const e = tr.queue.find((q) => q.id === queueId);
      if (!e) fail("not_found", "That has already happened.");
      if (e!.type === "fade_out") fail("busy", "A fade out cannot be cancelled: use Unfade.");
      if (e!.type === "go_next") goNextAt = null;
      dropQueued(queueId);
      publish();
    },
    async selectSetlistItem(setlistId, index) {
      stageGuard();
      if (!setlists.has(setlistId)) fail("not_found", "No such setlist.");
      model.setlistId = setlistId;
      selectIndex(index);
      t();
      publish();
    },
    async selectSetlistItemById(setlistId, itemId) {
      stageGuard();
      const l = setlists.get(setlistId) ?? fail("not_found", "No such setlist.");
      const i = l!.items.findIndex((it) => it.id === itemId);
      if (i < 0) fail("not_found", `No setlist item ${itemId}.`);
      model.setlistId = setlistId;
      selectIndex(i);
      t();
      publish();
    },
    async nextItem() { stageGuard(); selectIndex((model.index ?? -1) + 1); t(); publish(); },
    async prevItem() { stageGuard(); selectIndex((model.index ?? 1) - 1); t(); publish(); },
    async setGroupLevel(group, db) {
      stageGuard();
      if (!(group in model.group_levels)) fail("not_found", `No group ${group}.`);
      model.group_levels[group] = db === null ? null : Math.min(6, db);
      publish();
    },
    async setGroupMute(group, on) {
      stageGuard();
      if (!(group in model.group_mutes)) fail("not_found", `No group ${group}.`);
      model.group_mutes[group] = on;
      publish();
    },
    async sendMessage(to, text) { return sendMessage(to, text); },
  };

  /** the next item of the loaded list that can play, else null (CORE-API 11, 2026-11-30 player phase 3) */
  function nextItemIndex(): number | null {
    const at = (model.index ?? -1) + 1;
    const it = itemAt(at);
    return it && songFor(it.song_id) ? at : null;
  }
  /** the incoming item becomes the playing one, from its start, without a count-in (player phase 3) */
  function startTransition(i: number, kind: "crossfade" | "overlap", ms: number): void {
    const it = itemAt(i) ?? fail("not_found", "No next item.");
    const from = model.transport.song_id;
    model.transition = { kind, from_song_id: from ?? "", ms_left: ms };
    model.index = i;
    model.transport.index = i;
    model.transport.item_id = it!.id ?? null;
    model.transport.queue = model.transport.queue.filter((q) => q.type !== "next_item" && q.type !== "go_next");
    goNextAt = null;
    model.transport.repeat = null;
    vampExit = false;
    setSong(it!.song_id);
    setArrangement(it!.song_id, it!.arrangement_id);
    setPos(itemStartSample(it));
    model.transport.state = "playing";
  }

  function tick(): void {
    // MIDI learn ends by itself 30 s after it was switched on (CORE-API 11, 2026-11-30)
    if (model.midi.learning && Date.now() >= learnEnd) {
      model.midi.learning = false;
      publish();
    }
    const tr = model.transport;
    if (tr.state === "stopped" || tr.state === "click") return;
    if (tr.waiting) {
      // the same position, pushed again, until the audio is there
      waitLeft -= 250;
      tr.waiting = waitLeft > 0;
      publish();
      return;
    }
    const fade = tr.queue.find((q) => q.type === "fade_out");
    if (fade) {
      // the tracks fade out over the show's fade length, then the transport stops as after stop now
      if (Date.now() >= fadeEnd) {
        tr.state = "stopped";
        tr.queue = [];
        model.transition = null;
        goNextAt = null;
        fadeEnd = 0;
        publish();
      }
      return;
    }
    let pos = tr.position + 12000; // 250 ms
    const jump = tr.queue.find((q) => q.type === "jump");
    const stop = tr.queue.find((q) => q.type === "stop");
    const curBlock = blockAt(tr.position);
    const curSection = sectionAt(tr.position);
    const repeatId = curBlock?.section_id ?? curSection?.id;
    const repeatEnd = curBlock?.end ?? curSection?.end_sample;
    let jumped = false;
    // go_next: the crossfade starts on the bar line it waited for (player phase 3)
    const goEntry = tr.queue.find((q) => q.type === "go_next");
    if (goNextAt !== null && goEntry && pos >= goNextAt) {
      const i = nextItemIndex();
      if (i !== null) {
        startTransition(i, "crossfade", goNextMs);
        publish();
        return;
      }
      goNextAt = null;
    }
    if (jump && jump.at_sample <= pos) {
      pos = jump.at_sample;
      jumped = true;
      dropQueued(jump.id);
      tr.repeat = null; // a jump ends a repeat at the point it happens
      tr.state = "playing";
    } else if (stop && stop.at_sample <= pos) {
      pos = stop.at_sample;
      tr.state = "stopped";
      tr.queue = [];
      tr.repeat = null;
      model.transition = null;
      goNextAt = null;
    } else if (tr.repeat && repeatId && tr.repeat.section_id === repeatId && pos >= (repeatEnd ?? 0)) {
      // keep repeats the section, once plays it one more time and then goes on (passes 1 is the first pass)
      if (tr.repeat.mode === "keep" || tr.repeat.passes < 2) {
        pos = curBlock ? curBlock.start : curSection!.start_sample;
        tr.repeat = { ...tr.repeat, passes: tr.repeat.passes + 1 };
      } else {
        tr.repeat = null;
        tr.state = "playing";
      }
      if (vampExit) {
        tr.repeat = null;
        tr.state = "playing";
        vampExit = false;
      }
    } else {
      // an arrangement plays its blocks in order: a gap to the next block is a splice to its first bar (phase 5)
      if (!jumped && laid && curBlock && pos >= curBlock.end) {
        const i = laid.blocks.indexOf(curBlock);
        const next = laid.blocks[i + 1];
        pos = next ? next.start : curBlock.end;
      }
      // a crossfade or overlap starts on the bar line `transition_ms` before the item's end (phase 3)
      const it = itemNow();
      const kind = it?.transition;
      if (!model.transition && it && (kind === "crossfade" || kind === "overlap")) {
        const ni = nextItemIndex();
        if (ni !== null) {
          const ms = it.transition_ms ?? 5000;
          const startAt = Math.max(itemStartSample(it), barAtOrBefore(itemEndSample() - ms * 48));
          if (pos >= startAt) {
            startTransition(ni, kind, ms);
            publish();
            return;
          }
        }
      }
      if (pos >= itemEndSample()) {
        // the item ended: auto_next starts the next item, a crossfade/overlap already started it, click_on leaves
        // the click alone, else the transport stops and the next one is ready
        const ending = itemNow();
        const endingSong = tr.song_id;
        const q = tr.queue.find((e) => e.type === "next_item");
        const queued = q && q.type === "next_item" ? q.index : null;
        const after = model.index === null || model.index + 1 >= setlistState().items.length ? null : model.index + 1;
        const target = queued ?? after;
        const auto = ending?.transition === "auto_next";
        const clickOn = ending?.transition === "click_on";
        tr.queue = [];
        tr.repeat = null;
        model.transition = null;
        goNextAt = null;
        pos = FIRST_DOWNBEAT;
        if (target !== null) {
          const nextItem = itemAt(target)!;
          model.index = target;
          tr.index = target;
          tr.item_id = nextItem.id ?? null;
          setSong(nextItem.song_id);
          setArrangement(nextItem.song_id, nextItem.arrangement_id);
          pos = itemStartSample(nextItem);
        }
        if (clickOn) {
          const song = songFor(endingSong ?? "");
          const last = song?.tempo_map[song.tempo_map.length - 1];
          model.click = { bpm: last?.bpm ?? model.click.bpm, beats: last?.ts[0] ?? model.click.beats };
          tr.state = "click";
        } else if (target === null || !auto) tr.state = "stopped";
      }
    }
    // a running crossfade or overlap counts down, the incoming song playing underneath it
    if (model.transition) {
      model.transition.ms_left -= 250;
      if (model.transition.ms_left <= 0) model.transition = null;
    }
    setPos(pos);
    publish();
  }

  // ---- desk ----
  const mixFor = (id: string) => (deskGuard(), mixOf(id));
  const mus = (id: string) => model.musicians.find((m) => m.id === id) ?? fail("not_found", `No musician ${id}.`);
  const ok = async (f: () => void) => { deskGuard(); f(); publish(); };

  const deskApi: DeskApi = {
    async setMixSend(id, source, db) { return setSend(mixFor(id), source, db); },
    async setMixMute(id, source, on) { sendOf(mixFor(id), source).mute = on; publish(); },
    async setMixPan(id, source, pos) { return setPan(mixFor(id), source, pos); },
    async setMixMaster(id, db) { return setMaster(mixFor(id), db); },
    async setMixMe(id, sources) { patchMix(mixFor(id), (m) => { m.me = [...sources]; }); },
    async setMixTone(id, tone) { patchMix(mixFor(id), (m) => { m.tone = tone; }); },
    setMixDefault: (id) => ok(() => { defaults[mus(id).id] = structuredClone(model.mixes[id]); }),
    setFxSend: (input, fx, db) => ok(() => {
      const sends = model.fx_sends[String(input)] ?? fail("not_found", `No input ${input}.`);
      if (db !== null && (db < -60 || db > 6)) fail("out_of_range", "An effect send is up to +6 dB.");
      sends[fx] = db;
    }),
    setStrip: (input, moduleId, param, value) => ok(() => {
      const c = model.strips[String(input)] ?? fail("not_found", `No input ${input}.`);
      const item = (c.items as { module: { id: string; params: Record<string, unknown> } }[]).find((i) => i.module.id === moduleId);
      if (!item) fail("not_found", `No module ${moduleId}.`);
      if (!(param in item!.module.params)) fail("bad_message", `No parameter ${param}.`);
      item!.module.params[param] = value;
    }),
    setStripActivity: (input, moduleId, on) => ok(() => {
      const c = model.strips[String(input)] ?? fail("not_found", `No input ${input}.`);
      const item = (c.items as { module: { id: string; activity: string } }[]).find((i) => i.module.id === moduleId);
      if (!item) fail("not_found", `No module ${moduleId}.`);
      item!.module.activity = on ? "active" : "bypassed";
    }),
    setFx: (fx: FxName, param, value) => ok(() => {
      if (param === "flavor") model.fx[fx].flavor = String(value);
      else if (typeof value === "number") model.fx[fx].params[param] = value;
      else fail("bad_message", "Effect parameters are numbers.");
    }),
    async setRouting(patch) {
      deskGuard();
      const bad = patch.outputs.filter((o) => o.kind === "house" && (o.source === "click" || o.source === "guide"));
      if (bad.length > 0) {
        pendingConfirm = { token: `c-${nextConfirm++}`, patch };
        fail("needs_confirm", `${bad[0].source} goes to house output ${bad[0].out}`, { token: pendingConfirm.token, outputs: bad.map((o) => o.out) });
      }
      model.patch = structuredClone(patch);
      publish();
    },
    confirmRouting: (token) => ok(() => {
      if (!pendingConfirm || pendingConfirm.token !== token) fail("not_found", "No such confirm token.");
      const p = pendingConfirm!.patch;
      p.confirmed = p.outputs.filter((o) => o.kind === "house" && (o.source === "click" || o.source === "guide"))
        .map((o) => ({ out: o.out, source: o.source, at: new Date().toISOString() }));
      model.patch = structuredClone(p);
      pendingConfirm = null;
    }),
    setSafety: (c) => ok(() => {
      const key = c.musicianId ?? "default";
      if (c.musicianId) mus(c.musicianId);
      const cur = model.safety[key] ?? { ...model.safety.default };
      if (c.ceilingDb !== undefined) {
        if (c.ceilingDb < -12 || c.ceilingDb > 0) fail("out_of_range", "Ceiling is -12..0 dB.");
        cur.ceiling_db = c.ceilingDb;
        if (c.musicianId) model.mixes[c.musicianId].ceiling_db = c.ceilingDb;
      }
      if (c.safeStartDb !== undefined) cur.safe_start_db = clamp(c.safeStartDb, -40, 0);
      if (c.fadeInMs !== undefined) cur.fade_in_ms = clamp(c.fadeInMs, 500, 10000);
      model.safety[key] = cur;
    }),
    setHouseDelay: (ms) => ok(() => {
      if (ms < 0 || ms > 100) fail("out_of_range", "House delay is 0..100 ms.");
      model.patch.house_delay_ms = ms;
    }),
    // the desk's "Ears only": silent in the house, the level kept (CORE-API 11, 2026-11-30 player phase 0)
    setGroupMute(group, on) { return leaderApi.setGroupMute(group, on); },
    setPlayerFade: (ms) => ok(() => {
      if (ms < 500 || ms > 15_000) fail("out_of_range", "The fade is 0.5 to 15 s.");
      model.player.fade_ms = ms;
    }),
    // the spoken cues are saved state, off by default (CORE-API 11, 2026-11-30 player phase 5)
    setPlayerCues: (cues) => ok(() => {
      if (cues.db !== null && (cues.db < -60 || cues.db > 0)) fail("out_of_range", "The cues play up to 0 dB.");
      model.player.cues = { ...cues };
    }),
    // live stem levels, kept into the song and dropped again (CORE-API 11, 2026-11-30 player phase 4)
    setStem: (songId, stemId, change) => ok(() => {
      const stem = stemOf(songId, stemId);
      if (change.db !== undefined && change.db !== null && (change.db < -60 || change.db > 10)) {
        fail("out_of_range", "A stem is up to +10 dB.");
      }
      const cur = liveStem(songId, stemId);
      const next = { db: change.db === undefined ? cur.db : change.db ?? stem.default_db, mute: change.mute ?? cur.mute };
      model.stem_levels[songId] = { ...model.stem_levels[songId], [stemId]: next };
    }),
    keepStems: (songId) => ok(() => {
      if (!songFor(songId)) fail("not_found", `No song ${songId}.`);
      const live = model.stem_levels[songId];
      if (live) model.stem_saves[songId] = { ...model.stem_saves[songId], ...structuredClone(live) };
      delete model.stem_levels[songId];
    }),
    resetStems: (songId) => ok(() => {
      if (!songFor(songId)) fail("not_found", `No song ${songId}.`);
      delete model.stem_levels[songId];
    }),
    setPad: (change) => leaderApi.setPad(change),
    setMidiLearn: (on) => ok(() => {
      model.midi.learning = on;
      learnEnd = on ? Date.now() + LEARN_MS : 0;
    }),
    onMidiInput(cb) { midiCbs.add(cb); return () => midiCbs.delete(cb); },
    fadeAllEars: () => ok(() => { model.ears_faded = true; }),
    unfadeAllEars: () => ok(() => { model.ears_faded = false; }),
    setSolo: (source, musicianId, _on) => ok(() => {
      if (source === "house" && musicianId !== null) fail("bad_message", "house takes no musician_id");
      // a stem solo is the stem of the playing song on the listen bus only (CORE-API 11, 2026-11-30 player phase 4)
      if (source.startsWith("stem:") && musicianId !== null) fail("bad_message", "A stem solo takes no musician_id");
      if (source.startsWith("stem:")) stemOf(model.transport.song_id ?? "", source.slice(5));
    }),
    setStageLock: (on) => ok(() => {
      model.stage_locked = on;
      // the stage lock ends MIDI learn (CORE-API 11, 2026-11-30)
      if (on) { model.midi.learning = false; learnEnd = 0; }
    }),
    async addMusician(name, r) {
      deskGuard();
      let id = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "musician";
      while (model.musicians.some((m) => m.id === id)) id += "-2";
      model.musicians.push({ id, name, role: r ?? "musician", joined: false });
      model.mixes[id] = { ...mkMix([]), me: [] };
      defaults[id] = structuredClone(model.mixes[id]);
      publish();
      return { musician_id: id };
    },
    renameMusician: (id, name) => ok(() => { mus(id).name = name; }),
    removeMusician: (id) => ok(() => {
      mus(id);
      model.musicians = model.musicians.filter((m) => m.id !== id);
      delete model.mixes[id];
      delete defaults[id];
    }),
    setMusicianRole: (id, r) => ok(() => { mus(id).role = r; }),
    releaseMusician: (id) => ok(() => { mus(id).joined = false; }),
    setPins: () => ok(() => {}),
    setBandPassword: (p) => ok(() => { bandPassword = p; }),
    setJoinHost: (host) => ok(() => { joinHost = host; }),
    getSong: async (id) => {
      deskGuard();
      return songFor(id) ?? fail("not_found", "No such song.");
    },
    getSetlist: async (id) => {
      deskGuard();
      const hit = setlists.get(id);
      if (!hit) fail("not_found", "No such setlist.");
      return structuredClone(hit!);
    },
    selectDevice: (device: Device) => ok(() => { model.patch.device = device; }),
    async importSong(path) {
      deskGuard();
      if (!path) fail("not_found", "No such folder.");
      const leaf = path.replace(/\.zip$/, "").slice(path.lastIndexOf("/") + 1);
      const song = sampleSong(leaf.toLowerCase().replace(/[^a-z0-9]+/g, "-"), leaf);
      song.source = { kind: "import", from: path, imported_at: "2026-11-27" };
      if (leaf === "Needs Roles") song.stems = song.stems.map((s) => (s.id === "pad" ? { ...s, role: null, group: null, house: false } : s));
      return { song, warnings: ["Mock: a sample song is returned for any path."] };
    },
    onImportProgress: () => () => {},
    async deleteSong(id) {
      deskGuard();
      const hit = songList.find((s) => s.id === id);
      if (!hit) fail("not_found", "No such song.");
      if (model.transport.song_id === id && playing()) fail("busy", `${hit!.title} is playing: stop it first.`);
      if (model.setlistId && setlists.get(model.setlistId)?.items.some((it) => it.song_id === id)) fail("busy", `${hit!.title} is in the loaded setlist: take it out or load another setlist first.`);
      songList.splice(songList.indexOf(hit!), 1);
      for (const [from, sid] of savedFrom) if (sid === id) savedFrom.delete(from);
      const changed: string[] = [];
      for (const l of setlists.values()) {
        if (l.items.some((it) => it.song_id === id)) { l.items = l.items.filter((it) => it.song_id !== id); changed.push(l.name); }
      }
      publish();
      return { setlists: changed };
    },
    async browseLibrary(path) {
      deskGuard();
      const root = model.library_path;
      if (path == null) return { path: null, parent: null, entries: [{ name: root, path: root, kind: "folder" as const, stems: 0, song_id: null }] };
      const tree: Record<string, { name: string; kind: "folder" | "zip"; stems: number }[]> = {
        [root]: [{ name: "Sample song", kind: "folder", stems: 8 }, { name: "Needs Roles", kind: "folder", stems: 8 }, { name: "Christmas set", kind: "folder", stems: 0 }, { name: "old-tracks.zip", kind: "zip", stems: 0 }],
        [root + "/Christmas set"]: [{ name: "Joy to the World", kind: "folder", stems: 9 }, { name: "Silent Night", kind: "folder", stems: 4 }],
      };
      const entries = tree[path];
      if (!entries) fail("not_allowed", "That folder is outside the import folders.");
      return { path, parent: path === root ? null : root, entries: entries!.map((e) => ({ ...e, path: path + "/" + e.name, song_id: savedFrom.get(path + "/" + e.name) ?? null })) };
    },
    setImportRoots: (roots) => ok(() => { if (roots.some((r) => !r)) fail("not_found", "No such folder."); }),
    // a copy in another key or tempo is a normal song; the original never changes (CORE-API 11, 2026-11-30 phase 6)
    async renderCopy(songId, semitones, tempoPct) {
      deskGuard();
      const orig = songFor(songId) ?? fail("not_found", `No song ${songId}.`);
      if (!Number.isInteger(semitones) || semitones < -6 || semitones > 6) fail("out_of_range", "A copy moves -6 to +6 semitones.");
      if (tempoPct < 75 || tempoPct > 125) fail("out_of_range", "A copy runs at 75 to 125 percent.");
      if (semitones === 0 && tempoPct === 100) fail("out_of_range", "A copy changes the key or the tempo.");
      const key = orig!.key ? shiftKey(orig!.key, semitones) : null;
      const bpm = Math.round(orig!.tempo_map[0]!.bpm * (tempoPct / 100));
      const id = `${songId}-${String(semitones).replace("-", "m")}-${tempoPct}`;
      const copy: Song = {
        ...structuredClone(orig!), id,
        title: `${orig!.title} (${key ?? "same key"}, ${bpm} bpm)`,
        key, length_samples: Math.round(orig!.length_samples * (100 / tempoPct)),
        tempo_map: orig!.tempo_map.map((t) => ({ ...t, bpm: Math.round(t.bpm * (tempoPct / 100)), at_sample: Math.round(t.at_sample * (100 / tempoPct)) })),
        sections: orig!.sections.map((s) => ({ ...s, start_sample: Math.round(s.start_sample * (100 / tempoPct)), end_sample: Math.round(s.end_sample * (100 / tempoPct)) })),
        source: { kind: "import", from: orig!.source.from, imported_at: new Date().toISOString().slice(0, 10) },
      };
      songList.push({ id, title: copy.title });
      publish();
      return { song_id: id };
    },
    renderCancel: () => ok(() => {}),
    saveSong: async (song) => {
      deskGuard();
      if (song.stems.some((s) => s.role === null)) fail("needs_review", "Every stem needs a role.");
      if (song.source.from) savedFrom.set(song.source.from, song.id);
      if (!songList.some((s) => s.id === song.id)) { songList.push({ id: song.id, title: song.title }); publish(); }
    },
    saveSetlist: async (s) => {
      deskGuard();
      const saved = withIds(structuredClone(s));
      setlists.set(saved.id, saved);
      // the loaded list follows the save: the playing or ready item is found again by id (CORE-API 11, 2026-11-30)
      if (model.setlistId === saved.id) {
        const i = refindIndex(saved.items, model.transport.item_id, model.index);
        model.index = i;
        model.transport.index = i;
        model.transport.item_id = i === null ? null : saved.items[i]?.id ?? null;
        if (!playing() && i !== null) setSong(saved.items[i]!.song_id);
      }
      publish();
      return saved;
    },
    deleteSetlist: (id) => ok(() => {
      if (!setlists.delete(id)) fail("not_found", "No such setlist.");
      if (model.setlistId === id) { model.setlistId = null; model.index = null; }
    }),
    setLibraryPath: (path) => ok(() => { if (!path) fail("not_found", "No such folder."); model.library_path = path; }),
    setLibraryGroups: (groups) => ok(() => {
      const used = new Set(sampleSong("x", "x").stems.map((s) => s.group));
      const gone = model.groups.find((g) => used.has(g.id) && !groups.some((n) => n.id === g.id));
      if (gone) fail("busy", `Group ${gone.id} is in use.`);
      model.groups = structuredClone(groups);
    }),
    setMidi: (c) => ok(() => {
      if (c.inPort !== undefined) model.midi.in_port = c.inPort;
      if (c.outPort !== undefined) model.midi.out_port = c.outPort;
      if (c.map !== undefined) model.midi.map = structuredClone(c.map);
    }),
  };

  // ---- player ----
  let pState: PlayerState = "idle";
  let pTimer: ReturnType<typeof setInterval> | null = null;
  const pStateCbs = new Set<(s: PlayerState) => void>();
  const pStatsCbs = new Set<(s: PlayerStats) => void>();
  const setP = (s: PlayerState) => { pState = s; for (const cb of pStateCbs) cb(s); };
  let underruns = 0;
  /** the audio path this mock phone uses (CORE-API 11, 2026-11-28) */
  let pTransport: AudioTransport = "websocket";
  const player: Player & { unlock(): void; audioPath(): AudioTransport; setAudioPath(p: AudioTransport): void } = {
    async connect(_url, musicianId) { await core.open(); await core.join(musicianId); },
    unlock() {},
    async start() {
      if (pState !== "idle") return;
      setP("connecting");
      await new Promise((r) => setTimeout(r, 250));
      setP("playing");
      pTimer = setInterval(() => {
        const mode = joinedId ? model.mixes[joinedId].buffer : "balanced";
        const target = TARGET_MS[mode];
        if (Math.random() < 0.05) underruns++;
        const s: PlayerStats = {
          buffer_ms: target + (Math.random() - 0.5) * 6, target_ms: target, underruns, late: 0, lost: 0, played: 375,
          rtt_ms: 4 + Math.random() * 6, latency_ms: 20 + target * 0.4 + Math.random() * 3, output_latency_ms: 12,
          transport: pTransport,
        };
        for (const cb of pStatsCbs) cb(s);
      }, 1000);
    },
    stop() {
      if (pTimer) clearInterval(pTimer);
      pTimer = null;
      setP("idle");
    },
    setBuffer(mode: BufferMode) { if (joinedId) { model.mixes[joinedId].buffer = mode; publish(); } },
    audioPath: () => pTransport,
    setAudioPath(p: AudioTransport) { pTransport = p; },
    onState(cb) { pStateCbs.add(cb); return () => pStateCbs.delete(cb); },
    onStats(cb) { pStatsCbs.add(cb); return () => pStatsCbs.delete(cb); },
  };

  // ---- Core ----
  function startTimers(): void {
    if (opened) return;
    opened = true;
    timers.push(setInterval(tick, 250));
    timers.push(setInterval(() => {
      if (meterCbs.size === 0) return;
      const lvl = () => (playing() ? Math.round((-50 + Math.random() * 45) * 10) / 10 : null);
      const m: Meters = joinedId && role !== "engineer"
        ? { sources: Object.fromEntries(SOURCES.map((s) => [s, lvl()])), mix: [lvl(), lvl()] }
        : {
            inputs: Object.fromEntries(CHANNELS.map((_, i) => [String(i + 1), lvl()])),
            groups: Object.fromEntries(GROUPS.map((g) => [g.id, lvl()])),
            // before the house level and mute: what the ears hear (CORE-API 11, 2026-11-30 player phase 0)
            group_sources: Object.fromEntries(GROUPS.map((g) => [g.id, lvl()])),
            mixes: Object.fromEntries(model.musicians.map((x) => [x.id, [lvl(), lvl()] as [number | null, number | null]])),
            limiter_gr: Object.fromEntries(model.musicians.map((x) => [x.id, 0])),
            // each stem of the playing song after its level (CORE-API 11, 2026-11-30 player phase 4)
            stems: Object.fromEntries(sectionsOf(model.transport.song_id).length >= 0
              ? (songFor(model.transport.song_id ?? "")?.stems ?? []).map((s) => [s.id, lvl()])
              : []),
          };
      for (const cb of meterCbs) cb(m);
    }, 100));
    timers.push(setInterval(() => {
      if (statsCbs.size === 0) return;
      const phones: PhoneStats[] = model.musicians.filter((x) => x.joined).map((x, i) => ({
        musician_id: x.id, buffer_ms: TARGET_MS[model.mixes[x.id].buffer], underruns: i === 2 ? 2 : 0, lost: 0,
        rtt_ms: 5 + i * 3, output_latency_ms: 14 + i, latency_ms: 20 + TARGET_MS[model.mixes[x.id].buffer] * 0.4 + i, last_seen: Date.now(),
        transport: pTransport,
      }));
      for (const cb of statsCbs) cb(phones);
    }, 1000));
  }

  const core: MockCore = {
    mock: true,
    mix: mixApi, leader: leaderApi, desk: deskApi, player,
    async open() {
      startTimers();
      if (status !== "open") {
        // the desk (loaded from the PC) is the engineer; a phone page picks a musician with join()
        role = role ?? "engineer";
        setStatus("open");
        publish();
      }
      return welcome();
    },
    async join(id) {
      await core.open();
      const m = mus(id);
      m.joined = true;
      joinedId = id;
      role = m.role === "leader" ? "leader" : "musician";
      publish();
    },
    /** `leave`: the seat is free at once and the page goes back to picking a name */
    async leave() {
      const id = joinedId ?? fail("not_allowed", "Join a musician entry first.");
      mus(id).joined = false;
      joinedId = null;
      role = null;
      publish();
    },
    async pin(r, pin) {
      if (pin !== "123456") fail("pin_wrong", "Wrong PIN (the mock accepts 123456).");
      role = r;
      publish();
      return welcome();
    },
    async refreshWelcome() { return welcome(); },
    getBandPassword: () => phonePassword,
    setBandPassword: (p) => { phonePassword = p; },
    getWelcome: () => (opened ? welcome() : null),
    getRole: () => role,
    getState: () => snapshot,
    onState(cb) { stateCbs.add(cb); return () => stateCbs.delete(cb); },
    onAlert(cb) { alertCbs.add(cb); return () => alertCbs.delete(cb); },
    onMeters(cb) { meterCbs.add(cb); return () => meterCbs.delete(cb); },
    /** message.seen: an old or unknown id is ignored with ok, as the server does */
    async messageSeen(messageId) {
      const me = mus(joinedId ?? fail("not_allowed", "Join a musician entry first."));
      if (!sentMessages.includes(messageId)) return;
      for (const cb of seenCbs) cb({ v: 1, type: "message_seen", message_id: messageId, musician_id: me.id });
    },
    onMessage(cb) { messageCbs.add(cb); return () => messageCbs.delete(cb); },
    onMessageSeen(cb) { seenCbs.add(cb); return () => seenCbs.delete(cb); },
    onPhoneStats(cb) { statsCbs.add(cb); return () => statsCbs.delete(cb); },
    onConnection(cb) { connCbs.add(cb); return () => connCbs.delete(cb); },
    getConnection: () => status,
    close() { core.dispose(); },
    dispose() {
      for (const x of timers) clearInterval(x);
      timers.length = 0;
      opened = false;
      player.stop();
      setStatus("closed");
    },
    pushMessage(m) { for (const cb of messageCbs) cb(m); },
    pushMessageSeen(m) { for (const cb of seenCbs) cb({ v: 1, type: "message_seen", ...m }); },
    pushMidiInput(m) { for (const cb of midiCbs) cb(m); },
  };
  return core;
}
