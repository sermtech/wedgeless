// The desk fake as the desk's backend reports it: the player's transitions, stems, pad and arrangements
// (CORE-API 11, 2026-11-30 phases 3 to 5).

import { afterEach, describe, expect, it, vi } from "vitest";
import { createFakeDesk, type FakeDesk } from "./fake";

let fake: FakeDesk | null = null;
afterEach(() => { vi.useRealTimers(); });

const playing = (f: FakeDesk) => f.setTransport({ state: "playing", song_id: "gentle-hill", index: 0, item_id: "i1", position: 0 });

describe("the desk fake's player", () => {
  it("a go_next waits in the queue, crossfades at the bar over the show's fade, and ends", async () => {
    vi.useFakeTimers();
    const f = (fake = createFakeDesk());
    playing(f);
    await f.backend.api.goNext();
    expect(f.backend.getSnapshot().state.transport.queue.find((q) => q.type === "go_next")).toMatchObject({ item_id: "i2", song_id: "paper-boats" });
    await vi.advanceTimersByTimeAsync(250);
    expect(f.backend.getSnapshot().state.transport.transition).toMatchObject({ kind: "crossfade", from_song_id: "gentle-hill", ms_left: 3000 });
    expect(f.backend.getSnapshot().state.transport.song_id).toBe("paper-boats");
    await vi.advanceTimersByTimeAsync(3000);
    expect(f.backend.getSnapshot().state.transport.transition).toBeNull();
    expect(f.backend.getSnapshot().state.transport.song_id).toBe("paper-boats");
  });

  it("the click runs alone when stopped, play ends it, and a click while playing is busy", async () => {
    const f = (fake = createFakeDesk());
    await f.backend.api.setClick(true);
    expect(f.backend.getSnapshot().state.transport.state).toBe("click");
    await f.backend.api.play();
    expect(f.backend.getSnapshot().state.transport.state).toBe("playing");
    await expect(f.backend.api.setClick(true)).rejects.toMatchObject({ code: "busy" });
  });

  it("a stem level is set, kept into the song and reset", async () => {
    const f = (fake = createFakeDesk());
    const api = f.backend.api;
    const levels = () => f.backend.getSnapshot().state.stem_levels ?? {};
    await api.setStem("gentle-hill", "keys-1", { db: -4 });
    expect(levels()["gentle-hill"]).toEqual({ "keys-1": { db: -4, mute: false } });
    await api.keepStems("gentle-hill");
    expect(levels()["gentle-hill"]).toBeUndefined();
    expect((await api.getSong("gentle-hill")).stems.find((s) => s.id === "keys-1")).toMatchObject({ default_db: -4 });
    await api.setStem("gentle-hill", "drums", { mute: true });
    await api.resetStems("gentle-hill");
    expect(levels()["gentle-hill"]).toBeUndefined();
  });

  it("the pad has two sounds and follows the song it is told to; a jump by block queues that block's section", async () => {
    vi.useFakeTimers();
    const f = (fake = createFakeDesk());
    playing(f);
    await f.backend.api.setPad({ on: true, key: "Bb", db: -18, fadeMs: 2000 });
    expect(f.backend.getSnapshot().state.pad).toMatchObject({ on: true, key: "Bb", db: -18, fade_ms: 2000 });
    expect(f.backend.getSnapshot().state.pads!.map((p) => p.id)).toEqual(["ambient", "strings"]);
    expect(f.backend.getSnapshot().state.catalog.songs.find((s) => s.id === "gentle-hill")!.arrangements!.map((a) => a.id)).toEqual(["short", "full"]);
    await f.backend.api.jumpBlock("b-chorus", "bar");
    expect(f.backend.getSnapshot().state.transport.queue.find((q) => q.type === "jump")).toMatchObject({ section_id: "chorus-1" });
  });

  it("the show's cues are the engineer's saved setting", async () => {
    const f = (fake = createFakeDesk());
    await f.backend.api.setPlayerCues({ on: true, pack: "announcer", db: -9 });
    expect(f.backend.getSnapshot().state.player!.cues).toEqual({ on: true, pack: "announcer", db: -9 });
  });
});
