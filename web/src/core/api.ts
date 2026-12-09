// Player and MixApi exactly as CORE-API section 10; LeaderApi and DeskApi are the commands of 5.2 and 5.3.
// The implementations are in api-impl.ts (live) and mock.ts.

import type {
  AudioTransport, BrowseResult, CueSettings, ImportProgress, Device, FxName, LibraryGroup, MidiInput, MidiMap, Mix,
  MusicianRole, Patch, RepeatMode, SentMessage, Setlist, Song, StopWhen, JumpAt, Tone, Waveform,
} from "./protocol";

export type PlayerState = "idle" | "connecting" | "playing" | "reconnecting" | "server_lost";
export interface PlayerStats {
  buffer_ms: number; target_ms: number; underruns: number; late: number; lost: number;
  played: number; rtt_ms: number; latency_ms: number | null; output_latency_ms: number | null;
  /** which audio path runs: AudioWorklet ("fast") or the ScriptProcessor fallback ("basic") */
  audio_path?: "fast" | "basic";
  /** the path the audio arrives on now (CORE-API 11, 2026-11-28) */
  transport?: AudioTransport;
  /** WebRTC was chosen and its channel did not open: /audio carries the sound (the Connection sheet says so) */
  webrtc_failed?: boolean;
  /** the last packet carried the fade-in flag (the sound is rising after a start or an unfade) */
  fading_in?: boolean;
}
export interface Player {
  connect(baseUrl: string, musicianId: string): Promise<void>;   // /ws hello + join + audio.ticket, then /audio
  start(): Promise<void>;                                       // must run inside a user tap (browser rule)
  stop(): void;
  setBuffer(mode: "safer" | "balanced" | "faster"): void;
  onState(cb: (s: PlayerState) => void): () => void;            // returns an unsubscribe
  onStats(cb: (s: PlayerStats) => void): () => void;            // once a second
}
export interface MixApi {
  getMix(): Mix;                                                // Mix as in section 5.4
  setSend(source: string, db: number | null): Promise<number | null>;   // resolves to the applied value
  setMute(source: string, on: boolean): Promise<void>;
  setMe(sources: string[]): Promise<void>;
  setPan(source: string, pos: number): Promise<number>;           // resolves to the applied position (applied_pos)
  setMaster(db: number | null): Promise<number | null>;
  moreMe(step: 1 | -1): Promise<void>;
  setTone(t: "warmer" | "natural" | "brighter"): Promise<void>;
  /** back to the engineer's mix: the musician's saved default (reset_mix, CORE-API section 11) */
  resetMix(): Promise<void>;
  onMix(cb: (m: Mix) => void): () => void;
}

/** CORE-API 5.2: stage control; every call obeys the stage lock (rejects with code stage_locked), except
 * `sendMessage`, which is not stage control (CORE-API 11, 2026-11-27 wave 3). */
export interface LeaderApi {
  play(fromSection?: string): Promise<void>;
  cue(songId: string, fromSection?: string): Promise<void>;
  /** `fade` ramps the tracks out over `fadeMs` (500..15000, default the show setting, CORE-API 11, 2026-11-30) */
  stop(when: StopWhen, fadeMs?: number): Promise<void>;
  /** `at: "section_end"` waits for the end of the section that plays (CORE-API 11, 2026-11-30 player phase 2) */
  jump(sectionId: string, at: JumpAt): Promise<void>;
  /** transport.jump by block: a block of the playing item's arrangement (phase 5) */
  jumpBlock(blockId: string, at: JumpAt): Promise<void>;
  /** transport.go_next: a crossfade to the next item now, at the next bar line (500..15000 ms, default the show
   * setting); busy while a transition runs, not_found with no next item (phase 3) */
  goNext(fadeMs?: number): Promise<void>;
  /** transport.click: the click alone, stopped only (else busy); bpm 20..300, beats 2..12 default 4 (phase 3) */
  setClick(on: boolean, bpm?: number, beats?: number): Promise<void>;
  loop(sectionId: string, on: boolean): Promise<void>;
  /** transport.seek: the playhead moves to `position` samples at once (playing only, else not_playing) */
  seek(position: number): Promise<void>;
  /** transport.seek by arrangement position, while an arrangement plays (phase 5) */
  seekArr(position: number): Promise<void>;
  /** song.waveform: 1000 peaks 0..255 of the song; a read, so the stage lock does not apply */
  waveform(songId: string): Promise<Waveform>;
  vamp(on: boolean): Promise<void>;
  /** transport.cancel: drops that queued jump, stop or next item (a fade out cannot be cancelled: busy) */
  cancelQueued(queueId: number): Promise<void>;
  /** transport.repeat: `keep` or `once` on the playing section unless one is named; `off` lets it go on */
  repeat(mode: RepeatMode, sectionId?: string): Promise<void>;
  /** transport.unfade: brings the tracks back while they fade out (not fading: not_playing) */
  unfade(): Promise<void>;
  selectSetlistItem(setlistId: string, index: number): Promise<void>;
  /** the same row by the id a save keeps (setlist.select item_id, CORE-API 11, 2026-11-30) */
  selectSetlistItemById(setlistId: string, itemId: string): Promise<void>;
  nextItem(): Promise<void>;
  prevItem(): Promise<void>;
  setGroupLevel(group: string, db: number | null): Promise<void>;
  /** tracks.set_group_mute: silent in the house, the level kept (CORE-API 11, 2026-11-30 player phase 0) */
  setGroupMute(group: string, on: boolean): Promise<void>;
  /** pad.set: the pad's sound, key (`follow` follows the song), level and fade (phase 4); it obeys the stage lock */
  setPad(change: PadChange): Promise<void>;
  /** message.send: one message to a phone, or to every joined phone but this socket's own (`to: null`). The engineer
   * sends too (the desk has leader rights); a musician gets not_allowed; 1 to 80 characters, else out_of_range */
  sendMessage(to: string | null, text: string): Promise<SentMessage>;
}

export interface SafetyChange { musicianId?: string; ceilingDb?: number; safeStartDb?: number; fadeInMs?: number }
/** pad.set: what to change about the pad (CORE-API 11, 2026-11-30 player phase 4) */
export interface PadChange { on?: boolean; padId?: string; key?: string; db?: number | null; fadeMs?: number }
/** tracks.set_stem: at least one of the two (CORE-API 11, 2026-11-30 player phase 4) */
export interface StemChange { db?: number | null; mute?: boolean }

/** CORE-API 5.3: each command resolves with the reply's result fields. */
export interface DeskApi {
  setMixSend(musicianId: string, source: string, db: number | null): Promise<number | null>;
  setMixMute(musicianId: string, source: string, on: boolean): Promise<void>;
  setMixPan(musicianId: string, source: string, pos: number): Promise<number>;
  setMixMaster(musicianId: string, db: number | null): Promise<number | null>;
  setMixMe(musicianId: string, sources: string[]): Promise<void>;
  setMixTone(musicianId: string, tone: Tone): Promise<void>;
  /** saves the musician's current mix as the default "Engineer's mix" returns to (mix.set_default) */
  setMixDefault(musicianId: string): Promise<void>;
  setStrip(input: number, moduleId: string, param: string, value: number | boolean | string): Promise<void>;
  setStripActivity(input: number, moduleId: string, on: boolean): Promise<void>;
  setFx(fx: FxName, param: string, value: number | string): Promise<void>;
  /** the shared send of an input into an effect (strip.set_fx_send), db null..+6 */
  setFxSend(input: number, fx: FxName, db: number | null): Promise<void>;
  /** rejects with needs_confirm {token, outputs} when the patch needs a confirm */
  setRouting(patch: Patch): Promise<void>;
  confirmRouting(token: string): Promise<void>;
  setSafety(change: SafetyChange): Promise<void>;
  setHouseDelay(ms: number): Promise<void>;
  fadeAllEars(): Promise<void>;
  unfadeAllEars(): Promise<void>;
  setSolo(source: string, musicianId: string | null, on: boolean): Promise<void>;
  setStageLock(on: boolean): Promise<void>;
  addMusician(name: string, role?: MusicianRole): Promise<{ musician_id: string }>;
  renameMusician(musicianId: string, name: string): Promise<void>;
  removeMusician(musicianId: string): Promise<void>;
  setMusicianRole(musicianId: string, role: MusicianRole): Promise<void>;
  releaseMusician(musicianId: string): Promise<void>;
  setPins(pins: { leaderPin?: string; engineerPin?: string }): Promise<void>;
  /** the band password phones type to join (settings.set band_password) */
  setBandPassword(password: string): Promise<void>;
  /** which of the PC's addresses phones are told to join (settings.set join_host) */
  setJoinHost(host: string): Promise<void>;
  selectDevice(device: Device): Promise<void>;
  /** `updates`: the path was imported before, so the draft keeps that song's id and saving it replaces the song */
  importSong(path: string): Promise<{ song: Song; warnings: string[]; updates?: boolean }>;
  /** the `import` push while an import runs: which stem, and the percent of the whole import */
  onImportProgress(cb: (p: ImportProgress) => void): () => void;
  /** removes a saved song (or discards a draft); resolves with the names of the setlists it was taken out of. Rejects with busy while it plays or is in the loaded setlist */
  deleteSong(songId: string): Promise<{ setlists: string[] }>;
  /** folders and ZIPs inside the import roots (library.browse); no path lists the roots */
  browseLibrary(path?: string | null): Promise<BrowseResult>;
  /** the folders songs may be imported from (settings.set import_roots); the library folder is always one */
  setImportRoots(roots: string[]): Promise<void>;
  /** tracks.set_group_mute, as the leader sends it: the desk's "Ears only" */
  setGroupMute(group: string, on: boolean): Promise<void>;
  /** pad.set, as the leader sends it (phase 4) */
  setPad(change: PadChange): Promise<void>;
  /** the show's fade length (settings.set player.fade_ms, 500..15000; saved) */
  setPlayerFade(fadeMs: number): Promise<void>;
  /** the spoken cues (settings.set player.cues; saved, off by default) (phase 5) */
  setPlayerCues(cues: CueSettings): Promise<void>;
  /** tracks.set_stem: one stem's level and/or mute of a song, before its group (phase 4) */
  setStem(songId: string, stemId: string, change: StemChange): Promise<void>;
  /** tracks.keep_stems: saves the live stem levels into the song (phase 4) */
  keepStems(songId: string): Promise<void>;
  /** tracks.reset_stems: drops the live stem levels of a song (phase 4) */
  resetStems(songId: string): Promise<void>;
  /** song.render_copy: a copy in another key or tempo, rendered offline (phase 6); it reports progress like an import */
  renderCopy(songId: string, semitones: number, tempoPct: number): Promise<{ song_id: string }>;
  /** song.render_cancel: stops the render and removes what it wrote (phase 6) */
  renderCancel(): Promise<void>;
  /** midi.learn: while on, MIDI input runs no action and each message is pushed as `midi.input`; it ends by itself
   * 30 s after it was switched on, when this socket closes, and when the stage lock is switched on */
  setMidiLearn(on: boolean): Promise<void>;
  /** the `midi.input` push while MIDI learn is on (engineer) */
  onMidiInput(cb: (m: MidiInput) => void): () => void;
  /** the full song document (song.get -> ok {song}) */
  getSong(songId: string): Promise<Song>;
  saveSong(song: Song): Promise<void>;
  /** the full setlist document (setlist.get -> ok {setlist}) */
  getSetlist(setlistId: string): Promise<Setlist>;
  /** resolves with the list as saved: every row has its id (setlist.save -> ok {setlist}) */
  saveSetlist(setlist: Setlist): Promise<Setlist>;
  deleteSetlist(setlistId: string): Promise<void>;
  setLibraryPath(path: string): Promise<void>;
  setLibraryGroups(groups: LibraryGroup[]): Promise<void>;
  setMidi(change: { inPort?: string | null; outPort?: string | null; map?: MidiMap }): Promise<void>;
}
