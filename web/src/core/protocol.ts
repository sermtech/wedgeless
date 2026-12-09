// Types for every CORE-API message, plus the SONG-PACKAGE, ROUTING and MIDI documents.
// Source of truth: docs/contracts/*.md. Change the contract first, then this file.

export const PROTOCOL_VERSION = 1;

// ---- ids and enums ----

/** in:<n>, grp:<id>, click, guide, fx:reverb, fx:delay, mix:<musician_id>, solo (CORE-API section 4) */
export type SourceId = string;

export const ERROR_CODES = [
  "bad_message", "unknown_type", "version_unsupported", "not_allowed", "stage_locked", "not_found",
  "unknown_source", "out_of_range", "needs_confirm", "busy", "not_playing", "device_error", "pin_wrong",
  "pin_locked", "pin_not_set", "needs_review", "password_wrong",
] as const;
export type ErrorCode = (typeof ERROR_CODES)[number];
export type DeviceErrorReason = "lost" | "rate" | "mismatch" | "open_failed";

export type Role = "musician" | "leader" | "engineer";
export type MusicianRole = "musician" | "leader";
export type Tone = "warmer" | "natural" | "brighter";
export type BufferMode = "safer" | "balanced" | "faster";
/** the path a phone's audio arrives on (CORE-API 11, 2026-11-28): `/audio` over the socket, or the WebRTC data channel */
export type AudioTransport = "websocket" | "webrtc";
export type StopWhen = "now" | "bar" | "section_end" | "fade";
/** `section_end` (CORE-API 11, 2026-11-30 player phase 2): the end of the section that plays */
export type JumpAt = "bar" | "beat" | "now" | "section_end";
/** what a section does at its end (CORE-API 11, 2026-11-30): `off` lets it end and go on */
export type RepeatMode = "off" | "once" | "keep";
export type FxName = "reverb" | "delay";
export type AlertLevel = "info" | "warn" | "danger";

// ---- state shapes (section 5.4) ----

export interface SendState { db: number | null; mute: boolean; pan: number }
export interface Mix {
  sends: Record<SourceId, SendState>;
  me: SourceId[];
  master_db: number | null;
  tone: Tone;
  ceiling_db: number;
  buffer: BufferMode;
}

/** `click` is the click on its own after a `click_on` item or `transport.click` (CORE-API 11, 2026-11-30 phase 3) */
export type TransportMode = "stopped" | "count_in" | "playing" | "looping" | "vamping" | "click";
export interface PendingAction {
  type: "jump" | "loop" | "stop" | "next_item" | "vamp_exit" | "fade_out" | "go_next"; // CORE-API change log, phases 2 and 3
  section_id?: string;
  at_sample?: number;
  [k: string]: unknown;
}
/** one queued action (CORE-API 11, 2026-11-30 player phase 2): `id` only grows, `by` is who pressed it, and
 * `bars_left` is the whole bars until it happens (0 in the last bar, null when it is not known) */
interface QueueBase { id: number; by: string | null; bars_left: number | null }
export interface QueueJump extends QueueBase { type: "jump"; section_id: string; at_sample: number }
export interface QueueStop extends QueueBase { type: "stop"; at_sample: number }
export interface QueueNextItem extends QueueBase { type: "next_item"; index: number; item_id: string; song_id: string }
/** `transport.go_next` before it starts (CORE-API 11, 2026-11-30 player phase 3); it can be cancelled */
export interface QueueGoNext extends QueueBase { type: "go_next"; item_id: string; song_id: string }
export interface QueueFadeOut extends QueueBase { type: "fade_out"; ms_left?: number }
export type QueueEntry = QueueJump | QueueStop | QueueNextItem | QueueGoNext | QueueFadeOut;

/** a running crossfade or overlap; the incoming song is the playing one (CORE-API 11, 2026-11-30 player phase 3) */
export interface TransitionState { kind: "crossfade" | "overlap"; from_song_id: string; ms_left: number }
/** the block of an arrangement that plays (CORE-API 11, 2026-11-30 player phase 5) */
export interface BlockState { id: string; index: number; count: number }

/** a repeat beside the queue: `passes` is how many times the section has played since it began, 1 in the first pass */
export interface RepeatState { section_id: string; mode: "once" | "keep"; passes: number }

export interface Transport {
  state: TransportMode;
  song_id: string | null;
  setlist_id: string | null;
  index: number | null;
  /** the setlist item playing or ready (null for a cued song, CORE-API 11, 2026-11-30 player phase 0) */
  item_id: string | null;
  /** true while a start waits for its audio: it stands at its start position, nothing of it has begun; absent or false
   * otherwise (CORE-API 11, 2026-11-30 a start waits for its audio) */
  waiting?: boolean;
  position: number;
  section_id: string | null;
  bar: number | null;
  beat: number | null;
  /** the queue in the order its entries will happen (`pending` stays for one release: an open page keeps working) */
  queue: QueueEntry[];
  repeat: RepeatState | null;
  pending: PendingAction | null;
  by: string | null;
  /** null, or the crossfade or overlap that runs now (CORE-API 11, 2026-11-30 player phase 3) */
  transition?: TransitionState | null;
  /** null, or the click running on its own while nothing plays: its tempo and beats to a bar (`bar`/`beat` are its
   * own grid's then; CORE-API 11, 2026-11-30 player phase 3) */
  click?: { bpm: number; beats: number } | null;
  /** the block of the item's arrangement that plays (phase 5; null without an arrangement) */
  block?: BlockState | null;
  /** where the playhead is in arrangement time, and how long the arrangement is (phase 5; null without one) */
  arr_position?: number | null;
  arr_length?: number | null;
}

export interface MusicianInfo { id: string; name: string; role: MusicianRole; joined: boolean }
export interface SetlistState { id: string | null; index: number | null; items: SetlistItem[] }
/** "Windows default" (CORE-API 11, 2026-11-30): the PC's own output for practice, one name everywhere */
export const WINDOWS_DEFAULT = "Windows default";
export interface DeviceStatus {
  ok: boolean; reason: string | null;
  /** why the device does not run, in plain words (CORE-API 11, 2026-11-30); both may be absent on an old server */
  message?: string | null;
  /** the endpoint that runs, when it is not the name in `patch.device` */
  opened?: string | null;
}
export interface SafetySettings { ceiling_db: number; safe_start_db: number; fade_in_ms: number }
/** the engineer's `state.safety`: the default every musician starts with, then each musician's own (`{default: S, <id>: S}`) */
export type SafetyBook = { default: SafetySettings } & Record<string, SafetySettings>;

/** wl-dsp chain document, schema 1 (CORE-API section 7); opaque to the UI core */
export type ChainDocument = Record<string, unknown>;
export interface FxState { flavor: string; params: Record<string, number> }

export interface PhoneState {
  musician?: { id: string; name: string; role: MusicianRole };
  mix?: Mix;
  transport: Transport;
  setlist: SetlistState;
  ears_faded: boolean;
  stage_locked: boolean;
  device: DeviceStatus;
  /** every library group's house mute (engineer and leader; CORE-API 11, 2026-11-30 player phase 0) */
  group_mutes?: Record<string, boolean>;
  /** the show's fade length and the spoken cues (engineer and leader; CORE-API 11, 2026-11-30 phases 2 and 5) */
  player?: { fade_ms?: number; cues?: CueSettings };
  /** the cue packs `<library>/cues/` offers, names sorted (engineer and leader; CORE-API 11, 2026-11-30 player phase 5) */
  cue_packs?: string[];
  /**
   * Hearing safety (CORE-API 8 and 11, 2026-11-27 wave 3): a musician's own settings, or the engineer's book. A phone
   * ramps its own output by its own settings after a sound gap.
   */
  safety?: SafetySettings | SafetyBook;
  /** what the transport can play: every joined phone's state carries it (CORE-API 11, 2026-11-27) */
  catalog?: CatalogState;
}
/** `state.catalog` (CORE-API section 11): what the transport can play, without the stems */
export interface CatalogSong {
  id: string; title: string; artist: string; key: string | null; bpm: number; length_samples: number;
  sections: CatalogSection[];
  /** the song's arrangements with each block's length (CORE-API 11, 2026-11-30 player phase 5) */
  arrangements?: CatalogArrangement[];
}
/** a section as the catalog lists it: where it starts and ends since CORE-API 11, 2026-12-01 (an older server says neither) */
export interface CatalogSection { id: string; kind: SectionKind; label: string; start_sample?: number; end_sample?: number }
/** `catalog` arrangements: the blocks in order, each with its section and its length in samples */
export interface CatalogArrangement { id: string; name: string; blocks: { id: string; section_id: string; length_samples: number }[] }
/** the spoken cue settings (engineer; CORE-API 11, 2026-11-30 player phase 5): off by default, db null..0 */
export interface CueSettings { on: boolean; pack: string; db: number | null }
/** the pad (CORE-API 11, 2026-11-30 player phase 4) */
export interface PadSound { id: string; keys: string[] }
export interface PadState {
  on: boolean; pad_id: string | null; key: string; db: number | null; fade_ms: number;
  /** the key it plays now (after `follow`), or null */
  now_key: string | null;
  /** null, or why there is no sound (a missing key, a song without a key) */
  problem: string | null;
}
/** live stem levels of a song: only what differs from the song itself (CORE-API 11, 2026-11-30 player phase 4) */
export type StemLevels = Record<string, Record<string, { db: number | null; mute: boolean }>>;
export interface CatalogState { songs: CatalogSong[]; setlists: { id: string; name: string }[] }
/** how a device's exclusive mode is chosen (CORE-API 11, 2026-11-27 wave 2): FlexASIO / a WASAPI endpoint / any other driver */
export type ExclusiveMode = "settable" | "shared_only" | "driver";
/** an audio device the PC offers (engineer `state.devices`) */
export interface DeviceInfo { driver: Device["driver"]; name: string; inputs: number; outputs: number; rates: number[]; exclusive: ExclusiveMode }
export interface MidiPorts { in: string[]; out: string[] }
/** the addresses phones open (`http_url` is the plain door, no certificate), the WiFi, and the band password (engineer `state.join`) */
export interface JoinInfo { url: string; http_url: string; wifi_name: string | null; band_password: string; candidates?: string[]; join_host?: string | null }

export interface EngineerState extends PhoneState {
  mixes: Record<string, Mix>;
  strips: Record<string, ChainDocument>;
  fx: Record<FxName, FxState>;
  /** the shared effect sends per input (CORE-API change log, wave C); an input or an effect missing here is off */
  fx_sends?: Record<string, Partial<Record<FxName, number | null>>>;
  group_levels: Record<string, number | null>;
  patch: Patch;
  /** the whole safety book (a phone's `state.safety` is its own settings instead, CORE-API 8) */
  safety: SafetyBook;
  musicians: MusicianInfo[];
  midi: MidiSettings;
  library_path: string;
  catalog: CatalogState;
  devices: DeviceInfo[];
  midi_ports: MidiPorts;
  join: JoinInfo;
  library_groups?: { id: string; name: string }[];
  /** the folders `song.import` and `library.browse` may read: the setting, then the library folder (CORE-API section 11, 2026-11-27) */
  import_roots?: string[];
  /** the live stem levels per song (CORE-API 11, 2026-11-30 player phase 4) */
  stem_levels?: StemLevels;
  /** the pad sounds in the library, and the pad's own state (phases 4) */
  pads?: PadSound[];
  pad?: PadState;
}

export interface MidiSettings {
  in_port: string | null; out_port: string | null; map: MidiMap;
  /** MIDI learn is on (engineer only; CORE-API 11, 2026-11-30 player phase 2) */
  learning?: boolean;
}

// ---- client to server (sections 5.1 to 5.3) ----

interface Base<T extends string> { v: number; type: T; id?: number }

export interface HelloMsg extends Base<"hello"> { client: { app: string; version: string; ua: string }; token?: string | null }
export interface PingMsg extends Base<"ping"> { t_client: number }
export interface JoinMsg extends Base<"join"> { musician_id: string; token?: string | null; password?: string }
export interface PinMsg extends Base<"pin"> { role: "leader" | "engineer"; pin: string }
/** `leave` (CORE-API 5.1, 11): gives the seat back at once; the socket stays open, not joined */
export interface LeaveMsg extends Base<"leave"> {}
export interface AudioTicketMsg extends Base<"audio.ticket"> {}
/** `rtc.offer` (CORE-API 5.1, 11 2026-11-28): the phone's SDP; the reply's `sdp` is the server's answer */
export interface RtcOfferMsg extends Base<"rtc.offer"> { sdp: string }
export interface SetSendMsg extends Base<"set_send"> { source: SourceId; db: number | null }
export interface SetMuteMsg extends Base<"set_mute"> { source: SourceId; on: boolean }
export interface SetPanMsg extends Base<"set_pan"> { source: SourceId; pos: number }
export interface SetMasterMsg extends Base<"set_master"> { db: number | null }
export interface SetMeMsg extends Base<"set_me"> { sources: SourceId[] }
export interface MoreMeMsg extends Base<"more_me"> { step: 1 | -1 }
export interface SetToneMsg extends Base<"set_tone"> { tone: Tone }
export interface SetBufferMsg extends Base<"set_buffer"> { mode: BufferMode }
export interface ClientStatsMsg extends Base<"stats"> {
  buffer_ms: number; target_ms: number; underruns: number; late: number; lost: number; played: number;
  rtt_ms: number; output_latency_ms: number | null;
  /** the phone's own ear delay (CORE-API 11, 2026-11-27 wave 3); null while it has no figure */
  latency_ms: number | null;
  /** the path its audio arrives on now (CORE-API 11, 2026-11-28); an old phone omits it */
  transport?: AudioTransport;
}

export interface TransportPlayMsg extends Base<"transport.play"> { from_section?: string }
export interface TransportCueMsg extends Base<"transport.cue"> { song_id: string; from_section?: string }
export interface TransportStopMsg extends Base<"transport.stop"> { when: StopWhen; fade_ms?: number }
/** `transport.jump`: exactly one of a section and an arrangement block (CORE-API 11, 2026-11-30 phases 2 and 5) */
export interface TransportJumpMsg extends Base<"transport.jump"> { section_id?: string; block_id?: string; at: JumpAt }
export interface TransportLoopMsg extends Base<"transport.loop"> { section_id: string; on: boolean }
/** `transport.seek`: exactly one of a song position and an arrangement position (phase 5) */
export interface TransportSeekMsg extends Base<"transport.seek"> { position?: number; arr_position?: number }
/** `transport.go_next` (phase 3): a crossfade to the next item now, at the next bar line */
export interface TransportGoNextMsg extends Base<"transport.go_next"> { fade_ms?: number }
/** `transport.click` (phase 3): the click on its own, stopped only, else busy */
export interface TransportClickMsg extends Base<"transport.click"> { on: boolean; bpm?: number; beats?: number }
/** `tracks.set_stem` (phase 4): the level and mute of one stem; at least one of the two */
export interface TracksSetStemMsg extends Base<"tracks.set_stem"> { song_id: string; stem_id: string; db?: number | null; mute?: boolean }
export interface TracksKeepStemsMsg extends Base<"tracks.keep_stems"> { song_id: string }
export interface TracksResetStemsMsg extends Base<"tracks.reset_stems"> { song_id: string }
/** `pad.set` (phase 4): on or off, the sound, the key (`follow` follows the song), the level and the fade */
export interface PadSetMsg extends Base<"pad.set"> { on?: boolean; pad_id?: string; key?: string; db?: number | null; fade_ms?: number }
/** `song.render_copy` (phase 6): a copy in another key or tempo; -6..6 semitones and 75..125 percent, not both neutral */
export interface SongRenderCopyMsg extends Base<"song.render_copy"> { song_id: string; semitones: number; tempo_pct: number }
export interface SongRenderCancelMsg extends Base<"song.render_cancel"> {}
export interface TransportVampMsg extends Base<"transport.vamp"> { on: boolean }
/** `transport.cancel` (CORE-API 11, 2026-11-30 player phase 2): drops that queued jump, stop or next item */
export interface TransportCancelMsg extends Base<"transport.cancel"> { queue_id: number }
/** `transport.repeat` (CORE-API 11, 2026-11-30 player phase 2): `keep` or `once` on the playing section unless named */
export interface TransportRepeatMsg extends Base<"transport.repeat"> { mode: RepeatMode; section_id?: string }
/** `transport.unfade` (CORE-API 11, 2026-11-30 player phase 2): brings the tracks back while they fade out */
export interface TransportUnfadeMsg extends Base<"transport.unfade"> {}
/** `setlist.select`: exactly one of `index` and `item_id`, else bad_message (CORE-API 11, 2026-11-30) */
export interface SetlistSelectMsg extends Base<"setlist.select"> { setlist_id: string; index?: number; item_id?: string }
export interface SetlistNextMsg extends Base<"setlist.next"> {}
export interface SetlistPrevMsg extends Base<"setlist.prev"> {}
export interface TracksSetGroupLevelMsg extends Base<"tracks.set_group_level"> { group: string; db: number | null }
/** `tracks.set_group_mute` (CORE-API 11, 2026-11-30 player phase 0): silent in the house, the level kept */
export interface TracksSetGroupMuteMsg extends Base<"tracks.set_group_mute"> { group: string; on: boolean }
/** `midi.learn` (engineer; CORE-API 11, 2026-11-30 player phase 2): while on, MIDI input runs no action */
export interface MidiLearnMsg extends Base<"midi.learn"> { on: boolean }
/** `message.send` (CORE-API 11, 2026-11-27 wave 3): engineer or leader; `to: null` is every joined phone except the sender's own */
export interface MessageSendMsg extends Base<"message.send"> { to: string | null; text: string }
/** `message.seen` (CORE-API 11, 2026-11-27 wave 3): this phone has shown the message */
export interface MessageSeenMsg extends Base<"message.seen"> { message_id: string }

export interface ResetMixMsg extends Base<"reset_mix"> {}
export interface MixSetSendMsg extends Base<"mix.set_send"> { musician_id: string; source: SourceId; db: number | null }
export interface MixSetMuteMsg extends Base<"mix.set_mute"> { musician_id: string; source: SourceId; on: boolean }
export interface MixSetPanMsg extends Base<"mix.set_pan"> { musician_id: string; source: SourceId; pos: number }
export interface MixSetMasterMsg extends Base<"mix.set_master"> { musician_id: string; db: number | null }
export interface MixSetMeMsg extends Base<"mix.set_me"> { musician_id: string; sources: SourceId[] }
export interface MixSetDefaultMsg extends Base<"mix.set_default"> { musician_id: string }
export interface MixSetToneMsg extends Base<"mix.set_tone"> { musician_id: string; tone: Tone }
export interface StripSetFxSendMsg extends Base<"strip.set_fx_send"> { input: number; fx: FxName; db: number | null }
export interface StripSetMsg extends Base<"strip.set"> { input: number; module_id: string; param: string; value: number | boolean | string }
export interface StripActivityMsg extends Base<"strip.activity"> { input: number; module_id: string; on: boolean }
export interface FxSetMsg extends Base<"fx.set"> { fx: FxName; param: string; value: number | string }
export interface RoutingSetMsg extends Base<"routing.set"> { patch: Patch }
export interface RoutingConfirmMsg extends Base<"routing.confirm"> { token: string }
export interface SafetySetMsg extends Base<"safety.set"> { musician_id?: string; ceiling_db?: number; safe_start_db?: number; fade_in_ms?: number }
export interface HouseSetDelayMsg extends Base<"house.set_delay"> { ms: number }
export interface FadeAllEarsMsg extends Base<"fade_all_ears"> {}
export interface UnfadeAllEarsMsg extends Base<"unfade_all_ears"> {}
export interface SoloSetMsg extends Base<"solo.set"> { source: SourceId; musician_id: string | null; on: boolean }
export interface StageLockMsg extends Base<"stage.lock"> { on: boolean }
export interface MusicianAddMsg extends Base<"musician.add"> { name: string; role?: MusicianRole }
export interface MusicianRenameMsg extends Base<"musician.rename"> { musician_id: string; name: string }
export interface MusicianRemoveMsg extends Base<"musician.remove"> { musician_id: string }
export interface MusicianSetRoleMsg extends Base<"musician.set_role"> { musician_id: string; role: MusicianRole }
export interface MusicianReleaseMsg extends Base<"musician.release"> { musician_id: string }
export interface PinsSetMsg extends Base<"pins.set"> { leader_pin?: string; engineer_pin?: string }
export interface SettingsSetMsg extends Base<"settings.set"> {
  wifi_name?: string; band_password?: string; join_host?: string; import_roots?: string[];
  /** the show's fade length (500..15000 ms) and the spoken cues, saved (CORE-API 11, 2026-11-30 phases 2 and 5) */
  player?: { fade_ms?: number; cues?: CueSettings };
}
export interface DeviceSelectMsg extends Base<"device.select"> { device: Device }
export interface SongImportMsg extends Base<"song.import"> { path: string }
export interface SongSaveMsg extends Base<"song.save"> { song: Song }
export interface SongDeleteMsg extends Base<"song.delete"> { song_id: string }
export interface SongWaveformMsg extends Base<"song.waveform"> { song_id: string }
export interface LibraryBrowseMsg extends Base<"library.browse"> { path?: string | null }
export interface SetlistSaveMsg extends Base<"setlist.save"> { setlist: Setlist }
export interface SetlistDeleteMsg extends Base<"setlist.delete"> { setlist_id: string }
export interface LibrarySetPathMsg extends Base<"library.set_path"> { path: string }
export interface LibrarySetGroupsMsg extends Base<"library.set_groups"> { groups: LibraryGroup[] }
export interface MidiSetMsg extends Base<"midi.set"> { in_port?: string | null; out_port?: string | null; map?: MidiMap }

export type ClientMsg =
  | HelloMsg | PingMsg | JoinMsg | PinMsg | LeaveMsg | AudioTicketMsg | RtcOfferMsg | SetSendMsg | SetMuteMsg | SetPanMsg | SetMasterMsg
  | SetMeMsg | MoreMeMsg | SetToneMsg | SetBufferMsg | ClientStatsMsg | ResetMixMsg
  | TransportPlayMsg | TransportCueMsg | TransportStopMsg | TransportJumpMsg | TransportLoopMsg | TransportSeekMsg | TransportVampMsg
  | TransportCancelMsg | TransportRepeatMsg | TransportUnfadeMsg | TransportGoNextMsg | TransportClickMsg
  | TracksSetStemMsg | TracksKeepStemsMsg | TracksResetStemsMsg | PadSetMsg | SongRenderCopyMsg | SongRenderCancelMsg
  | SetlistSelectMsg | SetlistNextMsg | SetlistPrevMsg | TracksSetGroupLevelMsg | TracksSetGroupMuteMsg | MidiLearnMsg | MessageSendMsg | MessageSeenMsg
  | MixSetSendMsg | MixSetMuteMsg | MixSetPanMsg | MixSetMasterMsg | MixSetMeMsg | MixSetDefaultMsg | MixSetToneMsg
  | StripSetMsg | StripSetFxSendMsg | StripActivityMsg
  | FxSetMsg | RoutingSetMsg | RoutingConfirmMsg | SafetySetMsg | HouseSetDelayMsg | FadeAllEarsMsg
  | UnfadeAllEarsMsg | SoloSetMsg | StageLockMsg | MusicianAddMsg | MusicianRenameMsg | MusicianRemoveMsg
  | MusicianSetRoleMsg | MusicianReleaseMsg | PinsSetMsg | SettingsSetMsg | DeviceSelectMsg | SongImportMsg | SongSaveMsg
  | SetlistSaveMsg | SetlistDeleteMsg | LibrarySetPathMsg | LibrarySetGroupsMsg | MidiSetMsg | SongDeleteMsg | SongWaveformMsg | LibraryBrowseMsg
  | SongRenderCopyMsg | SongRenderCancelMsg;

export type ClientMsgType = ClientMsg["type"];

// ---- server to client (sections 3 and 5.4) ----

/** reply to a command; result fields (applied_db, token, ticket, musician_id, song, warnings, ...) sit beside re */
export interface OkMsg { v: number; type: "ok"; re: number; [result: string]: unknown }
export interface ErrorMsg {
  v: number; type: "error"; re: number | null; code: ErrorCode; message: string;
  reason?: DeviceErrorReason; token?: string; outputs?: number[]; [extra: string]: unknown;
}
export interface WelcomeMsg {
  v: number; type: "welcome"; server_version: string; protocol: number; musicians: MusicianInfo[];
  role: Role | null; musician_id: string | null;
}
export interface StateMsg extends PhoneState, Partial<Omit<EngineerState, keyof PhoneState>> { v: number; type: "state" }
export interface DeltaChange { path: (string | number)[]; value: unknown }
export interface DeltaMsg { v: number; type: "delta"; seq: number; changes: DeltaChange[] }
export interface TransportMsg extends Transport { v: number; type: "transport" }
export interface PhoneStats {
  musician_id: string; buffer_ms: number; underruns: number; lost: number; rtt_ms: number;
  output_latency_ms: number | null; latency_ms: number | null; last_seen: number;
  /** the path the phone's audio arrives on (CORE-API 11, 2026-11-28); null while it reports none */
  transport?: AudioTransport | null;
}
export interface ServerStatsMsg { v: number; type: "stats"; phones: PhoneStats[] }
/** engineer meters, 15 Hz (CORE-API section 11): peak dB, null for silence */
export interface EngineerMeters {
  inputs: Record<string, number | null>;
  groups: Record<string, number | null>;
  /** each group BEFORE its house level and mute, which is what the ears hear (CORE-API 11, 2026-11-30 player
   * phase 0); an engine from before it omits this */
  group_sources?: Record<string, number | null>;
  mixes: Record<string, [number | null, number | null]>;
  limiter_gr: Record<string, number>;
  /** each stem of the playing song after its level (CORE-API 11, 2026-11-30 player phase 4) */
  stems?: Record<string, number | null>;
}
/** phone meters, 10 Hz: its own mix only */
export interface PhoneMeters {
  sources: Record<string, number | null>;
  mix: [number | null, number | null];
}
export type MetersMsg = ({ v: number; type: "meters" }) & (EngineerMeters | PhoneMeters);
export interface AlertMsg { v: number; type: "alert"; level: AlertLevel; text: string }
/** one row of `library.browse`: a folder (with the WAV / AIFF files directly in it) or a ZIP; `song_id`: the saved
 * song imported from it, else null (CORE-API section 11, 2026-11-27 owner decisions) */
export interface BrowseEntry { name: string; path: string; kind: "folder" | "zip"; stems: number; song_id: string | null }
/** `library.browse` reply: `path: null` lists the import roots; `parent: null` at a root */
export interface BrowseResult { path: string | null; parent: string | null; entries: BrowseEntry[] }
/** the `import` push while `song.import` runs (CORE-API section 11, 2026-11-27) */
export interface ImportProgress {
  path: string; state: "running" | "done" | "failed"; stem: string | null; index: number; total: number; percent: number;
}
export interface ImportMsg extends ImportProgress { v: number; type: "import" }
/** a `message` push: a message shown over the top of a phone's screen for 5 s, never moving a fader */
export interface PhoneMessage { message_id: string; from: string; text: string }
export interface MessageMsg extends PhoneMessage { v: number; type: "message" }
/** a `message_seen` push: a phone has shown the message this socket sent */
export interface MessageSeenPush { v: number; type: "message_seen"; message_id: string; musician_id: string }
/** a `midi.input` push (CORE-API 11, 2026-11-30 player phase 2, amended): while MIDI learn is on, the last message
 * as it arrived. The envelope's `type` is the message name, so the MIDI kind sits in `input.type`; `number` is null
 * for a program change, `value` is the velocity, the CC value or the program. */
export type MidiInputKind = "note_on" | "cc" | "pc";
export interface MidiInput { type: MidiInputKind; channel: number; number: number | null; value: number }
export interface MidiInputMsg { v: number; type: "midi.input"; input: MidiInput }
/** the `message.send` reply: the message id (for `message.seen`) and the musicians it went to */
export interface SentMessage { message_id: string; to: string[] }
/** `song.waveform` reply: the loudest sample of any stem except click and guide in each of `bins` equal slices of the
 * song, 0..255 (1000 bins, worked out once and kept as waveform.json in the song folder) */
export interface Waveform { length_samples: number; bins: number; peaks: number[] }
export interface PongMsg { v: number; type: "pong"; t_client: number; t_server_us: number }

export type ServerMsg =
  | OkMsg | ErrorMsg | WelcomeMsg | StateMsg | DeltaMsg | TransportMsg | ServerStatsMsg | MetersMsg | AlertMsg | PongMsg | ImportMsg
  | MessageMsg | MessageSeenPush | MidiInputMsg;

// ---- SONG-PACKAGE ----

export type StemRole =
  | "click" | "guide" | "drums" | "percussion" | "bass" | "keys" | "synth" | "guitar" | "vocals" | "pad" | "fx" | "other";
export interface LibraryGroup { id: string; name: string }
export interface Library { schema: 1; groups: LibraryGroup[] }
export interface TempoEntry { at_sample: number; bpm: number; ts: [number, number] }
export interface Stem {
  id: string; file: string; name: string; channels: 1 | 2; role: StemRole | null; group: string | null;
  /** null is off (null..+10, CORE-API 11, 2026-12-01) */
  default_db: number | null; pan: number; house: boolean;
  /** starts muted (SONG-PACKAGE 3; CORE-API 11, 2026-11-30 player phase 4) */
  mute?: boolean;
}
/** one block of an arrangement (SONG-PACKAGE 3): bars are 1-based and inside the section; `early_beats` keeps a pickup */
export interface ArrangementBlock { id: string; section_id: string; from_bar?: number; to_bar?: number; early_beats?: number }
export interface Arrangement { id: string; name: string; blocks: ArrangementBlock[] }
export type SectionKind =
  | "intro" | "verse" | "pre_chorus" | "chorus" | "bridge" | "interlude" | "tag" | "vamp" | "outro" | "custom";
export interface Section { id: string; kind: SectionKind; label: string; start_sample: number; end_sample: number }
export interface Song {
  schema: 1; id: string; title: string; artist: string; key: string | null; sample_rate: 48000;
  length_samples: number; first_downbeat_sample: number; tempo_map: TempoEntry[]; stems: Stem[];
  sections: Section[]; midi: { program: number | null };
  source: { kind: "import"; from: string; imported_at: string };
  /** default none (CORE-API 11, 2026-11-30 player phase 5) */
  arrangements?: Arrangement[];
}
export interface SetlistItem {
  /** `i1`, `i2`, ... by position, given by the server when it reads or saves a list without one; never changes
   * after that, also when the row's song changes (SONG-PACKAGE 5). A draft the desk has not saved yet has none. */
  id?: string;
  /** `crossfade`, `overlap` and `click_on` need `schema: 2` (CORE-API 11, 2026-11-30 player phase 3) */
  transition: "stop" | "auto_next" | "crossfade" | "overlap" | "click_on";
  /** 500..15000, default 5000, for a crossfade or an overlap */
  transition_ms?: number;
  /** the item ends at that section's end instead of the song's */
  end_section?: string | null;
  /** null plays the recording as it is; else the arrangement's blocks in order (phase 5) */
  arrangement_id?: string | null;
  song_id: string; count_in_bars: 0 | 1 | 2; start_section: string | null; notes: string;
}
export interface Setlist { schema: 1 | 2; id: string; name: string; items: SetlistItem[] }

// ---- ROUTING ----

export interface Device {
  driver: "asio" | "wasapi" | "coreaudio"; input_name: string; output_name: string; block: 64 | 128 | 256;
  /** FlexASIO only (ROUTING 1): true runs it exclusive, false shared; null (or absent) lets the driver's own file decide */
  exclusive?: boolean | null;
}
export interface PatchInput { in: number; name: string; role: string; color: string | null; stereo: boolean }
export interface PatchOutput { out: number; stereo: boolean; kind: "house" | "monitor" | "listen"; source: SourceId }
export interface PatchConfirmed { out: number; source: SourceId; at: string }
export interface Patch {
  schema: 1; device: Device; inputs: PatchInput[]; outputs: PatchOutput[]; house_delay_ms: number;
  /** written by the server only; a client that sends it gets bad_message */
  confirmed?: PatchConfirmed[];
}

// ---- MIDI ----

export interface MidiMatch { type: "note_on" | "cc" | "pc"; channel: number; number?: number; min_value?: number }
export interface MidiMapEntry { match: MidiMatch; action: string; args: Record<string, unknown> }
export interface MidiOut { channel: number; song_program: boolean; section_cc: number; kind_cc: number; stop_cc: number }
export interface MidiMap { schema: 1; in: MidiMapEntry[]; out: MidiOut }
