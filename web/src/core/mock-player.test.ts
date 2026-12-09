// The player phases 3 to 5 as the mock runs them: the sample data (a crossfade item, 14 stems, two pad sounds,
// two arrangements) and the rules a screen reads (CORE-API 11, 2026-11-30).

import { afterEach, describe, expect, it, vi } from "vitest";
import { createMockCore, type MockCore } from "./mock";
import { isServerError } from "./ws-client";

let core: MockCore | null = null;
afterEach(() => core?.dispose());
const make = () => (core = createMockCore());

describe("transitions (player phase 3)", () => {
  it("a crossfade starts before the item's end, the incoming song is the playing one, and it ends", async () => {
    vi.useFakeTimers();
    try {
      const c = make();
      await c.open();
      const saved = await c.desk.saveSetlist({
        schema: 2, id: "xf", name: "Crossfade",
        items: [
          { song_id: "gentle-hill", count_in_bars: 0, start_section: null, transition: "crossfade", transition_ms: 5000, notes: "" },
          { song_id: "paper-boats", count_in_bars: 0, start_section: null, transition: "stop", notes: "" },
        ],
      });
      await c.pin("engineer", "123456");
      await c.join("ana");
      await c.leader.stop("now");
      await c.leader.selectSetlistItemById("xf", saved.items[0]!.id!);
      await c.leader.play();
      expect(c.getState()!.setlist.items[0]).toMatchObject({ transition: "crossfade", transition_ms: 5000 });
      await c.leader.seek!(14_276_000); // one 250 ms step before the transition's bar line
      await vi.advanceTimersByTimeAsync(250);
      const t = c.getState()!.transport;
      expect(t.song_id).toBe("paper-boats");
      expect(t.item_id).toBe(saved.items[1]!.id);
      expect(t.transition).toMatchObject({ kind: "crossfade", from_song_id: "gentle-hill", ms_left: 5000 });
      expect(t.state).toBe("playing");
      // the incoming song plays from its start, and the transition ends on its own
      expect(t.position).toBeLessThan(100_000);
      await vi.advanceTimersByTimeAsync(5250);
      expect(c.getState()!.transport.transition).toBeNull();
      expect(c.getState()!.transport.song_id).toBe("paper-boats");
      expect(c.getState()!.transport.state).toBe("playing");
    } finally { vi.useRealTimers(); }
  });

  it("a go_next waits for the next bar line as a cancellable queue entry, then crossfades over the fade it was given", async () => {
    vi.useFakeTimers();
    try {
      const c = make();
      await c.join("ana");
      await c.leader.goNext();
      const q = c.getState()!.transport.queue.find((e) => e.type === "go_next")!;
      expect(q).toMatchObject({ type: "go_next", item_id: "i2", song_id: "paper-boats", by: "Ana (leader)" });
      await c.leader.cancelQueued(q.id);
      expect(c.getState()!.transport.queue).toEqual([]);
      await vi.advanceTimersByTimeAsync(1500); // a cancelled go_next never crossfades
      expect(c.getState()!.transport.song_id).toBe("gentle-hill");
      expect(c.getState()!.transport.transition).toBeNull();
      await c.leader.seek!(200_000); // one 250 ms step before the next bar line
      await c.leader.goNext(2500);
      await vi.advanceTimersByTimeAsync(250);
      expect(c.getState()!.transport.transition).toMatchObject({ kind: "crossfade", from_song_id: "gentle-hill", ms_left: 2500 });
      // while a transition runs, another go_next is busy
      await expect(c.leader.goNext()).rejects.toSatisfy((e) => isServerError(e, "busy"));
    } finally { vi.useRealTimers(); }
  });

  it("the click goes on alone when stopped, play ends it, and a click while playing is busy", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.stop("now");
    await c.leader.setClick(true, 96, 3);
    expect(c.getState()!.transport.state).toBe("click");
    await c.leader.setClick(true, 88);
    expect(c.getState()!.transport.state).toBe("click");
    await c.leader.play();
    expect(c.getState()!.transport.state).toBe("playing");
    await expect(c.leader.setClick(true)).rejects.toSatisfy((e) => isServerError(e, "busy"));
    await c.leader.stop("now");
    expect(c.getState()!.transport.state).toBe("stopped");
    await expect(c.leader.setClick(true, 10)).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
  });
});

describe("stems and the pad (player phase 4)", () => {
  it("the sample song has 14 stems in their groups", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    const stems = (await c.desk.getSong("gentle-hill")).stems;
    expect(stems.map((s) => s.id)).toEqual([
      "click", "guide", "drums", "percussion", "bass", "keys-1", "keys-2", "eg", "ag", "lead-vox", "bgv-1", "bgv-2", "pad", "fx",
    ]);
    expect(stems.map((s) => s.group)).toEqual([
      null, null, "drums", "percussion", "bass", "keys", "keys", "guitars", "guitars", "bgv", "bgv", "bgv", "pads", "pads",
    ]);
  });

  it("a stem level is set, kept into the song and reset; unknown ids and a level above +10 are refused", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    const levels = () => c.getState()!.stem_levels ?? {};
    await c.desk.setStem("gentle-hill", "keys-1", { db: -4 });
    expect(levels()["gentle-hill"]).toEqual({ "keys-1": { db: -4, mute: false } });
    await c.desk.setStem("gentle-hill", "bgv-1", { mute: true });
    expect(levels()["gentle-hill"]!["bgv-1"]).toEqual({ db: -6, mute: true });
    await c.desk.setStem("gentle-hill", "keys-1", { db: -4, mute: true });
    // keep writes the levels into the song and drops the live entry
    await c.desk.keepStems("gentle-hill");
    expect(levels()["gentle-hill"]).toBeUndefined();
    const song = await c.desk.getSong("gentle-hill");
    expect(song.stems.find((s) => s.id === "keys-1")).toMatchObject({ default_db: -4, mute: true });
    expect(song.stems.find((s) => s.id === "bgv-1")).toMatchObject({ mute: true });
    // reset drops what is live, without touching the song
    await c.desk.setStem("gentle-hill", "drums", { db: 3 });
    await c.desk.resetStems("gentle-hill");
    expect(levels()["gentle-hill"]).toBeUndefined();
    expect((await c.desk.getSong("gentle-hill")).stems.find((s) => s.id === "drums")!.default_db).toBe(0);
    await expect(c.desk.setStem("gentle-hill", "nope", { db: 0 })).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await expect(c.desk.setStem("nope", "drums", { db: 0 })).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await expect(c.desk.setStem("gentle-hill", "drums", { db: 12 })).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
  });

  it("the engineer's meters carry the stems of the playing song, and only the engineer may set a stem", async () => {
    const c = make();
    await c.join("ana");
    await expect(c.desk.setStem("gentle-hill", "keys-1", { db: 0 })).rejects.toSatisfy((e) => isServerError(e, "not_allowed"));
    await c.pin("engineer", "123456");
    const got: unknown[] = [];
    c.onMeters((m) => got.push(m));
    await vi.waitFor(() => expect(got.length).toBeGreaterThan(0));
    const m = got[got.length - 1] as { stems?: Record<string, number | null> };
    expect(Object.keys(m.stems ?? {})).toHaveLength(14);
  });

  it("the pad has two sounds, follows the playing or ready song's key, and says why it cannot", async () => {
    const c = make();
    await c.join("ana");
    const s = c.getState()!;
    expect(s.pads!.map((p) => p.id)).toEqual(["ambient", "strings"]);
    expect(s.pad).toMatchObject({ on: false, pad_id: "ambient", key: "follow", db: -12, fade_ms: 5000, now_key: "G", problem: null });
    await c.leader.setPad({ on: true });
    expect(c.getState()!.pad).toMatchObject({ on: true, now_key: "G" });
    await c.leader.setPad({ key: "Bb" });
    expect(c.getState()!.pad).toMatchObject({ on: true, key: "Bb", now_key: "Bb" });
    await c.leader.setPad({ key: "follow", db: -18, fadeMs: 2000 });
    expect(c.getState()!.pad).toMatchObject({ key: "follow", db: -18, fade_ms: 2000, now_key: "G" });
    // a stopped transport follows the ready item; Quiet Harbor has no key, so the last key stays and the pad says why
    await c.leader.stop("now");
    await c.leader.selectSetlistItemById("2026-11-29", "i5");
    await vi.waitFor(() => expect(c.getState()!.pad!.now_key).toBe("G"));
    expect(c.getState()!.pad!.problem).toMatch(/key/i);
    await c.leader.selectSetlistItemById("2026-11-29", "i2");
    await vi.waitFor(() => expect(c.getState()!.pad!.now_key).toBe("A"));
    expect(c.getState()!.pad!.problem).toBeNull();
    await expect(c.leader.setPad({ padId: "nope" })).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await expect(c.leader.setPad({ db: 3 })).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
    await expect(c.leader.setPad({ fadeMs: 100 })).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
  });
});

describe("arrangements and spoken cues (player phase 5)", () => {
  it("the sample song carries two arrangements, and a jump by block lands in that block", async () => {
    vi.useFakeTimers();
    try {
      const c = make();
      await c.open();
      await c.pin("engineer", "123456");
      await vi.waitFor(() => expect(c.getState()!.catalog!.songs.find((s) => s.id === "gentle-hill")!.arrangements).toBeTruthy());
      const cat = c.getState()!.catalog!.songs.find((s) => s.id === "gentle-hill")!;
      expect(cat.arrangements!.map((a) => a.id)).toEqual(["short", "full"]);
      expect(cat.arrangements![0]!.blocks.map((b) => b.section_id)).toEqual(["intro", "verse-1", "chorus-1"]);
      const saved = await c.desk.saveSetlist({
        schema: 2, id: "arr", name: "With an arrangement",
        items: [{ song_id: "gentle-hill", count_in_bars: 0, start_section: null, transition: "stop", arrangement_id: "short", notes: "" }],
      });
      await c.leader.stop("now");
      await c.leader.selectSetlistItemById("arr", saved.items[0]!.id!);
      await c.leader.play();
      let t = c.getState()!.transport;
      expect(t.block).toMatchObject({ id: "b-intro", index: 0, count: 3 });
      expect(t.arr_position).toBe(0);
      expect(t.arr_length).toBeGreaterThan(0);
      await c.leader.jumpBlock("b-chorus", "bar");
      await vi.advanceTimersByTimeAsync(40_000); // the block starts eleven bars in
      t = c.getState()!.transport;
      expect(t.block).toMatchObject({ id: "b-chorus", index: 2, count: 3 });
      expect(t.section_id).toBe("chorus-1");
      expect(t.arr_position).toBeGreaterThan(t.arr_length! / 2);
      await c.leader.seekArr(0);
      expect(c.getState()!.transport).toMatchObject({ block: { id: "b-intro", index: 0, count: 3 }, arr_position: 0 });
      expect(c.getState()!.transport.position).toBe(48_000);
    } finally { vi.useRealTimers(); }
  });

  it("the show's spoken cues are the engineer's, saved state, off by default", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    expect(c.getState()!.player!.cues).toEqual({ on: false, pack: "words", db: -6 });
    await c.desk.setPlayerCues({ on: true, pack: "announcer", db: -9 });
    expect(c.getState()!.player!.cues).toEqual({ on: true, pack: "announcer", db: -9 });
    await expect(c.desk.setPlayerCues({ on: true, pack: "announcer", db: 3 })).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
  });
});
