// Runtime check that a parsed JSON value is a well-formed ClientMsg (CORE-API sections 3 and 5).

import type { ClientMsg } from "./protocol";

type Obj = Record<string, unknown>;
const isObj = (x: unknown): x is Obj => typeof x === "object" && x !== null && !Array.isArray(x);
const str = (x: unknown) => typeof x === "string";
const num = (x: unknown): x is number => typeof x === "number" && Number.isFinite(x);
const int = (x: unknown) => Number.isInteger(x);
const bool = (x: unknown) => typeof x === "boolean";
const dbOrNull = (x: unknown) => x === null || num(x);
const inRange = (lo: number, hi: number) => (x: unknown) => num(x) && x >= lo && x <= hi;
/** a dB a fader can reach: null (off) or -60..+10 (CORE-API 5.1 `set_send`) */
const sendDb = (x: unknown) => x === null || inRange(-60, 10)(x);
/** the phone bus master (CORE-API 5.1 `set_master`): null..0 */
const masterDb = (x: unknown) => x === null || inRange(-60, 0)(x);
const oneOf = (...v: unknown[]) => (x: unknown) => v.includes(x);
const opt = (f: (x: unknown) => boolean) => (x: unknown) => x === undefined || f(x);
const strList = (x: unknown) => Array.isArray(x) && x.every(str);
/** a source id (CORE-API section 4): in:<n>, grp:<id>, click, guide, fx:reverb, fx:delay, mix:<musician_id>, solo, house,
 * or solo `stem:<stem_id>` (CORE-API 11, 2026-11-30 player phase 4) */
const source = (x: unknown) =>
  str(x) && /^(in:\d+|grp:[a-z0-9-]+|click|guide|fx:(reverb|delay)|mix:[a-z0-9-]+|solo|house|stem:[a-z0-9-]+)$/.test(x);
/** a source in a mix: a stem is solo only, never in a mix or a patch (CORE-API 11, 2026-11-30 player phase 4) */
const mixSource = (x: unknown) => source(x) && !(str(x) && x.startsWith("stem:"));
const mixSourceList = (x: unknown) => Array.isArray(x) && x.every(mixSource);
/** a cue pack is a folder name under `<library>/cues/`, as the engine reads it: not empty, and no path in it */
const packName = (x: unknown) => str(x) && x.trim() !== "" && !/[/\\:]/.test(x);
/** the spoken cues (CORE-API 11, 2026-11-30 player phase 5): db null..0, default -6 */
const cues = (x: unknown) => isObj(x) && bool(x.on) && packName(x.pack) && (x.db === null || inRange(-60, 0)(x.db));
/** the show's settings: a fade length (500..15000 ms) and/or the cues, at least one */
const player = (x: unknown) => isObj(x) && (x.fade_ms !== undefined || x.cues !== undefined) &&
  (x.fade_ms === undefined || inRange(500, 15_000)(x.fade_ms)) && (x.cues === undefined || cues(x.cues));
/** exactly one of two fields (CORE-API 11: a section or a block, a position or an arrangement position) */
const oneOfFields = (x: Obj, a: string, b: string) => (x[a] === undefined) !== (x[b] === undefined);
/** `setlist.select`: exactly one of `index` and `item_id` (CORE-API 11, 2026-11-30) */
const indexOrItem = (x: Obj) => oneOfFields(x, "index", "item_id") &&
  (x.index === undefined || int(x.index)) && (x.item_id === undefined || str(x.item_id));
/** `tracks.set_stem`: at least one of db (null..+10) and mute */
const stemChange = (x: Obj) => (x.db !== undefined || x.mute !== undefined) &&
  (x.db === undefined || x.db === null || inRange(-60, 10)(x.db)) && (x.mute === undefined || bool(x.mute));
/** `transport.jump`: exactly one of section_id and block_id */
const jumpTarget = (x: Obj) => oneOfFields(x, "section_id", "block_id") &&
  (x.section_id === undefined || str(x.section_id)) && (x.block_id === undefined || str(x.block_id));
/** `transport.seek`: exactly one of position and arr_position */
const seekTarget = (x: Obj) => oneOfFields(x, "position", "arr_position") &&
  (x.position === undefined || inRange(0, Number.MAX_SAFE_INTEGER)(x.position)) &&
  (x.arr_position === undefined || inRange(0, Number.MAX_SAFE_INTEGER)(x.arr_position));
/** `pad.set` key: a key name or "follow" (CORE-API 11, 2026-11-30 player phase 4) */
const padKey = oneOf("follow", "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B");
const tone = oneOf("warmer", "natural", "brighter");
const audioTransport = oneOf("websocket", "webrtc");
const mus = oneOf("musician", "leader");

type Spec = Record<string, (x: unknown) => boolean>;
const SPECS: Record<ClientMsg["type"], Spec> = {
  hello: { client: (x) => isObj(x) && str(x.app) && str(x.version) && str(x.ua), token: opt((x) => x === null || str(x)) },
  ping: { t_client: num },
  join: { musician_id: str, token: opt((x) => x === null || str(x)), password: opt(str) },
  pin: { role: oneOf("leader", "engineer"), pin: str },
  leave: {},
  "audio.ticket": {},
  "rtc.offer": { sdp: str },
  set_send: { source: mixSource, db: sendDb },
  set_mute: { source: mixSource, on: bool },
  set_pan: { source: mixSource, pos: inRange(-1, 1) },
  set_master: { db: masterDb },
  set_me: { sources: mixSourceList },
  more_me: { step: oneOf(1, -1) },
  set_tone: { tone },
  reset_mix: {},
  set_buffer: { mode: oneOf("safer", "balanced", "faster") },
  stats: { buffer_ms: num, target_ms: num, underruns: num, late: num, lost: num, played: num, rtt_ms: num, output_latency_ms: dbOrNull, latency_ms: opt(dbOrNull), transport: opt(audioTransport) },
  "transport.play": { from_section: opt(str) },
  "transport.cue": { song_id: str, from_section: opt(str) },
  "transport.stop": { when: oneOf("now", "bar", "section_end", "fade"), fade_ms: opt(inRange(500, 15_000)) },
  "transport.jump": { at: oneOf("bar", "beat", "now", "section_end") },
  "transport.loop": { section_id: str, on: bool },
  "transport.seek": {},
  "transport.vamp": { on: bool },
  "transport.cancel": { queue_id: int },
  "transport.repeat": { mode: oneOf("off", "once", "keep"), section_id: opt(str) },
  "transport.unfade": {},
  "transport.go_next": { fade_ms: opt(inRange(500, 15_000)) },
  "transport.click": { on: bool, bpm: opt(inRange(20, 300)), beats: opt(inRange(2, 12)) },
  "setlist.select": { setlist_id: str, index: opt(int), item_id: opt(str) },
  "setlist.next": {},
  "setlist.prev": {},
  "tracks.set_group_level": { group: str, db: dbOrNull },
  "tracks.set_group_mute": { group: str, on: bool },
  "tracks.set_stem": { song_id: str, stem_id: str },
  "tracks.keep_stems": { song_id: str },
  "tracks.reset_stems": { song_id: str },
  "pad.set": {
    on: opt(bool), pad_id: opt(str), key: opt(padKey), db: opt((x) => x === null || inRange(-60, 0)(x)), fade_ms: opt(inRange(500, 15_000)),
  },
  "mix.set_send": { musician_id: str, source: mixSource, db: sendDb },
  "mix.set_mute": { musician_id: str, source: mixSource, on: bool },
  "mix.set_pan": { musician_id: str, source: mixSource, pos: inRange(-1, 1) },
  "mix.set_master": { musician_id: str, db: masterDb },
  "mix.set_me": { musician_id: str, sources: mixSourceList },
  "mix.set_default": { musician_id: str },
  "mix.set_tone": { musician_id: str, tone },
  "strip.set_fx_send": { input: int, fx: oneOf("reverb", "delay"), db: dbOrNull },
  "strip.set": { input: int, module_id: str, param: str, value: (x) => num(x) || bool(x) || str(x) },
  "strip.activity": { input: int, module_id: str, on: bool },
  "fx.set": { fx: oneOf("reverb", "delay"), param: str, value: (x) => num(x) || str(x) },
  "routing.set": { patch: isObj },
  "routing.confirm": { token: str },
  "safety.set": {
    musician_id: opt(str), ceiling_db: opt(inRange(-12, 0)), safe_start_db: opt(inRange(-40, 0)), fade_in_ms: opt(inRange(500, 10_000)),
  },
  "house.set_delay": { ms: inRange(0, 100) },
  fade_all_ears: {},
  unfade_all_ears: {},
  "solo.set": { source, musician_id: (x) => x === null || str(x), on: bool },
  "stage.lock": { on: bool },
  "musician.add": { name: str, role: opt(mus) },
  "musician.rename": { musician_id: str, name: str },
  "musician.remove": { musician_id: str },
  "musician.set_role": { musician_id: str, role: mus },
  "musician.release": { musician_id: str },
  "pins.set": { leader_pin: opt(str), engineer_pin: opt(str) },
  "settings.set": { wifi_name: opt(str), band_password: opt(str), join_host: opt(str), import_roots: opt(strList), player: opt(player) },
  "device.select": { device: isObj },
  "song.import": { path: str },
  "song.save": { song: isObj },
  "song.delete": { song_id: str },
  "song.waveform": { song_id: str },
  "song.render_copy": {
    song_id: str,
    // -6..6 semitones, 75..125 percent, whole semitones, and not both neutral (CORE-API 11, 2026-11-30 player phase 6)
    semitones: (x) => int(x) && inRange(-6, 6)(x),
    tempo_pct: inRange(75, 125),
  },
  "song.render_cancel": {},
  "library.browse": { path: opt((x) => x === null || str(x)) },
  "setlist.save": { setlist: isObj },
  "setlist.delete": { setlist_id: str },
  "library.set_path": { path: str },
  "library.set_groups": { groups: (x) => Array.isArray(x) && x.every((g) => isObj(g) && str(g.id) && str(g.name)) },
  "midi.set": { in_port: opt((x) => x === null || str(x)), out_port: opt((x) => x === null || str(x)), map: opt(isObj) },
  "midi.learn": { on: bool },
  "message.send": { to: (x) => x === null || str(x), text: str },
  "message.seen": { message_id: str },
};

export function isClientMsg(x: unknown): x is ClientMsg {
  if (!isObj(x) || !int(x.v) || !str(x.type) || !Object.hasOwn(SPECS, x.type)) return false;
  if (x.id !== undefined && !int(x.id)) return false;
  if (x.type === "setlist.select" && !indexOrItem(x)) return false;
  if (x.type === "transport.jump" && !jumpTarget(x)) return false;
  if (x.type === "transport.seek" && !seekTarget(x)) return false;
  // a fade length belongs to `when: "fade"` alone (CORE-API 11, 2026-11-30 player phase 2)
  if (x.type === "transport.stop" && x.when !== "fade" && x.fade_ms !== undefined) return false;
  if (x.type === "tracks.set_stem" && !stemChange(x)) return false;
  // a copy in another key or tempo, not both neutral (CORE-API 11, 2026-11-30 player phase 6)
  if (x.type === "song.render_copy" && x.semitones === 0 && x.tempo_pct === 100) return false;
  const spec = SPECS[x.type as ClientMsg["type"]];
  return Object.entries(spec).every(([k, ok]) => ok(x[k]));
}
