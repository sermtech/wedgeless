import { afterEach, describe, expect, it, vi } from "vitest";
import { createMockCore, type MockCore } from "./mock";
import { isServerError } from "./ws-client";

let core: MockCore | null = null;
afterEach(() => core?.dispose());
const make = () => (core = createMockCore());

describe("mock server", () => {
  it("the desk sees the sample band, 16 channels and a playing song with sections", async () => {
    const c = make();
    const w = await c.open();
    expect(w.musicians.map((m) => m.name)).toEqual(["Ana", "Ben", "Caio", "Dani", "Eli", "Fe"]);
    const s = c.getState()!;
    expect(s.patch!.inputs).toHaveLength(16);
    expect(s.transport.state).toBe("playing");
    expect(s.transport.section_id).toBe("verse-2");
  });

  it("a phone joins as Ana (leader) and gets her mix; the applied send is capped at +10", async () => {
    const c = make();
    await c.join("ana");
    expect(c.getRole()).toBe("leader");
    expect(c.mix.getMix().me).toEqual(["in:12"]);
    expect(await c.mix.setSend("in:3", 14)).toBe(10);
    expect(c.getState()!.mix!.sends["in:3"].db).toBe(10);
  });

  it("Engineer's mix restores the mix the engineer saved as the default; the engineer state lists the catalog and the join address", async () => {
    const c = make();
    await c.join("ben");
    const before = c.mix.getMix().sends["in:1"].db;
    await c.mix.setSend("in:1", 5);
    await c.mix.resetMix();
    expect(c.mix.getMix().sends["in:1"].db).toBe(before);
    await c.pin("engineer", "123456");
    await c.desk.setMixTone("ben", "warmer");
    await c.desk.setMixDefault("ben");
    await c.mix.setTone("brighter");
    await c.mix.resetMix();
    expect(c.getState()!.mixes!.ben.tone).toBe("warmer");
    expect(c.getState()!.catalog!.songs[0].sections.length).toBeGreaterThan(0);
    // each section with where it starts and ends (CORE-API 11, 2026-12-01): a 5-bar intro from the first downbeat
    expect(c.getState()!.catalog!.songs[0].sections[0]).toEqual({ id: "intro", kind: "intro", label: "Intro", start_sample: 48_000, end_sample: 848_000 });
    expect(c.getState()!.join!.url).toMatch(/^https:\/\//);
  });

  it("stage lock stops the leader but not the engineer; a plain musician is not allowed", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.stop("now");
    await c.pin("engineer", "123456");
    await c.desk.setStageLock(true);
    await c.pin("leader", "123456"); // back to leader rights only
    await expect(c.leader.play()).rejects.toSatisfy((e) => isServerError(e, "stage_locked"));
    const b = createMockCore();
    await b.join("ben");
    await expect(b.leader.play()).rejects.toSatisfy((e) => isServerError(e, "not_allowed"));
    b.dispose();
  });

  it("transport: play while playing is busy, jump while stopped is not_playing, jump moves to the section", async () => {
    const c = make();
    await c.join("ana");
    await expect(c.leader.play()).rejects.toSatisfy((e) => isServerError(e, "busy"));
    await c.leader.jump("chorus-2", "now");
    expect(c.getState()!.transport.section_id).toBe("chorus-2");
    await c.leader.stop("now");
    await expect(c.leader.jump("bridge", "now")).rejects.toSatisfy((e) => isServerError(e, "not_playing"));
  });

  it("transport.seek moves the playhead while playing (not_playing otherwise); song.waveform answers 1000 peaks 0..255", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.seek!(120000);
    expect(c.getState()!.transport.position).toBe(120000);
    expect(c.getState()!.transport.section_id).toBe("intro");
    const w = await c.leader.waveform!("gentle-hill");
    expect(w.length_samples).toBe(14592000); // 5:04
    expect(w.bins).toBe(1000);
    expect(w.peaks).toHaveLength(1000);
    expect(w.peaks.every((p) => Number.isInteger(p) && p >= 0 && p <= 255)).toBe(true);
    await expect(c.leader.waveform!("nope")).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await c.leader.stop("now");
    await expect(c.leader.seek!(0)).rejects.toSatisfy((e) => isServerError(e, "not_playing"));
  });

  it("routing click to a house output needs a confirm token, which then applies the patch", async () => {
    const c = make();
    await c.open();
    const patch = structuredClone(c.getState()!.patch!);
    patch.outputs[0].source = "click";
    const e = await c.desk.setRouting(patch).catch((x) => x);
    expect(isServerError(e, "needs_confirm")).toBe(true);
    await c.desk.confirmRouting(e.token);
    expect(c.getState()!.patch!.confirmed).toEqual([expect.objectContaining({ out: 1, source: "click" })]);
  });

  it("song.delete follows the contract: busy while it plays or sits in the loaded setlist, ok with the saved setlists it was taken out of, not_found for an unknown id", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    await expect(c.desk.deleteSong("nope")).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await expect(c.desk.deleteSong("gentle-hill")).rejects.toSatisfy((e) => isServerError(e, "busy") && /playing: stop it first/.test(e.message));
    await c.desk.saveSong(await c.desk.getSong("paper-boats").then((s) => ({ ...s, id: "extra", title: "Extra" })));
    await c.desk.saveSetlist({ schema: 1, id: "backup", name: "Backup", items: [{ song_id: "extra", count_in_bars: 0, start_section: null, transition: "stop", notes: "" }] });
    await c.desk.saveSetlist({ schema: 1, id: "other", name: "Other", items: [] });
    await c.desk.saveSong(await c.desk.getSong("extra").then((s) => ({ ...s, id: "solo", title: "Solo" })));
    await expect(c.desk.deleteSong("paper-boats")).rejects.toSatisfy((e) => isServerError(e, "busy") && /in the loaded setlist/.test(e.message));
    expect(await c.desk.deleteSong("extra")).toEqual({ setlists: ["Backup"] });
    expect(c.getState()!.catalog!.songs.map((s) => s.id)).not.toContain("extra");
    expect((await c.desk.getSetlist("backup")).items).toEqual([]);
    await expect(c.desk.getSong("extra")).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    expect(await c.desk.deleteSong("solo")).toEqual({ setlists: [] });
  });

  it("library.browse gives song_id for a folder that was imported and saved, null for the others, and null again once the song is deleted", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    const root = (await c.desk.browseLibrary(null)).entries[0]!.path;
    const idOf = async (name: string) => (await c.desk.browseLibrary(root)).entries.find((e) => e.name === name)!.song_id;
    expect(await idOf("Sample song")).toBeNull();
    await c.desk.saveSong((await c.desk.importSong(root + "/Sample song")).song);
    expect(await idOf("Sample song")).toBe("sample-song");
    expect(await idOf("old-tracks.zip")).toBeNull();
    await c.desk.deleteSong("sample-song");
    expect(await idOf("Sample song")).toBeNull();
  });

  it("the engineer state carries fx_sends for every input, and the effect send setters change them (null switches a send off)", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    const sends = () => c.getState()!.fx_sends!;
    expect(Object.keys(sends())).toHaveLength(16);
    expect(sends()["1"]).toEqual({ reverb: null, delay: null });
    await c.desk.setFxSend(1, "reverb", -9.5);
    expect(sends()["1"]).toEqual({ reverb: -9.5, delay: null });
    await c.desk.setFxSend(1, "reverb", null);
    expect(sends()["1"]!.reverb).toBeNull();
    await expect(c.desk.setFxSend(1, "delay", 7)).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
    await expect(c.desk.setFxSend(99, "delay", 0)).rejects.toSatisfy((e) => isServerError(e, "not_found"));
  });
});

describe("the player phases (CORE-API 11, 2026-11-30)", () => {
  it("setlist items get their ids when the desk saves, and a select by item id makes it the playing item", async () => {
    const c = make();
    await c.pin("engineer", "123456");
    const saved = await c.desk.saveSetlist({
      schema: 1, id: "plain", name: "Plain",
      items: [
        { song_id: "gentle-hill", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
        { song_id: "morning-light", count_in_bars: 0, start_section: null, transition: "stop", notes: "" },
      ],
    });
    expect(saved.items.map((it) => it.id)).toEqual(["i1", "i2"]);
    // while a song plays it only sets the NEXT item (CORE-API 5.2), so the playing item keeps its id
    await c.leader.selectSetlistItemById("plain", "i2");
    expect(c.getState()!.transport.item_id).toBe("i1");
    expect(c.getState()!.transport.queue.find((e) => e.type === "next_item")).toMatchObject({ item_id: "i2", song_id: "morning-light" });
    // stopped, it becomes the ready item
    await c.leader.stop("now");
    await c.leader.selectSetlistItemById("plain", "i2");
    expect(c.getState()!.transport.item_id).toBe("i2");
    expect(c.getState()!.transport.song_id).toBe("morning-light");
    await expect(c.leader.selectSetlistItemById("plain", "nope")).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    // the sample setlist names its six rows too
    expect((await c.desk.getSetlist("2026-11-29")).items.map((it) => it.id)).toEqual(["i1", "i2", "i3", "i4", "i5", "i6"]);
  });

  it("a queued jump carries its id, who pressed it and the bars left, and cancel takes it away", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.jump("chorus-2", "bar");
    const q = c.getState()!.transport.queue;
    expect(q).toHaveLength(1);
    expect(q[0]).toMatchObject({ type: "jump", section_id: "chorus-2", by: "Ana (leader)" });
    expect(typeof q[0]!.id).toBe("number");
    expect(q[0]!.bars_left).toBeGreaterThan(0);
    await c.leader.cancelQueued(q[0]!.id);
    expect(c.getState()!.transport.queue).toEqual([]);
    expect(c.getState()!.transport.pending).toBeNull();
    await expect(c.leader.cancelQueued(q[0]!.id)).rejects.toSatisfy((e) => isServerError(e, "not_found"));
  });

  it("a fade out cannot be cancelled and unfade brings the tracks back; unfade with no fade out is not_playing", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.stop("fade");
    const fade = c.getState()!.transport.queue.find((e) => e.type === "fade_out")!;
    expect(fade).toMatchObject({ type: "fade_out", by: "Ana (leader)", ms_left: 3000 });
    await expect(c.leader.cancelQueued(fade.id)).rejects.toSatisfy((e) => isServerError(e, "busy"));
    await c.leader.unfade();
    expect(c.getState()!.transport.queue).toEqual([]);
    expect(c.getState()!.transport.state).toBe("playing");
    await expect(c.leader.unfade()).rejects.toSatisfy((e) => isServerError(e, "not_playing"));
  });

  it("repeat once plays the section one more time and then goes on; off lets it go on at once", async () => {
    vi.useFakeTimers();
    try {
      const c = make();
      await c.join("ana");
      await c.leader.seek!(60000); // just inside Intro, which ends at 848000
      await c.leader.repeat("once");
      expect(c.getState()!.transport.repeat).toMatchObject({ section_id: "intro", mode: "once", passes: 1 });
      const passes: number[] = [];
      c.onState((st) => { const r = st.transport.repeat; if (r?.section_id === "intro") passes.push(r.passes); });
      await vi.advanceTimersByTimeAsync(35_000); // both passes of Intro (800000 samples each) and on
      expect(c.getState()!.transport.section_id).toBe("verse-1");
      expect(c.getState()!.transport.repeat).toBeNull();
      expect(Math.max(...passes)).toBe(2); // it played twice
      await c.leader.repeat("keep", "verse-1");
      expect(c.getState()!.transport.repeat).toMatchObject({ section_id: "verse-1", mode: "keep" });
      await c.leader.repeat("off");
      expect(c.getState()!.transport.repeat).toBeNull();
      expect(c.getState()!.transport.state).toBe("playing");
    } finally { vi.useRealTimers(); }
  });

  it("the group house mute is the leader's and the desk's, it obeys the stage lock, and an unknown group is not_found", async () => {
    const c = make();
    await c.join("ana");
    await c.leader.setGroupMute("drums", true);
    expect(c.getState()!.group_mutes!.drums).toBe(true);
    await c.pin("engineer", "123456"); // the leader's PIN is not needed in the mock, but the role must change
    await c.desk.setGroupMute("keys", true);
    expect(c.getState()!.group_mutes!.keys).toBe(true);
    await expect(c.desk.setGroupMute("nope", true)).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    await c.desk.setStageLock(true);
    await c.pin("leader", "123456");
    await expect(c.leader.setGroupMute("drums", false)).rejects.toSatisfy((e) => isServerError(e, "stage_locked"));
  });

  it("the show's fade length is saved by the desk and a stop fade uses it", async () => {
    const c = make();
    await c.open();
    await c.desk.setPlayerFade(6000);
    expect(c.getState()!.player).toMatchObject({ fade_ms: 6000 });
    await c.join("ana");
    await c.leader.stop("fade");
    expect(c.getState()!.transport.queue.find((e) => e.type === "fade_out")).toMatchObject({ ms_left: 6000 });
  });

  it("MIDI learn ends by itself 30 s after it was switched on, and the stage lock ends it too", async () => {
    vi.useFakeTimers();
    try {
      const c = make();
      await c.open(); // the mock's timers run from open, and learning ends on one of them
      await c.desk.setMidiLearn(true);
      expect(c.getState()!.midi!.learning).toBe(true);
      await vi.advanceTimersByTimeAsync(29_000);
      expect(c.getState()!.midi!.learning).toBe(true);
      await vi.advanceTimersByTimeAsync(2_000);
      expect(c.getState()!.midi!.learning).toBe(false);
      await c.desk.setMidiLearn(true);
      await c.desk.setStageLock(true);
      expect(c.getState()!.midi!.learning).toBe(false);
    } finally { vi.useRealTimers(); }
  });

  it("the engineer's meters carry each group before its house level and mute", async () => {
    const c = make();
    await c.open();
    const got: unknown[] = [];
    c.onMeters((m) => got.push(m));
    await vi.waitFor(() => expect(got.length).toBeGreaterThan(0));
    const m = got[got.length - 1] as { group_sources?: Record<string, number | null> };
    expect(Object.keys(m.group_sources ?? {})).toEqual(["drums", "percussion", "bass", "keys", "guitars", "bgv", "pads", "other"]);
  });
});

describe("messages to phones (CORE-API 11, 2026-11-27 wave 3)", () => {
  it("the leader messages every joined phone but her own, and message.seen comes back to the sender", async () => {
    const c = make();
    await c.join("ana");
    const seen: unknown[] = [];
    c.onMessageSeen((m) => seen.push(m));
    const r = await c.leader.sendMessage(null, "Chorus again");
    expect(r.to).toEqual(["ben", "caio", "dani", "fe"]); // joined, and not the sender's own phone
    expect(r.message_id).toMatch(/^m-/);
    await c.messageSeen(r.message_id);
    expect(seen).toEqual([{ v: 1, type: "message_seen", message_id: r.message_id, musician_id: "ana" }]);
    await c.messageSeen("m-old"); // an old or unknown id is ignored, as the server does
    expect(seen).toHaveLength(1);
  });

  it("a musician may not message; a blank or 81-character text is out_of_range; an unknown musician is not_found", async () => {
    const c = make();
    await c.join("ben");
    await expect(c.leader.sendMessage(null, "Watch me")).rejects.toSatisfy((e) => isServerError(e, "not_allowed"));
    await c.pin("engineer", "123456");
    await expect(c.leader.sendMessage(null, "   ")).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
    await expect(c.leader.sendMessage(null, "x".repeat(81))).rejects.toSatisfy((e) => isServerError(e, "out_of_range"));
    await expect(c.leader.sendMessage("nobody", "Watch me")).rejects.toSatisfy((e) => isServerError(e, "not_found"));
    expect((await c.leader.sendMessage("ana", "x".repeat(80))).to).toEqual(["ana"]);
  });

  it("a message push reaches the phone's onMessage", async () => {
    const c = make();
    await c.join("ben");
    const got: unknown[] = [];
    c.onMessage((m) => got.push(m));
    c.pushMessage({ message_id: "m-9", from: "Ana (leader)", text: "Watch me" });
    c.pushMessageSeen({ message_id: "m-9", musician_id: "caio" });
    expect(got).toEqual([{ message_id: "m-9", from: "Ana (leader)", text: "Watch me" }]);
  });
});
