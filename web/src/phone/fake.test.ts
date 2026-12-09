// The phone fake as the phone sees it: transport pushes while a song plays, and a go_next crossfade
// (CORE-API 11, 2026-11-30 player phase 3). The sample data is the fake's own.

import { afterEach, describe, expect, it, vi } from "vitest";
import { createFakeSession, type FakeSession } from "./fake";

let fake: FakeSession | null = null;
afterEach(() => { vi.useRealTimers(); });

describe("the phone fake's transport", () => {
  it("pushes the transport four times a second while the song plays, and not at all while it is stopped", async () => {
    vi.useFakeTimers();
    const f = (fake = createFakeSession());
    const seen: number[] = [];
    f.onView((v) => seen.push(v.transport.position));
    await vi.advanceTimersByTimeAsync(1000); // stopped: nothing to say
    expect(seen).toHaveLength(0);
    await f.leader.play();
    seen.length = 0;
    await vi.advanceTimersByTimeAsync(1000);
    expect(seen).toHaveLength(4);
    expect(seen[seen.length - 1]).toBe(48_000 + 4 * 12_000);
  });

  it("a go_next waits in the queue, crossfades at the next bar over the fade it was given, and ends", async () => {
    vi.useFakeTimers();
    const f = (fake = createFakeSession());
    await f.leader.play();
    expect(f.getView().transport.song_id).toBe("gg");
    await f.leader.seek(200_000); // one 250 ms step before the next bar line
    await f.leader.goNext(1000);
    expect(f.getView().transport.queue.find((q) => q.type === "go_next")).toMatchObject({ item_id: "i2", song_id: "ml" });
    await vi.advanceTimersByTimeAsync(250);
    const t = f.getView().transport;
    expect(t.song_id).toBe("ml");
    expect(t.transition).toMatchObject({ kind: "crossfade", from_song_id: "gg", ms_left: 1000 });
    await vi.advanceTimersByTimeAsync(1250);
    expect(f.getView().transport.transition).toBeNull();
    expect(f.getView().transport.song_id).toBe("ml");
  });

  it("the click runs alone when stopped, and play ends it", async () => {
    const f = (fake = createFakeSession());
    expect(f.getView().transport.state).toBe("stopped");
    await f.leader.setClick(true, 96, 3);
    expect(f.getView().transport.state).toBe("click");
    await f.leader.play();
    expect(f.getView().transport.state).toBe("playing");
    await expect(f.leader.setClick(true)).rejects.toMatchObject({ code: "busy" });
  });
});
