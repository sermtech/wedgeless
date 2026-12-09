import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { isClientMsg } from "./guards";

const lines = (file: string) => readFileSync("../docs/contracts/fixtures/" + file, "utf8").split("\n").filter((l) => l.trim());
const valid = lines("messages-valid.jsonl");
const invalid = lines("messages-invalid.jsonl");

describe("client messages", () => {
  it.each(valid.map((l) => [l]))("accepts the valid fixture line %s", (line) => {
    expect(isClientMsg(JSON.parse(line))).toBe(true);
  });

  it.each(invalid.map((l) => [l]))("refuses the invalid fixture line %s", (line) => {
    expect(isClientMsg(JSON.parse(line))).toBe(false);
  });

  it("refuses a malformed message", () => {
    expect(isClientMsg({ v: 1, type: "set_tone", tone: "loud" })).toBe(false);
    expect(isClientMsg({ v: 1, type: "nope" })).toBe(false);
  });
});

describe("the messages of the player phases (CORE-API 11, 2026-11-30)", () => {
  it("accepts the queue, repeat, unfade, group mute and MIDI learn messages, and the fade length", () => {
    const ok = [
      { v: 1, type: "setlist.select", setlist_id: "2026-11-29", item_id: "i2" },
      { v: 1, type: "setlist.select", setlist_id: "2026-11-29", index: 0 },
      { v: 1, type: "transport.jump", section_id: "chorus-1", at: "section_end" },
      { v: 1, type: "transport.cancel", queue_id: 4 },
      { v: 1, type: "transport.repeat", mode: "once" },
      { v: 1, type: "transport.repeat", mode: "keep", section_id: "chorus-1" },
      { v: 1, type: "transport.repeat", mode: "off" },
      { v: 1, type: "transport.unfade" },
      { v: 1, type: "transport.stop", when: "fade", fade_ms: 6000 },
      { v: 1, type: "tracks.set_group_mute", group: "drums", on: true },
      { v: 1, type: "settings.set", player: { fade_ms: 6000 } },
      { v: 1, type: "midi.learn", on: true },
    ];
    for (const m of ok) expect(isClientMsg(m), JSON.stringify(m)).toBe(true);
  });

  it("refuses a setlist.select with neither an index nor an item id, and a fade length outside 0.5 to 15 s", () => {
    expect(isClientMsg({ v: 1, type: "setlist.select", setlist_id: "2026-11-29" })).toBe(false);
    expect(isClientMsg({ v: 1, type: "transport.stop", when: "fade", fade_ms: 200 })).toBe(false);
    expect(isClientMsg({ v: 1, type: "settings.set", player: { fade_ms: 20_000 } })).toBe(false);
    expect(isClientMsg({ v: 1, type: "transport.repeat", mode: "always" })).toBe(false);
    expect(isClientMsg({ v: 1, type: "tracks.set_group_mute", group: "drums" })).toBe(false);
    expect(isClientMsg({ v: 1, type: "midi.learn", on: "yes" })).toBe(false);
  });
});

describe("transitions, stems, the pad, arrangements and a rendered copy (CORE-API 11, 2026-11-30 phases 3-6)", () => {
  it("accepts the go_next, click, stem, pad, arrangement jump, arrangement seek and render messages", () => {
    const ok = [
      { v: 1, type: "transport.go_next" },
      { v: 1, type: "transport.go_next", fade_ms: 2500 },
      { v: 1, type: "transport.click", on: true },
      { v: 1, type: "transport.click", on: true, bpm: 96, beats: 3 },
      { v: 1, type: "transport.click", on: false },
      { v: 1, type: "transport.jump", block_id: "blk-2", at: "bar" },
      { v: 1, type: "transport.seek", arr_position: 480000 },
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "keys-1", db: -3 },
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "keys-1", mute: true },
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "keys-1", db: null, mute: false },
      { v: 1, type: "tracks.keep_stems", song_id: "s" },
      { v: 1, type: "tracks.reset_stems", song_id: "s" },
      { v: 1, type: "pad.set", on: true },
      { v: 1, type: "pad.set", pad_id: "ambient", key: "follow", db: -12, fade_ms: 5000 },
      { v: 1, type: "settings.set", player: { cues: { on: true, pack: "words", db: -6 } } },
      { v: 1, type: "settings.set", player: { cues: { on: true, pack: "words", db: null } } },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: -2, tempo_pct: 100 },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: 0, tempo_pct: 110 },
      { v: 1, type: "song.render_cancel" },
    ];
    for (const m of ok) expect(isClientMsg(m), JSON.stringify(m)).toBe(true);
  });

  it("refuses the shapes the contract rules out", () => {
    const bad = [
      { v: 1, type: "transport.go_next", fade_ms: 200 },
      { v: 1, type: "transport.click", on: true, bpm: 12 },
      { v: 1, type: "transport.click", on: true, beats: 13 },
      { v: 1, type: "transport.click" },
      // exactly one of a section and a block, and exactly one of a position and an arrangement position
      { v: 1, type: "transport.jump", at: "bar" },
      { v: 1, type: "transport.jump", section_id: "a", block_id: "b", at: "bar" },
      { v: 1, type: "transport.seek" },
      { v: 1, type: "transport.seek", position: 1, arr_position: 2 },
      // a stem change needs at least one of the two, and its own ranges
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "k" },
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "k", db: 12 },
      { v: 1, type: "tracks.set_stem", song_id: "s", stem_id: "k", mute: "yes" },
      { v: 1, type: "pad.set", db: 3 },
      { v: 1, type: "pad.set", fade_ms: 100 },
      { v: 1, type: "settings.set", player: { cues: { on: true, pack: "words", db: 2 } } },
      { v: 1, type: "settings.set", player: { cues: { on: true } } },
      { v: 1, type: "settings.set", player: { fade_ms: 6000, cues: { on: "yes", pack: "w", db: -6 } } },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: 7, tempo_pct: 100 },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: 0, tempo_pct: 100 },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: 0, tempo_pct: 130 },
      { v: 1, type: "song.render_copy", song_id: "s", semitones: 1.5, tempo_pct: 100 },
    ];
    for (const m of bad) expect(isClientMsg(m), JSON.stringify(m)).toBe(false);
  });

  it("keeps a fade length for a fade only, and takes stem solo but never a stem in a mix", () => {
    expect(isClientMsg({ v: 1, type: "transport.stop", when: "now", fade_ms: 2000 })).toBe(false);
    expect(isClientMsg({ v: 1, type: "solo.set", source: "stem:keys-1", musician_id: null, on: true })).toBe(true);
    expect(isClientMsg({ v: 1, type: "set_send", source: "stem:keys-1", db: 0 })).toBe(false);
    expect(isClientMsg({ v: 1, type: "mix.set_mute", musician_id: "ana", source: "stem:keys-1", on: true })).toBe(false);
  });
});
