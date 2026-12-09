// In-memory stand-in for the engine, used by the desk tests and by ?mock=1 until lane B4's client is wired in.
// It enforces the contract rules the desk depends on: routing confirms (ROUTING section 2) and needs_review on save.

import type { DeskApiX, DeskBackend, DeskSnapshot, EngineerMeters } from "./backend";
import { ApiError } from "./backend";
import type {
  BrowseEntry, CatalogSong, ChainDocument, ImportProgress, DeviceInfo, EngineerState, MessageSeenPush, MidiInput, Mix, MusicianInfo, Patch, PatchOutput,
  DeviceStatus, PadSound, PadState, PhoneStats, Setlist, Song, StopWhen, Transport,
} from "../core/protocol";
import { WINDOWS_DEFAULT } from "../core/protocol";
import { blockSpans, placeBlocks } from "../core/waveform";

export interface FakeCall { fn: string; args: unknown[] }
export interface FakeDesk {
  backend: DeskBackend;
  calls: FakeCall[];
  callsOf(fn: string): FakeCall[];
  setPhones(phones: PhoneStats[]): void;
  setTransport(t: Partial<Transport>): void;
  /** the engine's connection, as the socket reports it: false shows the "Lost the engine" state */
  setConnected(on: boolean): void;
  /** a `meters` push, as the engine sends it 15 times a second */
  emitMeters(m: EngineerMeters): void;
  /** pushes an `import` progress message, as the engine does while song.import runs */
  /** pushes an `import` progress message, as the engine does while song.import runs */
  emitImport(p: ImportProgress): void;
  /** a `message_seen` push, as the engine sends it to the socket that sent the message */
  emitMessageSeen(m: { message_id: string; musician_id: string }): void;
  /** a `midi.input` push, as the engine sends it to the engineers while MIDI learn is on */
  emitMidiInput(m: MidiInput): void;
  /** changes the pad's state and pushes it, as `pad.set` does */
  setPadState(p: Partial<PadState>): void;
  /** makes song.import wait (as a real import does) until the returned function is called */
  holdImport(): () => void;
  /** the same for song.render_copy, so a copy's progress can be watched (player phase 6) */
  holdCopy(): () => void;
}

/** the folders the fake's library.browse knows: the Music folder and the library */
const MUSIC = "C:/Users/sample/Music";
const TREE: Record<string, Omit<BrowseEntry, "song_id">[]> = {
  [MUSIC]: [
    { name: "Christmas set", path: MUSIC + "/Christmas set", kind: "folder", stems: 0 },
    { name: "New Song", path: MUSIC + "/New Song", kind: "folder", stems: 3 },
    { name: "old-tracks.zip", path: MUSIC + "/old-tracks.zip", kind: "zip", stems: 0 },
  ],
  [MUSIC + "/Christmas set"]: [
    { name: "Joy to the World", path: MUSIC + "/Christmas set/Joy to the World", kind: "folder", stems: 9 },
    { name: "Silent Night", path: MUSIC + "/Christmas set/Silent Night", kind: "folder", stems: 4 },
    { name: "Joy to the World.zip", path: MUSIC + "/Christmas set/Joy to the World.zip", kind: "zip", stems: 0 }, // the download next to its unpacked folder: one song
    { name: "Archive", path: MUSIC + "/Christmas set/Archive", kind: "folder", stems: 0 }, // songs two folders down are not looked for
  ],
  [MUSIC + "/Christmas set/Joy to the World"]: [],
  [MUSIC + "/Christmas set/Silent Night"]: [],
  [MUSIC + "/Christmas set/Archive"]: [{ name: "Hidden Song", path: MUSIC + "/Christmas set/Archive/Hidden Song", kind: "folder", stems: 3 }],
  [MUSIC + "/New Song"]: [],
};

const INPUTS: [number, string, string, boolean][] = [
  [1, "Kick", "drums", false], [2, "Snare", "drums", false], [3, "Hi-hat", "drums", false], [4, "Toms", "drums", false],
  [5, "Overheads", "drums", true], [7, "Bass DI", "bass", false], [8, "Electric Gtr", "guitar", false],
  [9, "Acoustic Gtr", "guitar", false], [10, "Keys", "keys", true], [12, "Lead Vox", "vocals", false],
  [13, "BGV 1", "vocals", false], [14, "BGV 2", "vocals", false], [15, "Pastor mic", "other", false],
  [16, "Talkback", "other", false],
];
const GROUPS = [
  ["drums", "Drums"], ["percussion", "Percussion"], ["bass", "Bass"], ["keys", "Keys"], ["guitars", "Guitars"],
  ["bgv", "Backing vocals"], ["pads", "Pads and FX"], ["other", "Other"],
].map(([id, name]) => ({ id, name }));
/** the twelve keys a pad sound has a WAV for (CORE-API 11, 2026-11-30 player phase 4) */
const PAD_KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];

const mod = (id: string, type: string, params: Record<string, number>, activity = "active") => ({
  kind: "module",
  module: { id, type_id: type, type_version: 1, flavor: null, source: { kind: "internal" }, activity, stereo: "linked", params },
});
const chain = (): ChainDocument => ({
  schema: 1, name: "strip", profile: "live", path: "insert",
  items: [
    mod("trim", "trim", { gain_db: 0, invert: 0 }),
    mod("cut", "cut", { hp_hz: 90, hp_slope: 18, lp_hz: 18000, lp_slope: 0 }),
    mod("gate", "gate", { mode: 0, threshold_db: -40, hysteresis_db: 4, range_db: 40, attack_ms: 1, hold_ms: 50, release_ms: 200 }, "bypass"),
    mod("eq", "eq", { b1_on: 1, b1_type: 1, b1_freq_hz: 100, b1_gain_db: 0, b1_q: 0.7, b2_on: 1, b2_type: 0, b2_freq_hz: 500, b2_gain_db: 0, b2_q: 1, output_db: 0 }, "bypass"),
    mod("comp", "compressor", { threshold_db: -18, ratio: 3, knee_db: 6, attack_ms: 10, release_ms: 120, makeup_db: 0 }, "bypass"),
  ],
  fx_send: { reverb: null, delay: null },
});

const mixFor = (): Mix => {
  const sends: Mix["sends"] = {};
  for (const [n] of INPUTS) sends["in:" + n] = { db: -10, mute: false, pan: 0 };
  for (const g of GROUPS) sends["grp:" + g.id] = { db: -6, mute: false, pan: 0 };
  sends.click = { db: -6, mute: false, pan: 0 };
  sends.guide = { db: -6, mute: false, pan: 0 };
  sends["fx:reverb"] = { db: -20, mute: false, pan: 0 };
  sends["fx:delay"] = { db: -30, mute: false, pan: 0 };
  return { sends, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "balanced" };
};

const blockLength = (s: Song, b: NonNullable<Song["arrangements"]>[number]["blocks"][number]): number => {
  const sec = s.sections.find((x) => x.id === b.section_id);
  if (!sec) return 0;
  const start = Math.max(sec.start_sample, 48000 + ((b.from_bar ?? 1) - 1) * BAR);
  const end = Math.min(sec.end_sample, b.to_bar === undefined ? sec.end_sample : 48000 + b.to_bar * BAR);
  return Math.max(0, end - start);
};
const toCatalog = (s: Song): CatalogSong => ({
  id: s.id, title: s.title, artist: s.artist, key: s.key, bpm: s.tempo_map[0]?.bpm ?? 0, length_samples: s.length_samples,
  sections: s.sections.map((x) => ({ ...x })),
  ...(s.arrangements ? { arrangements: s.arrangements.map((a) => ({
    id: a.id, name: a.name, blocks: a.blocks.map((b) => ({ id: b.id, section_id: b.section_id, length_samples: blockLength(s, b) })),
  })) } : {}),
});

const DEVICE_LIST: DeviceInfo[] = [
  // first when the PC has a default output (CORE-API 11, 2026-11-30): practice at this PC, output only
  { driver: "wasapi", name: WINDOWS_DEFAULT, inputs: 0, outputs: 2, rates: [44100, 48000], exclusive: "shared_only" },
  { driver: "asio", name: "X-USB ASIO Driver (sample)", inputs: 18, outputs: 18, rates: [44100, 48000], exclusive: "driver" },
  { driver: "wasapi", name: "Speakers (sample)", inputs: 0, outputs: 2, rates: [48000], exclusive: "shared_only" },
  { driver: "asio", name: "FlexASIO", inputs: 2, outputs: 2, rates: [48000], exclusive: "settable" },
];

const song = (over: Partial<Song> & Pick<Song, "id" | "title">): Song => ({
  schema: 1, artist: "Sample data", key: "G", sample_rate: 48000, length_samples: 8400000, first_downbeat_sample: 48000,
  tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] }],
  stems: [
    STEM("click", "Click Track", 1, "click", null, 0, 0, false), STEM("guide", "Guide", 1, "guide", null, 0, 0, false),
    STEM("drums", "Drums", 2, "drums", "drums", 0, 0, true), STEM("percussion", "Percussion", 1, "percussion", "percussion", -3, 0, true),
    STEM("bass", "Bass", 1, "bass", "bass", -2, 0, true),
    STEM("keys-1", "Keys 1", 2, "keys", "keys", -3, 0, true), STEM("keys-2", "Keys 2", 2, "keys", "keys", -5, 0, true),
    STEM("eg", "Electric Gtr", 1, "guitar", "guitars", -4, -0.3, true), STEM("ag", "Acoustic Gtr", 1, "guitar", "guitars", -4, 0.3, true),
    STEM("lead-vox", "Lead Vox", 1, "vocals", "bgv", -3, 0, true), STEM("bgv-1", "BGV 1", 2, "vocals", "bgv", -6, 0, true),
    STEM("bgv-2", "BGV 2", 2, "vocals", "bgv", -6, 0, true),
    STEM("pad", "Pad", 2, "pad", "pads", -8, 0, true), STEM("fx", "FX", 2, "fx", "pads", -10, 0, true),
  ],
  sections: [
    { id: "intro", kind: "intro", label: "Intro", start_sample: 48000, end_sample: 688000 },
    { id: "verse-1", kind: "verse", label: "Verse 1", start_sample: 688000, end_sample: 1968000 },
    { id: "chorus-1", kind: "chorus", label: "Chorus 1", start_sample: 1968000, end_sample: 3248000 },
  ],
  midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
  ...over,
});

const BAR = 160_000; // 4 beats at 72 bpm, 48 kHz
const SONG1_END = 14_592_000; // 5:04

const STEM = (id: string, name: string, channels: 1 | 2, role: Song["stems"][number]["role"], group: string | null, db: number, pan: number, house: boolean) =>
  ({ id, file: name + ".wav", name, channels, role, group, default_db: db, pan, house });

/** sections laid back to back on the bar grid: [id, kind, label, bars] */
function lay(rows: [string, Song["sections"][number]["kind"], string, number][]): Song["sections"] {
  let bar = 1;
  return rows.map(([id, kind, label, bars]) => {
    const start_sample = 48000 + (bar - 1) * BAR;
    bar += bars;
    return { id, kind, label, start_sample, end_sample: 48000 + (bar - 1) * BAR };
  });
}

/** the two arrangements the sample song carries (CORE-API 11, 2026-11-30 player phase 5) */
const sampleArrangements = (sections: Song["sections"]): Song["arrangements"] => [
  { id: "short", name: "Sunday short", blocks: [sections[0]!, sections[1]!, sections[3]!].map((s, i) => ({ id: ["b-intro", "b-verse", "b-chorus"][i]!, section_id: s.id })) },
  { id: "full", name: "The whole song", blocks: sections.map((s, i) => ({ id: `b-${i + 1}`, section_id: s.id })) },
];

const SONG1_SECTIONS: Song["sections"] = lay([
    ["intro", "intro", "Intro", 5], ["verse-1", "verse", "Verse 1", 6], ["pre-chorus-1", "pre_chorus", "Pre-chorus", 4],
    ["chorus-1", "chorus", "Chorus 1", 6], ["verse-2", "verse", "Verse 2", 8], ["pre-chorus-2", "pre_chorus", "Pre-chorus", 4],
    ["chorus-2", "chorus", "Chorus 2", 8], ["interlude", "interlude", "Interlude", 4], ["bridge-1", "bridge", "Bridge", 6],
    ["bridge-2", "bridge", "Bridge 2", 6], ["chorus-3", "chorus", "Chorus 3", 8], ["tag", "tag", "Tag", 4],
    ["outro", "outro", "Outro", 5], ["prayer", "custom", "Prayer", 15],
  ]); // the last second and a half is the outro tail: no section there

/** each section kind's place in the song, as the peak it draws round */
const KIND_LEVEL: Record<Song["sections"][number]["kind"], number> = {
  intro: 105, verse: 170, pre_chorus: 195, chorus: 232, bridge: 185, interlude: 140, tag: 205, vamp: 165, outro: 120, custom: 80,
};

/** a made-up waveform (1000 peaks 0..255): the sections' levels, a swell inside each, and moment-to-moment movement */
function peaksOf(id: string, length: number, sections: Song["sections"]): number[] {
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

const bpmOf = (bpm: number): Song["tempo_map"] => [{ at_sample: 48000, bpm, ts: [4, 4] }];

/** the six songs of the sample setlist (made-up titles beside the two the tests name) */
const SAMPLE_SONGS = (): Song[] => [
  song({ id: "gentle-hill", title: "Gentle Hill", length_samples: SONG1_END, sections: SONG1_SECTIONS.map((x) => ({ ...x })), arrangements: sampleArrangements(SONG1_SECTIONS) }),
  song({ id: "paper-boats", title: "Paper Boats", key: "A", tempo_map: bpmOf(76), sections: lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8],
    ["bridge", "bridge", "Bridge", 4], ["outro", "outro", "Outro", 4],
  ]) }),
  song({ id: "morning-light", title: "Morning Light", key: "D", tempo_map: bpmOf(78), sections: lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8],
    ["verse-2", "verse", "Verse 2", 8], ["chorus-2", "chorus", "Chorus", 8], ["bridge", "bridge", "Bridge", 4], ["outro", "outro", "Outro", 4],
  ]) }),
  song({ id: "steady-river", title: "Steady River", key: "A", tempo_map: bpmOf(84), sections: lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 4], ["chorus-1", "chorus", "Chorus", 4],
    ["verse-2", "verse", "Verse 2", 4], ["chorus-2", "chorus", "Chorus", 4], ["tag", "tag", "Tag", 2],
  ]) }),
  // no sections and no key: an older import whose tempo is only a guess
  song({ id: "quiet-harbor", title: "Quiet Harbor", key: null, length_samples: 12_096_000, sections: [] }),
  song({ id: "all-my-days", title: "All My Days", key: "Bb", tempo_map: bpmOf(68), sections: lay([
    ["intro", "intro", "Intro", 2], ["verse-1", "verse", "Verse 1", 6], ["chorus-1", "chorus", "Chorus", 6],
    ["verse-2", "verse", "Verse 2", 6], ["chorus-2", "chorus", "Chorus", 6], ["outro", "outro", "Outro", 4],
  ]) }),
  // in the library, not in the setlist: a song the desk may delete (the setlist's own rows stay)
  song({ id: "open-hands", title: "Open Hands", key: "E", tempo_map: bpmOf(96), sections: lay([
    ["intro", "intro", "Intro", 4], ["verse-1", "verse", "Verse 1", 8], ["chorus-1", "chorus", "Chorus", 8],
    ["bridge", "bridge", "Bridge", 4], ["chorus-2", "chorus", "Chorus", 8], ["outro", "outro", "Outro", 4],
  ]) }),
];

/** stress data for the mock page (?stress=1): a song of 30 sections and 25 stems with 40-character Spanish names, 60 setlist
 * rows and 12 musicians, so every list is judged with real rows (not cloned ones) */
const STRESS_MUSICIANS: MusicianInfo[] = [
  "Maria Fernanda de la Santisima Trinidad", "Jose Antonio", "Bartholomew Featherstonehaugh", "Ana", "Guadalupe Concepcion Hernandez", "Li",
  "Sebastian", "Wolfeschlegelsteinhausen", "Noemi", "Juan Pablo Montoya Restrepo", "Rut", "Christopher-Alexander",
].map((name, i) => ({ id: "m" + (i + 1), name, role: i === 0 ? "leader" as const : "musician" as const, joined: i % 4 !== 3 }));
function stressSongs(): Song[] {
  const kinds: [Song["sections"][number]["kind"], string, number][] = [
    ["intro", "Introduccion instrumental", 4], ["verse", "Verso", 8], ["pre_chorus", "Pre-coro", 4], ["chorus", "Coro", 8],
    ["interlude", "Interludio", 2], ["bridge", "Puente", 6], ["vamp", "Vamp", 4], ["tag", "Tag", 2], ["custom", "Oracion y lectura", 6],
  ];
  const rows: [string, Song["sections"][number]["kind"], string, number][] = [];
  for (let i = 0; i < 29; i++) { const [kind, label, bars] = kinds[i % kinds.length]!; rows.push(["s" + (i + 1), kind, i < kinds.length ? label : label + " " + (Math.floor(i / kinds.length) + 1), bars]); }
  rows.push(["s30", "outro", "Final con todos cantando a capela", 6]);
  const sections = lay(rows);
  const names: [string, Song["stems"][number]["role"], string][] = [
    ["Bombo", "drums", "drums"], ["Caja", "drums", "drums"], ["Hi-hat", "drums", "drums"], ["Toms", "drums", "drums"], ["Aereos", "drums", "drums"],
    ["Percusion latina y congas", "percussion", "percussion"], ["Pandereta", "percussion", "percussion"], ["Bajo electrico", "bass", "bass"], ["Bajo sintetizador", "bass", "bass"],
    ["Piano", "keys", "keys"], ["Organo", "keys", "keys"], ["Sintetizador", "keys", "keys"], ["Guitarra electrica 1", "guitar", "guitars"], ["Guitarra electrica 2", "guitar", "guitars"],
    ["Guitarra acustica", "guitar", "guitars"], ["Voz principal", "vocals", "bgv"], ["Coros sopranos", "vocals", "bgv"], ["Coros contraltos", "vocals", "bgv"], ["Coros tenores", "vocals", "bgv"],
    ["Colchon", "pad", "pads"], ["Cuerdas", "pad", "pads"], ["Efectos", "fx", "pads"], ["Extraordinariamente", "fx", "other"],
  ];
  const big = song({ id: "grande-es-tu-fidelidad", title: "Grande es tu fidelidad, oh Dios mi Padre", artist: "Coro y orquesta de la Iglesia Central", key: "Eb", sections,
    length_samples: sections[sections.length - 1]!.end_sample + 240_000,
    stems: [STEM("click", "Click Track", 1, "click", null, 0, 0, false), STEM("guide", "Guide", 1, "guide", null, 0, 0, false),
      ...names.map(([name, role, group], i) => STEM("st" + (i + 1), name, i % 3 === 0 ? 2 : 1, role, group, -(i % 7), 0, true))] });
  const more = ["Cuan grande es El (version en vivo 2024)", "Al mundo paz, nacio Jesus - Joy to the World", "Santo", "Tu fidelidad es grande, incomparable es", "Ven, Espiritu, ven"]
    .map((title, i) => song({ id: "stress-" + (i + 1), title, key: (["Ab", "C#m", "F", null, "Bbm"] as const)[i]!, tempo_map: bpmOf(60 + i * 23), sections: i === 3 ? [] : SONG1_SECTIONS.slice(0, 4 + i * 2) }));
  return [big, ...more];
}
const stressSetlist = (songs: Song[]): Setlist => ({ schema: 1, id: "sunday", name: "Domingo 29 de noviembre - Culto de la manana",
  items: Array.from({ length: 60 }, (_, i) => ({ id: "i" + (i + 1), song_id: (i === 0 ? songs.find((s) => s.id === "grande-es-tu-fidelidad")! : songs[i % songs.length]!).id, count_in_bars: 1 as const, start_section: null,
    transition: (["stop", "auto_next", "crossfade", "stop", "click_on"] as const)[i % 5]!, notes: "" })) });

/** an item without an id gets one: i1, i2, ... by position, skipping ids in use (SONG-PACKAGE 5) */
function withIds(l: Setlist): Setlist {
  const used = new Set(l.items.map((it) => it.id).filter((x): x is string => typeof x === "string"));
  let n = 0;
  return { ...l, items: l.items.map((it) => {
    if (typeof it.id === "string") return it;
    let id = "i" + ++n;
    while (used.has(id)) id = "i" + ++n;
    used.add(id);
    return { ...it, id };
  }) };
}

/** setlistLoaded false: the engine starts with no setlist selected; smallDevice: a 2-output device with the patch of a bigger one (as in the E2E run); noListen: a patch with no listen output, so Solo has nowhere to play */
// waitMs: every start waits this long for its audio, as a cold song does (CORE-API 11, 2026-11-30); ?wait=<ms> on the mock page
// winDefault: the Windows default device is already chosen; deviceStatus: state.device overrides (message, opened, ok false), as an engine push would carry them
export function createFakeDesk(opts: { songs?: Song[]; setlists?: Setlist[]; setlistLoaded?: boolean; smallDevice?: boolean; noListen?: boolean; flexasio?: boolean; pads?: PadSound[]; cuePacks?: string[]; winDefault?: boolean; deviceStatus?: Partial<DeviceStatus>; waitMs?: number; stress?: boolean; demo?: boolean } = {}): FakeDesk {
  const loaded = opts.setlistLoaded ?? true;
  const small = opts.smallDevice ?? false;
  const listen = !(opts.noListen ?? false);
  const devName = opts.flexasio ? "FlexASIO" : small ? "Speakers (sample)" : "X-USB ASIO Driver (sample)";
  const calls: FakeCall[] = [];
  const musicians: MusicianInfo[] = opts.stress ? STRESS_MUSICIANS.map((m) => ({ ...m })) : [
    { id: "ana", name: "Ana", role: "leader", joined: true },
    { id: "ben", name: "Ben", role: "musician", joined: true },
    { id: "caio", name: "Caio", role: "musician", joined: false },
  ];
  const patch: Patch = {
    schema: 1,
    device: opts.winDefault ? { driver: "wasapi", input_name: WINDOWS_DEFAULT, output_name: WINDOWS_DEFAULT, block: 128, exclusive: null }
      : { driver: small ? "wasapi" : "asio", input_name: devName, output_name: devName, block: 128, exclusive: null },
    inputs: INPUTS.map(([n, name, role, stereo]) => ({ in: n, name, role, color: null, stereo })),
    outputs: [
      ...GROUPS.map((g, i): PatchOutput => ({ out: i + 1, stereo: false, kind: "house", source: "grp:" + g.id })),
      ...(listen ? [{ out: small ? 31 : 17, stereo: true, kind: "listen", source: "solo" } as PatchOutput] : []),
    ],
    house_delay_ms: 8,
  };
  const transport: Transport = {
    state: "stopped", song_id: loaded ? "gentle-hill" : null, setlist_id: loaded ? "sunday" : null, index: loaded ? 0 : null,
    item_id: loaded ? "i1" : null, position: 0, section_id: null, bar: null, beat: null, queue: [], repeat: null, pending: null, by: null,
    transition: null, block: null, arr_position: null, arr_length: null,
  };
  const songs = opts.songs ?? (opts.stress ? [...stressSongs(), ...SAMPLE_SONGS()] : SAMPLE_SONGS());
  // six rows, the transitions mixed (SONG-PACKAGE 5): the sample setlist the playback screens are designed on
  if (opts.stress && loaded) transport.song_id = "grande-es-tu-fidelidad";
  const setlists = opts.setlists ?? (opts.stress ? [stressSetlist(songs)] : [{
    schema: 1 as const, id: "sunday", name: "Sunday Set A",
    items: [
      { id: "i1", song_id: "gentle-hill", count_in_bars: 1 as const, start_section: null, transition: "stop" as const, notes: "" },
      { id: "i2", song_id: "paper-boats", count_in_bars: 1 as const, start_section: null, transition: "auto_next" as const, notes: "segue from the pad" },
      { id: "i3", song_id: "morning-light", count_in_bars: 0 as const, start_section: "intro", transition: "stop" as const, notes: "" },
      { id: "i4", song_id: "steady-river", count_in_bars: 2 as const, start_section: null, transition: "auto_next" as const, notes: "" },
      { id: "i5", song_id: "quiet-harbor", count_in_bars: 1 as const, start_section: null, transition: "stop" as const, notes: "the tempo is a guess" },
      { id: "i6", song_id: "all-my-days", count_in_bars: 1 as const, start_section: null, transition: "stop" as const, notes: "" },
    ],
  }]);
  const state: EngineerState = {
    transport, setlist: loaded ? { id: "sunday", index: 0, items: setlists[0]?.items ?? [] } : { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false,
    device: { ok: true, reason: null, ...opts.deviceStatus },
    mixes: Object.fromEntries(musicians.map((m) => [m.id, mixFor()])),
    strips: Object.fromEntries(INPUTS.map(([n]) => [String(n), chain()])),
    fx_sends: Object.fromEntries(INPUTS.map(([n]) => [String(n), { reverb: null, delay: null }])),
    fx: { reverb: { flavor: "hall", params: { decay_ms: 1600 } }, delay: { flavor: "clean", params: { time_ms: 350 } } },
    group_levels: Object.fromEntries(GROUPS.map((g) => [g.id, 0])),
    group_mutes: Object.fromEntries(GROUPS.map((g) => [g.id, false])),
    player: { fade_ms: 3000, cues: { on: false, pack: "words", db: -6 } },
    // the cue packs the library's cues folder offers, names sorted (CORE-API 11, 2026-11-30 player phase 5)
    cue_packs: opts.cuePacks ?? ["words"],
    pads: opts.pads ?? [{ id: "ambient", keys: PAD_KEYS }, { id: "strings", keys: PAD_KEYS }],
    pad: { on: false, pad_id: "ambient", key: "follow", db: -12, fade_ms: 5000, now_key: "G", problem: null },
    stem_levels: {},
    patch,
    safety: { default: { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 } },
    musicians,
    midi: {
      in_port: null, out_port: null, learning: false,
      map: { schema: 1, in: [{ match: { type: "note_on", channel: 16, number: 60, min_value: 1 }, action: "transport.play_or_stop", args: { when: "bar" } }], out: { channel: 15, song_program: true, section_cc: 102, kind_cc: 103, stop_cc: 104 } },
    },
    library_path: "C:/Wedgeless/library",
    import_roots: [MUSIC, "C:/Wedgeless/library"],
    catalog: { songs: songs.map(toCatalog), setlists: setlists.map((l) => ({ id: l.id, name: l.name })) },
    devices: DEVICE_LIST,
    midi_ports: { in: ["USB MIDI 1"], out: ["USB MIDI 1"] },
    join: { url: "https://stage-pc.local:8843", http_url: "http://stage-pc.local:8842", wifi_name: "Stage WiFi", band_password: "grace42", candidates: ["stage-pc.local", "100.64.0.5"], join_host: null },
  };
  let currentMeters: EngineerMeters = {
    inputs: Object.fromEntries(INPUTS.map(([n]) => [String(n), -24])), groups: {},
    mixes: { ana: [-18, -18] }, limiter_gr: { ana: 0 },
  };
  let snap: DeskSnapshot = {
    connected: true, state,
    // demo (the mock page): what a running service shows, so the pages can be judged; tests start with none
    phones: opts.demo ? musicians.filter((m) => m.joined).map((m, i) => ({ musician_id: m.id, buffer_ms: 40 + (i % 3) * 20, underruns: i === 1 ? 4 : 0, lost: i === 1 ? 2 : 0, rtt_ms: 6 + i * 9, output_latency_ms: 12 + i * 3, latency_ms: 38 + i * 21, last_seen: 100_000 })) : [],
    alerts: opts.demo ? [{ v: 1, type: "alert" as const, level: "info" as const, text: "Ben's phone came back after 2 s" }, { v: 1, type: "alert" as const, level: "warn" as const, text: "Input 9 clipped" }] : [], joinUrl: state.join.http_url, wifiName: state.join.wifi_name,
    catalog: {
      library: { schema: 1, groups: GROUPS }, songs: state.catalog.songs, setlists: state.catalog.setlists,
      devices: state.devices, midiPorts: state.midi_ports,
    },
  };
  const subs = new Set<() => void>();
  const meterSubs = new Set<() => void>();
  /** the arrangement the current item plays, in song time and in arrangement time (CORE-API 11, 2026-11-30 phase 5) */
  const laidArrangement = () => {
    const t = st().transport;
    const item = st().setlist.items[t.index ?? st().setlist.index ?? -1];
    const song = item ? songMap.get(item.song_id) : undefined;
    const arr = song?.arrangements?.find((a) => a.id === item?.arrangement_id);
    if (!song || !arr) return null;
    const spans = blockSpans(song, arr.blocks);
    return { spans, ...placeBlocks(spans.map((sp) => ({ id: sp.id, section_id: sp.section_id, length_samples: sp.length_samples }))) };
  };
  /** the transport as the engine pushes it while an arrangement plays: its block, and the position in arrangement time */
  const withArrangement = (s: DeskSnapshot): DeskSnapshot => {
    const t = s.state.transport;
    const laid = laidArrangement();
    // a change elsewhere keeps the transport object, as the live client does: a new one is a transport push
    if (!laid) return !t.block && t.arr_length == null ? s : { ...s, state: { ...s.state, transport: { ...t, block: null, arr_position: null, arr_length: null } } };
    let i = -1;
    laid.spans.forEach((sp, k) => { if (t.position >= sp.start_sample) i = k; });
    const span = i >= 0 ? laid.spans[i]! : null;
    const place = laid.blocks[Math.max(0, i)]!;
    const at = span ? place.start * laid.length_samples + Math.min(Math.max(t.position - span.start_sample, 0), span.length_samples) : 0;
    if (t.arr_position === Math.round(at) && t.arr_length === laid.length_samples && (t.block?.id ?? null) === (span?.id ?? null)) return s;
    return { ...s, state: { ...s.state, transport: { ...t, block: span ? { id: span.id, index: i, count: laid.spans.length } : null, arr_position: Math.round(at), arr_length: laid.length_samples } } };
  };
  const notify = () => { snap = withArrangement({ ...snap, state: { ...snap.state } }); subs.forEach((f) => f()); };
  const st = () => snap.state;
  const mixOf = (id: string) => {
    const m = st().mixes[id];
    if (!m) throw new ApiError("not_found", "no such musician: " + id);
    return m;
  };
  const sendOf = (id: string, source: string) => {
    const s = mixOf(id).sends[source];
    if (!s) throw new ApiError("unknown_source", "unknown source " + source);
    return s;
  };
  const moduleOf = (input: number, id: string) => {
    const doc = st().strips[String(input)] as { items: { module: { id: string; activity: string; params: Record<string, number | boolean | string> } }[] } | undefined;
    const m = doc?.items.find((i) => i.module.id === id);
    if (!m) throw new ApiError("not_found", "no strip module " + input + "/" + id);
    return m.module;
  };

  const songMap = new Map(songs.map((s) => [s.id, s]));
  const setlistMap = new Map(setlists.map((l) => [l.id, l]));
  const deviceOutputs = () => DEVICE_LIST.find((d) => d.name === st().patch.device.output_name)?.outputs ?? 0;
  let pending: { token: string; patch: Patch; outputs: number[] } | null = null;
  const importSubs = new Set<(p: ImportProgress) => void>();
  const seenSubs = new Set<(m: MessageSeenPush) => void>();
  const midiSubs = new Set<(m: MidiInput) => void>();
  let queueId = 0;
  let learnTimer: ReturnType<typeof setTimeout> | null = null;
  let transitionTimer: ReturnType<typeof setTimeout> | null = null;
  let waitTimer: ReturnType<typeof setTimeout> | null = null;
  /** the fake has no playhead: the bar arrives one tick after the press, and the crossfade runs for its ms (phase 3) */
  const runTransition = () => {
    transitionTimer = setTimeout(() => {
      const t = st().transport;
      if (!t.transition) { transitionTimer = null; return; }
      const left = t.transition.ms_left - 250;
      st().transport = { ...t, transition: left > 0 ? { ...t.transition, ms_left: left } : null };
      notify();
      if (left > 0) runTransition(); else transitionTimer = null;
    }, 250);
  };
  const startCrossfade = (ms: number) => {
    if (transitionTimer) clearTimeout(transitionTimer);
    transitionTimer = setTimeout(() => {
      const t = st().transport;
      const go = t.queue.find((q) => q.type === "go_next");
      if (!go || go.type !== "go_next") { transitionTimer = null; return; }
      const at = st().setlist.items.findIndex((it) => it.id === go.item_id);
      const item = st().setlist.items[at];
      if (at < 0 || !item) { transitionTimer = null; return; }
      st().transport = { ...t, index: at, item_id: item.id ?? null, song_id: item.song_id, position: 48000,
        section_id: songMap.get(item.song_id)?.sections[0]?.id ?? null, bar: 1, beat: 1,
        transition: { kind: "crossfade", from_song_id: t.song_id ?? "", ms_left: ms },
        queue: t.queue.filter((q) => q.type !== "go_next"), pending: null };
      notify();
      runTransition();
    }, 250);
  };
  /** the ids of the messages this desk sent, as the server keeps them for message.seen */
  const sentMessages: string[] = [];
  let importHold: Promise<void> | null = null;
  let copyHold: Promise<void> | null = null;
  let tokenN = 0;
  const needsConfirm = (o: PatchOutput) =>
    o.kind === "house" && (o.source === "click" || o.source === "guide" || o.source === "solo" || o.source.startsWith("mix:"));
  const applyPatch = (p: Patch, confirmed: Patch["confirmed"]) => {
    st().patch = { ...p, confirmed };
    notify();
  };

  const impl = {
    setMixSend: async (id: string, source: string, db: number | null) => { sendOf(id, source).db = db; notify(); return db; },
    setMixMute: async (id: string, source: string, on: boolean) => { sendOf(id, source).mute = on; notify(); },
    setMixPan: async (id: string, source: string, pos: number) => { sendOf(id, source).pan = pos; notify(); return pos; },
    setMixTone: async (id: string, tone: "warmer" | "natural" | "brighter") => { mixOf(id).tone = tone; notify(); },
    setMixDefault: async (id: string) => { mixOf(id); },
    setMixMaster: async (id: string, db: number | null) => { mixOf(id).master_db = db; notify(); return db; },
    setMixMe: async (id: string, sources: string[]) => { mixOf(id).me = sources; notify(); },
    setStrip: async (input: number, moduleId: string, param: string, value: number | boolean | string) => {
      moduleOf(input, moduleId).params[param] = value; notify();
    },
    setStripActivity: async (input: number, moduleId: string, on: boolean) => { moduleOf(input, moduleId).activity = on ? "active" : "bypass"; notify(); },
    setFxSend: async (input: number, fx: "reverb" | "delay", db: number | null) => {
      (st().fx_sends ??= {})[String(input)] = { ...st().fx_sends?.[String(input)], [fx]: db }; notify();
    },
    setFx: async (fx: "reverb" | "delay", param: string, value: number | string) => {
      if (param === "flavor") st().fx[fx].flavor = String(value); else st().fx[fx].params[param] = Number(value);
      notify();
    },
    setRouting: async (p: Patch) => {
      if (p.confirmed !== undefined) throw new ApiError("bad_message", "confirmed is written by the server only");
      const used = new Set<number>();
      for (const o of p.outputs) for (const n of o.stereo ? [o.out, o.out + 1] : [o.out]) {
        if (used.has(n)) throw new ApiError("out_of_range", "output " + n + " is used twice");
        if (n > deviceOutputs()) throw new ApiError("out_of_range", "output " + n + " is not on this device");
        used.add(n);
      }
      const chans = new Set<number>();
      for (const i of p.inputs) for (const n of i.stereo ? [i.in, i.in + 1] : [i.in]) {
        if (chans.has(n)) throw new ApiError("bad_message", "a number used twice is bad_message");
        chans.add(n);
      }
      const prior = st().patch.confirmed ?? [];
      const open = p.outputs.filter(needsConfirm).filter((o) => !prior.some((c) => c.out === o.out && c.source === o.source));
      if (open.length) {
        pending = { token: "c-" + ++tokenN, patch: p, outputs: open.map((o) => o.out) };
        throw new ApiError("needs_confirm", open[0]!.source + " goes to house output " + open[0]!.out, { token: pending.token, outputs: pending.outputs });
      }
      applyPatch(p, prior.filter((c) => p.outputs.some((o) => o.out === c.out && o.source === c.source)));
    },
    confirmRouting: async (token: string) => {
      if (!pending || pending.token !== token) throw new ApiError("not_found", "unknown or used confirm token");
      const p = pending.patch;
      pending = null;
      const prior = st().patch.confirmed ?? [];
      const fresh = p.outputs.filter(needsConfirm).filter((o) => !prior.some((c) => c.out === o.out && c.source === o.source));
      applyPatch(p, [...prior, ...fresh.map((o) => ({ out: o.out, source: o.source, at: "2026-11-26T12:00:00Z" }))]);
    },
    setSafety: async (c: { musicianId?: string; ceilingDb?: number; safeStartDb?: number; fadeInMs?: number }) => {
      const key = c.musicianId ?? "default";
      const cur = st().safety[key] ?? st().safety.default;
      st().safety = { ...st().safety, [key]: {
        ceiling_db: c.ceilingDb ?? cur.ceiling_db, safe_start_db: c.safeStartDb ?? cur.safe_start_db, fade_in_ms: c.fadeInMs ?? cur.fade_in_ms,
      } };
      notify();
    },
    setHouseDelay: async (ms: number) => { st().patch = { ...st().patch, house_delay_ms: ms }; notify(); },
    fadeAllEars: async () => { st().ears_faded = true; notify(); },
    unfadeAllEars: async () => { st().ears_faded = false; notify(); },
    setSolo: async (source: string, musicianId: string | null) => {
      if (source.startsWith("mix:") && musicianId !== null) throw new ApiError("bad_message", source + " can feed outputs only, never a mix");
      if (source === "house" && musicianId !== null) throw new ApiError("bad_message", "house takes no musician_id");
      // a stem solo is the playing song's stem on the listen bus only (CORE-API 11, 2026-11-30 player phase 4)
      if (source.startsWith("stem:") && musicianId !== null) throw new ApiError("bad_message", "A stem solo takes no musician_id");
      if (source.startsWith("stem:") && !songMap.get(st().transport.song_id ?? "")?.stems.some((x) => x.id === source.slice(5))) {
        throw new ApiError("not_found", "no stem " + source.slice(5));
      }
    },
    setStageLock: async (on: boolean) => { st().stage_locked = on; notify(); },
    addMusician: async (name: string, role: "musician" | "leader" = "musician") => {
      const id = name.toLowerCase().replace(/[^a-z0-9]+/g, "-");
      st().musicians = [...st().musicians, { id, name, role, joined: false }];
      st().mixes[id] = mixFor(); notify();
      return { musician_id: id };
    },
    renameMusician: async (id: string, name: string) => { st().musicians = st().musicians.map((m) => (m.id === id ? { ...m, name } : m)); notify(); },
    removeMusician: async (id: string) => { st().musicians = st().musicians.filter((m) => m.id !== id); delete st().mixes[id]; notify(); },
    setMusicianRole: async (id: string, role: "musician" | "leader") => { st().musicians = st().musicians.map((m) => (m.id === id ? { ...m, role } : m)); notify(); },
    releaseMusician: async (id: string) => { st().musicians = st().musicians.map((m) => (m.id === id ? { ...m, joined: false } : m)); notify(); },
    setPins: async () => {},
    setBandPassword: async (p: string) => { st().join = { ...st().join, band_password: p }; notify(); },
    selectDevice: async (device: Patch["device"]) => { st().patch = { ...st().patch, device }; notify(); },
    importSong: async (path: string) => {
      if (!path) throw new ApiError("not_found", "no such path");
      if (!(st().import_roots ?? []).some((r) => path === r || path.startsWith(r + "/"))) throw new ApiError("not_allowed", path + " is outside the import folders");
      if (importHold) await importHold;
      // the same folder again updates the song that came from it (same id)
      const before = [...songMap.values()].find((s) => s.source.from === path);
      if (before) return { song: structuredClone(before), warnings: [], updates: true };
      const leaf = path.slice(path.lastIndexOf("/") + 1).replace(/\.zip$/, "");
      const source = { kind: "import" as const, from: path, imported_at: "2026-11-26" };
      if (leaf !== "New Song") return { song: song({ id: leaf.toLowerCase().replace(/[^a-z0-9]+/g, "-"), title: leaf, source }), warnings: [] }; // every stem has a role
      const draft = song({ id: "new-song", title: "New Song", source });
      // this sample has no guide, so the editor's review note has something to name, and one stem without a role
      draft.stems = [...draft.stems.filter((x) => x.id !== "guide"), { id: "cl", file: "CL.wav", name: "CL", channels: 1, role: null, group: null, default_db: 0, pan: 0, house: false }];
      return { song: draft, warnings: ["Stem CL.wav: the name was not recognised, pick a role"] };
    },
    onImportProgress: (cb: (p: ImportProgress) => void) => { importSubs.add(cb); return () => importSubs.delete(cb); },
    deleteSong: async (id: string) => {
      const s = songMap.get(id);
      if (!s) throw new ApiError("not_found", "no song " + id);
      const t = st().transport;
      if (t.song_id === id && t.state !== "stopped") throw new ApiError("busy", s.title + " is playing: stop it first");
      const loadedList = st().setlist.id ? setlistMap.get(st().setlist.id!) : undefined;
      if (loadedList?.items.some((it) => it.song_id === id)) throw new ApiError("busy", s.title + " is in the loaded setlist " + loadedList.name + ": take it out or load another setlist first");
      const changed: string[] = [];
      for (const l of setlistMap.values()) {
        if (l.items.some((it) => it.song_id === id)) { setlistMap.set(l.id, { ...l, items: l.items.filter((it) => it.song_id !== id) }); changed.push(l.name); }
      }
      songMap.delete(id);
      snap = { ...snap, catalog: { ...snap.catalog, songs: snap.catalog.songs.filter((x) => x.id !== id) } };
      notify();
      return { setlists: changed };
    },
    browseLibrary: async (path?: string | null) => {
      const roots = st().import_roots ?? [];
      const savedFrom = (p: string) => [...songMap.values()].find((s) => s.source.from === p)?.id ?? null;
      if (path == null) return { path: null, parent: null, entries: roots.map((r): BrowseEntry => ({ name: r, path: r, kind: "folder", stems: 0, song_id: null })) };
      const root = roots.find((r) => path === r || path.startsWith(r + "/"));
      if (!root) throw new ApiError("not_allowed", path + " is outside the import folders");
      const entries = TREE[path] ?? (path === st().library_path ? [] : undefined);
      if (!entries) throw new ApiError("not_found", path + " is not a folder");
      return { path, parent: path === root ? null : path.slice(0, path.lastIndexOf("/")), entries: entries.map((e) => ({ ...e, song_id: savedFrom(e.path) })) };
    },
    setImportRoots: async (roots: string[]) => {
      for (const r of roots) if (!/^[A-Za-z]:\//.test(r)) throw new ApiError("not_found", r + " is not a folder");
      st().import_roots = [...roots, st().library_path]; notify();
    },
    saveSong: async (s: Song) => {
      if (s.stems.some((x) => x.role === null)) throw new ApiError("needs_review", "pick a role for every stem before saving");
      songMap.set(s.id, s);
      snap = { ...snap, catalog: { ...snap.catalog, songs: [...snap.catalog.songs.filter((x) => x.id !== s.id), toCatalog(s)] } };
      notify();
    },
    saveSetlist: async (l: Setlist) => {
      const saved = withIds(l);
      setlistMap.set(saved.id, saved);
      // the loaded list follows the save, its rows found again by id (CORE-API 11, 2026-11-30)
      if (st().setlist.id === saved.id) {
        const at = saved.items.findIndex((it) => it.id === st().transport.item_id);
        const index = at >= 0 ? at : Math.min(st().setlist.index ?? 0, Math.max(0, saved.items.length - 1));
        st().setlist = { id: saved.id, index, items: saved.items };
        st().transport = { ...st().transport, index, item_id: saved.items[index]?.id ?? null };
      }
      snap = { ...snap, catalog: { ...snap.catalog, setlists: [...snap.catalog.setlists.filter((x) => x.id !== saved.id), { id: saved.id, name: saved.name }] } };
      notify();
      return structuredClone(saved);
    },
    deleteSetlist: async (id: string) => { snap = { ...snap, catalog: { ...snap.catalog, setlists: snap.catalog.setlists.filter((x) => x.id !== id) } }; notify(); },
    setLibraryPath: async (path: string) => { st().library_path = path; notify(); },
    setLibraryGroups: async (groups: { id: string; name: string }[]) => { snap = { ...snap, catalog: { ...snap.catalog, library: { schema: 1, groups } } }; notify(); },
    setMidi: async (c: { inPort?: string | null; outPort?: string | null; map?: EngineerState["midi"]["map"] }) => {
      const m = st().midi;
      st().midi = { in_port: c.inPort === undefined ? m.in_port : c.inPort, out_port: c.outPort === undefined ? m.out_port : c.outPort, map: c.map ?? m.map };
      notify();
    },
    play: async () => {
      if (!st().setlist.id) throw new ApiError("not_found", "not_found");
      st().transport = { ...st().transport, state: "playing", section_id: "intro", bar: 1, beat: 1, transition: null, waiting: !!opts.waitMs }; notify();
      if (waitTimer) clearTimeout(waitTimer);
      if (opts.waitMs) waitTimer = setTimeout(() => { st().transport = { ...st().transport, waiting: false }; notify(); }, opts.waitMs);
    },
    cue: async () => {},
    stop: async (when: StopWhen, fadeMs?: number) => {
      const t = st().transport;
      const fade = { id: ++queueId, type: "fade_out" as const, by: "You", bars_left: null, ms_left: fadeMs ?? st().player?.fade_ms ?? 3000 };
      const stop = { id: ++queueId, type: "stop" as const, by: "You", bars_left: 1, at_sample: t.position };
      // every form of stop ends a start that waits (CORE-API 11, 2026-11-30)
      st().transport = when === "now" || t.waiting ? { ...t, state: "stopped", queue: [], pending: null, transition: null, waiting: false }
        : when === "fade" ? { ...t, queue: [fade], pending: { type: "fade_out", by: "You" } }
        : { ...t, queue: [stop], pending: { type: "stop", at_sample: t.position } };
      notify();
    },
    jump: async (sectionId: string, at: "bar" | "beat" | "now" | "section_end") => {
      const t = st().transport;
      const atSample = at === "now" ? 0 : 1;
      st().transport = { ...t, queue: [{ id: ++queueId, type: "jump", by: "You", bars_left: at === "now" ? null : 1, section_id: sectionId, at_sample: atSample }],
        pending: { type: "jump", section_id: sectionId, at_sample: atSample } };
      notify();
    },
    // a block of the playing item's arrangement lands like a jump to its section (CORE-API 11, 2026-11-30 phase 5)
    jumpBlock: async (blockId: string, at: "bar" | "beat" | "now" | "section_end") => {
      const t = st().transport;
      const block = songMap.get(t.song_id ?? "")?.arrangements?.flatMap((a) => a.blocks).find((b) => b.id === blockId);
      if (!block) throw new ApiError("not_found", "No block " + blockId);
      return impl.jump(block.section_id, at);
    },
    // transport.go_next: a cancellable crossfade entry in the queue (CORE-API 11, 2026-11-30 player phase 3)
    goNext: async (fadeMs?: number) => {
      const t = st().transport;
      if (t.state === "stopped") throw new ApiError("not_playing", "Nothing is playing.");
      if (t.transition) throw new ApiError("busy", "A transition is running.");
      const next = st().setlist.items[(t.index ?? -1) + 1];
      if (!next || !songMap.has(next.song_id)) throw new ApiError("not_found", "No next item.");
      const entry = { id: ++queueId, type: "go_next" as const, by: "You", bars_left: 1, item_id: next.id ?? "", song_id: next.song_id };
      st().transport = { ...t, queue: [...t.queue.filter((q) => q.type !== "go_next"), entry],
        pending: { type: "go_next", item_id: entry.item_id, song_id: entry.song_id } };
      notify();
      startCrossfade(fadeMs ?? st().player?.fade_ms ?? 3000);
    },
    // transport.click: the click alone, when nothing plays (CORE-API 11, 2026-11-30 player phase 3)
    setClick: async (on: boolean) => {
      const t = st().transport;
      if (on) {
        if (t.state !== "stopped") throw new ApiError("busy", "The click runs when nothing plays.");
        st().transport = { ...t, state: "click", queue: [], repeat: null, pending: null };
      } else {
        if (t.state !== "click") throw new ApiError("not_playing", "The click is not on.");
        st().transport = { ...t, state: "stopped" };
      }
      notify();
    },
    setPad: async (change: { on?: boolean; padId?: string; key?: string; db?: number | null; fadeMs?: number }) => {
      const p = st().pad!;
      if (change.padId !== undefined && !st().pads!.some((x) => x.id === change.padId)) throw new ApiError("not_found", "No pad sound " + change.padId);
      if (change.db !== undefined && change.db !== null && (change.db < -60 || change.db > 0)) throw new ApiError("out_of_range", "The pad is up to 0 dB.");
      if (change.fadeMs !== undefined && (change.fadeMs < 500 || change.fadeMs > 15_000)) throw new ApiError("out_of_range", "The pad fade is 0.5 to 15 s.");
      const nowKey = change.key !== undefined && change.key !== "follow" ? change.key : (p.now_key ?? "G");
      st().pad = {
        ...p,
        ...(change.on === undefined ? {} : { on: change.on }),
        ...(change.padId === undefined ? {} : { pad_id: change.padId }),
        ...(change.key === undefined ? {} : { key: change.key }),
        ...(change.db === undefined ? {} : { db: change.db }),
        ...(change.fadeMs === undefined ? {} : { fade_ms: change.fadeMs }),
        now_key: nowKey,
      };
      notify();
    },
    // live stem levels, kept into the song and reset (CORE-API 11, 2026-11-30 player phase 4)
    setStem: async (songId: string, stemId: string, change: { db?: number | null; mute?: boolean }) => {
      const s = songMap.get(songId);
      if (!s) throw new ApiError("not_found", "no song " + songId);
      const at = s.stems.findIndex((x) => x.id === stemId);
      if (at < 0) throw new ApiError("not_found", "no stem " + stemId);
      // past the 64th channel a stem plays at its saved level (CORE-API 11, 2026-11-30 player phase 4)
      if (at >= 64) throw new ApiError("out_of_range", "A stem past the 64th cannot be set.");
      const stem = s.stems[at]!;
      if (change.db !== undefined && change.db !== null && (change.db < -60 || change.db > 10)) throw new ApiError("out_of_range", "A stem is up to +10 dB.");
      const levels = st().stem_levels ?? {};
      const cur = levels[songId]?.[stemId] ?? { db: stem!.default_db, mute: stem!.mute ?? false };
      st().stem_levels = { ...levels, [songId]: { ...levels[songId], [stemId]: { db: change.db === undefined ? cur.db : change.db ?? stem!.default_db, mute: change.mute ?? cur.mute } } };
      notify();
    },
    keepStems: async (songId: string) => {
      const s = songMap.get(songId);
      if (!s) throw new ApiError("not_found", "no song " + songId);
      const live = st().stem_levels?.[songId] ?? {};
      songMap.set(songId, { ...s, stems: s.stems.map((x) => (live[x.id] ? { ...x, default_db: live[x.id]!.db, mute: live[x.id]!.mute } : x)) });
      if (st().stem_levels) { const { [songId]: _drop, ...rest } = st().stem_levels!; st().stem_levels = rest; }
      notify();
    },
    resetStems: async (songId: string) => {
      if (!songMap.has(songId)) throw new ApiError("not_found", "no song " + songId);
      if (st().stem_levels) { const { [songId]: _drop, ...rest } = st().stem_levels!; st().stem_levels = rest; }
      notify();
    },
    // a copy in another key or tempo (CORE-API 11, 2026-11-30 player phase 6)
    renderCopy: async (songId: string, semitones: number, tempoPct: number) => {
      // one job at a time: an import or another copy makes this one busy (CORE-API 11, 2026-11-30 player phase 6)
      if (importHold) throw new ApiError("busy", "An import is already running.");
      const orig = songMap.get(songId);
      if (!orig) throw new ApiError("not_found", "no song " + songId);
      if (!Number.isInteger(semitones) || semitones < -6 || semitones > 6) throw new ApiError("out_of_range", "A copy moves -6 to +6 semitones.");
      if (tempoPct < 75 || tempoPct > 125) throw new ApiError("out_of_range", "A copy runs at 75 to 125 percent.");
      if (semitones === 0 && tempoPct === 100) throw new ApiError("out_of_range", "A copy changes the key or the tempo.");
      if (copyHold) await copyHold;
      const bpm = Math.round(orig.tempo_map[0]!.bpm * (tempoPct / 100));
      const id = orig.id + "-" + String(semitones).replace("-", "m") + "-" + tempoPct;
      const copy: Song = { ...structuredClone(orig), id, title: orig.title + " (" + (orig.key ?? "same key") + ", " + bpm + " bpm)",
        length_samples: Math.round(orig.length_samples * (100 / tempoPct)) };
      songMap.set(id, copy);
      snap = { ...snap, catalog: { ...snap.catalog, songs: [...snap.catalog.songs, toCatalog(copy)] } };
      notify();
      return { song_id: id };
    },
    renderCancel: async () => {},
    setPlayerCues: async (cues: { on: boolean; pack: string; db: number | null }) => {
      if (cues.db !== null && (cues.db < -60 || cues.db > 0)) throw new ApiError("out_of_range", "The cues play up to 0 dB.");
      st().player = { ...st().player!, cues: { ...cues } };
      notify();
    },
    // transport.seek by arrangement position while an arrangement plays (CORE-API 11, 2026-11-30 player phase 5)
    seekArr: async (position: number) => {
      const laid = laidArrangement();
      if (!laid) throw new ApiError("not_found", "No arrangement plays.");
      const k = Math.max(0, laid.blocks.findIndex((b) => position < b.end * laid.length_samples));
      const spot = laid.spans[k]!;
      const place = laid.blocks[k]!;
      const pos = spot.start_sample + Math.min(spot.length_samples, Math.max(0, position - place.start * laid.length_samples));
      st().transport = { ...st().transport, position: Math.round(pos), pending: null };
      notify();
    },
    seek: async (position: number) => {
      const t = st().transport;
      if (t.state === "stopped") throw new ApiError("not_playing", "Nothing is playing.");
      const len = songMap.get(t.song_id ?? "")?.length_samples ?? 0;
      st().transport = { ...t, position: Math.min(len, Math.max(0, Math.round(position))), pending: null };
      notify();
    },
    waveform: async (id: string) => {
      const s = songMap.get(id);
      if (!s) throw new ApiError("not_found", "no song " + id);
      // the shape the engine answers with: 1000 peaks 0..255 of the song's loudest stems
      return { length_samples: s.length_samples, bins: 1000, peaks: peaksOf(s.id, s.length_samples, s.sections) };
    },
    loop: async (sectionId: string, on: boolean) => {
      const t = st().transport;
      st().transport = { ...t, state: on ? "looping" : "playing", repeat: on ? { section_id: sectionId, mode: "keep", passes: 1 } : null };
      notify();
    },
    cancelQueued: async (id: number) => {
      const t = st().transport;
      const e = t.queue.find((q) => q.id === id);
      if (!e) throw new ApiError("not_found", "That has already happened.");
      if (e.type === "fade_out") throw new ApiError("busy", "A fade out cannot be cancelled: use Unfade.");
      st().transport = { ...t, queue: t.queue.filter((q) => q.id !== id), pending: null };
      notify();
    },
    repeat: async (mode: "off" | "once" | "keep", sectionId?: string) => {
      const t = st().transport;
      const id = sectionId ?? t.section_id ?? "";
      st().transport = { ...t, state: mode === "keep" ? "looping" : "playing", repeat: mode === "off" ? null : { section_id: id, mode, passes: 1 } };
      notify();
    },
    unfade: async () => {
      const t = st().transport;
      if (!t.queue.some((q) => q.type === "fade_out")) throw new ApiError("not_playing", "The tracks are not fading out.");
      st().transport = { ...t, queue: t.queue.filter((q) => q.type !== "fade_out"), pending: null };
      notify();
    },
    selectSetlistItemById: async (setlistId: string, itemId: string) => {
      const l = setlistMap.get(setlistId);
      const i = l ? l.items.findIndex((it) => it.id === itemId) : -1;
      if (i < 0) throw new ApiError("not_found", "No setlist item " + itemId + ".");
      return impl.selectSetlistItem(setlistId, i);
    },
    vamp: async (on: boolean) => { st().transport = { ...st().transport, state: on ? "vamping" : "playing" }; notify(); },
    selectSetlistItem: async (id: string, index: number) => {
      const l = setlistMap.get(id);
      if (!l) throw new ApiError("not_found", "no setlist " + id);
      st().setlist = { id, index, items: l.items };
      st().transport = { ...st().transport, setlist_id: id, index, item_id: l.items[index]?.id ?? null, song_id: l.items[index]?.song_id ?? null };
      notify();
    },
    getSong: async (id: string) => {
      const s = songMap.get(id);
      if (!s) throw new ApiError("not_found", "no song " + id);
      return structuredClone(s);
    },
    getSetlist: async (id: string) => {
      const l = setlistMap.get(id);
      if (!l) throw new ApiError("not_found", "no setlist " + id);
      return structuredClone(l);
    },
    setJoinHost: async (host: string) => {
      if (!st().join.candidates?.includes(host)) throw new ApiError("bad_message", "not an address of this PC: " + host);
      st().join = { ...st().join, join_host: host, http_url: "http://" + host + ":8842", url: "https://" + host + ":8843" };
      snap = { ...snap, joinUrl: st().join.http_url };
      notify();
    },
    nextItem: async () => {},
    prevItem: async () => {},
    setGroupLevel: async (group: string, db: number | null) => { st().group_levels = { ...st().group_levels, [group]: db }; notify(); },
    // the desk's "Ears only": silent in the house, the level kept (CORE-API 11, 2026-11-30 player phase 0)
    setGroupMute: async (group: string, on: boolean) => {
      if (!(group in (st().group_mutes ?? {}))) throw new ApiError("not_found", "no group " + group);
      st().group_mutes = { ...st().group_mutes, [group]: on }; notify();
    },
    setPlayerFade: async (fadeMs: number) => {
      if (fadeMs < 500 || fadeMs > 15_000) throw new ApiError("out_of_range", "The fade is 0.5 to 15 s.");
      st().player = { fade_ms: fadeMs }; notify();
    },
    setMidiLearn: async (on: boolean) => {
      if (learnTimer) clearTimeout(learnTimer);
      learnTimer = null;
      st().midi = { ...st().midi, learning: on };
      // it ends by itself 30 s after it was switched on (CORE-API 11, 2026-11-30)
      if (on) learnTimer = setTimeout(() => { st().midi = { ...st().midi, learning: false }; notify(); }, 30_000);
      notify();
    },
    onMidiInput: (cb: (m: MidiInput) => void) => { midiSubs.add(cb); return () => midiSubs.delete(cb); },
    // message.send is not stage control: the stage lock does not apply (CORE-API 11, 2026-11-27 wave 3)
    sendMessage: async (to: string | null, text: string) => {
      const t = text.trim();
      if (t.length === 0 || t.length > 80) throw new ApiError("out_of_range", "A message is 1 to 80 characters.");
      const named = to === null ? st().musicians : st().musicians.filter((m) => m.id === to);
      if (to !== null && named.length === 0) throw new ApiError("not_found", "No musician " + to + ".");
      const targets = named.filter((m) => m.joined).map((m) => m.id);
      const message_id = "m-" + (sentMessages.length + 1);
      sentMessages.push(message_id);
      return { message_id, to: targets };
    },
  };

  const api = Object.fromEntries(Object.entries(impl).map(([fn, f]) => [fn, (...args: unknown[]) => {
    calls.push({ fn, args });
    return (f as (...a: unknown[]) => Promise<unknown>)(...args);
  }])) as unknown as DeskApiX;

  return {
    backend: {
      api, getSnapshot: () => snap, subscribe: (cb) => { subs.add(cb); return () => subs.delete(cb); },
      getMeters: () => currentMeters, subscribeMeters: (cb) => { meterSubs.add(cb); return () => meterSubs.delete(cb); },
      onMessageSeen: (cb) => { seenSubs.add(cb); return () => seenSubs.delete(cb); },
    },
    calls,
    callsOf: (fn) => calls.filter((c) => c.fn === fn),
    setConnected: (on) => { snap = { ...snap, connected: on }; subs.forEach((f) => f()); },
    setPhones: (phones) => { snap = { ...snap, phones }; subs.forEach((f) => f()); },
    setTransport: (t) => { st().transport = { ...st().transport, ...t }; notify(); },
    emitMeters: (m) => { currentMeters = m; meterSubs.forEach((f) => f()); },
    emitImport: (p) => importSubs.forEach((f) => f(p)),
    emitMessageSeen: (m) => seenSubs.forEach((f) => f({ v: 1, type: "message_seen", ...m })),
    emitMidiInput: (m) => midiSubs.forEach((f) => f(m)),
    setPadState: (p) => { st().pad = { ...st().pad!, ...p }; notify(); },
    holdImport: () => { let go = () => {}; importHold = new Promise<void>((r) => { go = r; }); return () => { importHold = null; go(); }; },
    holdCopy: () => { let go = () => {}; copyHold = new Promise<void>((r) => { go = r; }); return () => { copyHold = null; go(); }; },
  };
}
