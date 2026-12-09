// MixApi, LeaderApi and DeskApi over the ws client (the interfaces are frozen in api.ts). Every dB or pan setter
// resolves to the value the engine applied (CORE-API section 11: applied_db, applied_pos).

import type { DeskApi, LeaderApi, MixApi, PadChange } from "./api";
import type { Mix } from "./protocol";
import { ProtocolError, type WsClient } from "./ws-client";
import type { BrowseEntry, ImportProgress, MidiInput, OkMsg, Waveform } from "./protocol";

const IMPORT_TIMEOUT_MS = 10 * 60 * 1000;

/** the fields of `pad.set`, only what the caller changes (CORE-API 11, 2026-11-30 player phase 4) */
const padFields = (change: PadChange): Record<string, unknown> => {
  const f: Record<string, unknown> = {};
  if (change.on !== undefined) f.on = change.on;
  if (change.padId !== undefined) f.pad_id = change.padId;
  if (change.key !== undefined) f.key = change.key;
  if (change.db !== undefined) f.db = change.db;
  if (change.fadeMs !== undefined) f.fade_ms = change.fadeMs;
  return f;
};

function appliedDb(r: OkMsg): number | null {
  const v = r.applied_db;
  if (v === null || (typeof v === "number" && Number.isFinite(v))) return v;
  throw new ProtocolError("reply has no applied_db");
}

function appliedPos(r: OkMsg): number {
  const v = r.applied_pos;
  if (typeof v === "number" && Number.isFinite(v)) return v;
  throw new ProtocolError("reply has no applied_pos");
}

export function createWsMixApi(client: WsClient): MixApi {
  return {
    getMix(): Mix {
      const m = client.getState()?.mix;
      if (!m) throw new Error("no mix yet: join a musician entry first");
      return m;
    },
    async setSend(source, db) {
      return appliedDb(await client.request("set_send", { source, db }));
    },
    async setMute(source, on) {
      await client.request("set_mute", { source, on });
    },
    async setMe(sources) {
      await client.request("set_me", { sources });
    },
    async setPan(source, pos) {
      return appliedPos(await client.request("set_pan", { source, pos }));
    },
    async setMaster(db) {
      return appliedDb(await client.request("set_master", { db }));
    },
    async moreMe(step) {
      await client.request("more_me", { step });
    },
    async setTone(tone) {
      await client.request("set_tone", { tone });
    },
    async resetMix() {
      await client.request("reset_mix", {});
    },
    onMix(cb) {
      let last = client.getState()?.mix;
      return client.onState((s) => {
        if (s.mix && s.mix !== last) {
          last = s.mix;
          cb(s.mix);
        }
      });
    },
  };
}

export function createWsLeaderApi(client: WsClient): LeaderApi {
  const go = async (type: Parameters<WsClient["request"]>[0], fields: never) => {
    await client.request(type, fields);
  };
  return {
    play: (fromSection) => go("transport.play", (fromSection === undefined ? {} : { from_section: fromSection }) as never),
    cue: (songId, fromSection) =>
      go("transport.cue", (fromSection === undefined ? { song_id: songId } : { song_id: songId, from_section: fromSection }) as never),
    stop: (when, fadeMs) =>
      go("transport.stop", (fadeMs === undefined ? { when } : { when, fade_ms: fadeMs }) as never),
    jump: (sectionId, at) => go("transport.jump", { section_id: sectionId, at } as never),
    jumpBlock: (blockId, at) => go("transport.jump", { block_id: blockId, at } as never),
    goNext: (fadeMs) => go("transport.go_next", (fadeMs === undefined ? {} : { fade_ms: fadeMs }) as never),
    setClick(on, bpm, beats) {
      const f: Record<string, unknown> = { on };
      if (bpm !== undefined) f.bpm = bpm;
      if (beats !== undefined) f.beats = beats;
      return go("transport.click", f as never);
    },
    loop: (sectionId, on) => go("transport.loop", { section_id: sectionId, on } as never),
    seek: (position) => go("transport.seek", { position } as never),
    seekArr: (position) => go("transport.seek", { arr_position: position } as never),
    async waveform(songId) {
      // the engine works the peaks out of the stems on the first request: minutes for a long song, like an import
      const r = await client.request("song.waveform", { song_id: songId }, IMPORT_TIMEOUT_MS);
      const w = r.waveform as Partial<Waveform> | null | undefined;
      if (typeof w !== "object" || w === null || typeof w.length_samples !== "number" || !Array.isArray(w.peaks)) {
        throw new ProtocolError("song.waveform reply has no waveform");
      }
      return w as Waveform;
    },
    vamp: (on) => go("transport.vamp", { on } as never),
    cancelQueued: (queueId) => go("transport.cancel", { queue_id: queueId } as never),
    repeat: (mode, sectionId) =>
      go("transport.repeat", (sectionId === undefined ? { mode } : { mode, section_id: sectionId }) as never),
    unfade: () => go("transport.unfade", {} as never),
    selectSetlistItem: (setlistId, index) => go("setlist.select", { setlist_id: setlistId, index } as never),
    selectSetlistItemById: (setlistId, itemId) => go("setlist.select", { setlist_id: setlistId, item_id: itemId } as never),
    nextItem: () => go("setlist.next", {} as never),
    prevItem: () => go("setlist.prev", {} as never),
    setGroupLevel: (group, db) => go("tracks.set_group_level", { group, db } as never),
    setGroupMute: (group, on) => go("tracks.set_group_mute", { group, on } as never),
    setPad(change) {
      return go("pad.set", padFields(change) as never);
    },
    async sendMessage(to, text) {
      const r = await client.request("message.send", { to, text });
      if (typeof r.message_id !== "string" || !Array.isArray(r.to)) {
        throw new ProtocolError("message.send reply has no message_id and to");
      }
      return { message_id: r.message_id, to: r.to as string[] };
    },
  };
}

export function createWsDeskApi(client: WsClient): DeskApi {
  const go = async (type: Parameters<WsClient["request"]>[0], fields: unknown) => {
    await client.request(type, fields as never);
  };
  return {
    async setMixSend(musicianId, source, db) {
      return appliedDb(await client.request("mix.set_send", { musician_id: musicianId, source, db }));
    },
    setMixMute: (musicianId, source, on) => go("mix.set_mute", { musician_id: musicianId, source, on }),
    async setMixPan(musicianId, source, pos) {
      return appliedPos(await client.request("mix.set_pan", { musician_id: musicianId, source, pos }));
    },
    async setMixMaster(musicianId, db) {
      return appliedDb(await client.request("mix.set_master", { musician_id: musicianId, db }));
    },
    setMixMe: (musicianId, sources) => go("mix.set_me", { musician_id: musicianId, sources }),
    setMixTone: (musicianId, tone) => go("mix.set_tone", { musician_id: musicianId, tone }),
    setMixDefault: (musicianId) => go("mix.set_default", { musician_id: musicianId }),
    setStrip: (input, moduleId, param, value) => go("strip.set", { input, module_id: moduleId, param, value }),
    setStripActivity: (input, moduleId, on) => go("strip.activity", { input, module_id: moduleId, on }),
    setFx: (fx, param, value) => go("fx.set", { fx, param, value }),
    setFxSend: (input, fx, db) => go("strip.set_fx_send", { input, fx, db }),
    setRouting: (patch) => go("routing.set", { patch }),
    confirmRouting: (token) => go("routing.confirm", { token }),
    setSafety(c) {
      const f: Record<string, unknown> = {};
      if (c.musicianId !== undefined) f.musician_id = c.musicianId;
      if (c.ceilingDb !== undefined) f.ceiling_db = c.ceilingDb;
      if (c.safeStartDb !== undefined) f.safe_start_db = c.safeStartDb;
      if (c.fadeInMs !== undefined) f.fade_in_ms = c.fadeInMs;
      return go("safety.set", f);
    },
    setHouseDelay: (ms) => go("house.set_delay", { ms }),
    setGroupMute: (group, on) => go("tracks.set_group_mute", { group, on }),
    setPad: (change) => go("pad.set", padFields(change)),
    setPlayerFade: (fadeMs) => go("settings.set", { player: { fade_ms: fadeMs } }),
    setPlayerCues: (cues) => go("settings.set", { player: { cues } }),
    setStem(songId, stemId, change) {
      const f: Record<string, unknown> = { song_id: songId, stem_id: stemId };
      if (change.db !== undefined) f.db = change.db;
      if (change.mute !== undefined) f.mute = change.mute;
      return go("tracks.set_stem", f);
    },
    keepStems: (songId) => go("tracks.keep_stems", { song_id: songId }),
    resetStems: (songId) => go("tracks.reset_stems", { song_id: songId }),
    async renderCopy(songId, semitones, tempoPct) {
      // every stem is rendered offline: minutes for a long song, like an import (CORE-API 11, 2026-11-30 player phase 6)
      const r = await client.request("song.render_copy", { song_id: songId, semitones, tempo_pct: tempoPct }, IMPORT_TIMEOUT_MS);
      if (typeof r.song_id !== "string") throw new ProtocolError("song.render_copy reply has no song_id");
      return { song_id: r.song_id };
    },
    renderCancel: () => go("song.render_cancel", {}),
    setMidiLearn: (on) => go("midi.learn", { on }),
    onMidiInput(cb) {
      return client.onMessage((m) => {
        if (m.type === "midi.input") cb((m as unknown as { input: MidiInput }).input);
      });
    },
    fadeAllEars: () => go("fade_all_ears", {}),
    unfadeAllEars: () => go("unfade_all_ears", {}),
    setSolo: (source, musicianId, on) => go("solo.set", { source, musician_id: musicianId, on }),
    setStageLock: (on) => go("stage.lock", { on }),
    async addMusician(name, role) {
      const r = await client.request("musician.add", role === undefined ? { name } : { name, role });
      if (typeof r.musician_id !== "string") throw new ProtocolError("reply has no musician_id");
      return { musician_id: r.musician_id };
    },
    renameMusician: (musicianId, name) => go("musician.rename", { musician_id: musicianId, name }),
    removeMusician: (musicianId) => go("musician.remove", { musician_id: musicianId }),
    setMusicianRole: (musicianId, role) => go("musician.set_role", { musician_id: musicianId, role }),
    releaseMusician: (musicianId) => go("musician.release", { musician_id: musicianId }),
    setPins(p) {
      const f: Record<string, unknown> = {};
      if (p.leaderPin !== undefined) f.leader_pin = p.leaderPin;
      if (p.engineerPin !== undefined) f.engineer_pin = p.engineerPin;
      return go("pins.set", f);
    },
    setBandPassword: (password) => go("settings.set", { band_password: password }),
    setJoinHost: (host) => go("settings.set", { join_host: host }),
    async getSong(songId) {
      // song.get is engineer-only and not in the protocol.ts message union yet, hence the loose call
      const r = await (client.request as (t: string, f: unknown) => Promise<OkMsg>).call(client, "song.get", { song_id: songId });
      if (typeof r.song !== "object" || r.song === null) throw new ProtocolError("song.get reply has no song");
      return r.song as never;
    },
    async getSetlist(setlistId) {
      const r = await (client.request as (t: string, f: unknown) => Promise<OkMsg>).call(client, "setlist.get", { setlist_id: setlistId });
      if (typeof r.setlist !== "object" || r.setlist === null) throw new ProtocolError("setlist.get reply has no setlist");
      return r.setlist as never;
    },
    selectDevice: (device) => go("device.select", { device }),
    async importSong(path) {
      // the engine converts every stem: minutes for a long multitrack (CORE-API section 11)
      const r = await client.request("song.import", { path }, IMPORT_TIMEOUT_MS);
      if (typeof r.song !== "object" || r.song === null || !Array.isArray(r.warnings)) {
        throw new ProtocolError("song.import reply has no song and warnings");
      }
      return { song: r.song as never, warnings: r.warnings as string[], ...(r.updates === true ? { updates: true } : {}) };
    },
    onImportProgress(cb) {
      return client.onMessage((m) => {
        if (m.type === "import") cb(m as unknown as ImportProgress);
      });
    },
    async deleteSong(songId) {
      const r = await client.request("song.delete", { song_id: songId });
      if (!Array.isArray(r.setlists)) throw new ProtocolError("song.delete reply has no setlists");
      return { setlists: r.setlists as string[] };
    },
    async browseLibrary(path) {
      const r = await client.request("library.browse", path == null ? {} : { path });
      if (!Array.isArray(r.entries)) throw new ProtocolError("library.browse reply has no entries");
      return { path: (r.path ?? null) as string | null, parent: (r.parent ?? null) as string | null, entries: r.entries as BrowseEntry[] };
    },
    setImportRoots: (roots) => go("settings.set", { import_roots: roots }),
    // a big song is checked and written by the engine: minutes, like an import (CORE-API section 11)
    saveSong: async (song) => { await client.request("song.save", { song }, IMPORT_TIMEOUT_MS); },
    saveSetlist: async (setlist) => {
      const r = await client.request("setlist.save", { setlist });
      if (typeof r.setlist !== "object" || r.setlist === null) throw new ProtocolError("setlist.save reply has no setlist");
      return r.setlist as never;
    },
    deleteSetlist: (setlistId) => go("setlist.delete", { setlist_id: setlistId }),
    setLibraryPath: (path) => go("library.set_path", { path }),
    setLibraryGroups: (groups) => go("library.set_groups", { groups }),
    setMidi(c) {
      const f: Record<string, unknown> = {};
      if (c.inPort !== undefined) f.in_port = c.inPort;
      if (c.outPort !== undefined) f.out_port = c.outPort;
      if (c.map !== undefined) f.map = c.map;
      return go("midi.set", f);
    },
  };
}
