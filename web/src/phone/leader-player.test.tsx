// @vitest-environment jsdom
// The leader's player on a phone (docs/PLAN-PLAYER.md section 6): the now card with its three endings, the queue strip,
// the two-way landing, the sections grid, the repeat sheet, the sticky bar, and the More sheet. Each test is a thing the
// leader sees or a command the engine is asked for.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions, FakeSession } from "./fake";

afterEach(() => { cleanup(); vi.useRealTimers(); localStorage.clear(); });

/** the Leader tab of a phone that holds the leader seat */
async function leaderTab(opts: FakeOptions = {}) {
  const s = createFakeSession({ role: "leader", ...opts });
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  await act(async () => { s.patchView({ isLeader: true }); });
  fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
  return s;
}

const upto = (s: FakeSession, name: string) => s.calls.filter((c) => c.startsWith(name));

/** the transport a phone hears: the first sample song playing in its Verse 1 */
const playing = (s: FakeSession) => act(async () => {
  s.patchView({ transport: { ...s.getView().transport, state: "playing", song_id: "gg", section_id: "verse-1", bar: 3 } });
});
const queue = (s: FakeSession, q: unknown[]) => act(async () => {
  s.patchView({ transport: { ...s.getView().transport, queue: q as never } });
});
const lastTransport = (s: FakeSession) => s.getView().transport;

describe("the endings", () => {
  it("Stop... offers the bar, the section end and now, and sends the one pressed", async () => {
    const s = await leaderTab();
    await playing(s);
    const stop = () => fireEvent.click(screen.getByRole("button", { name: "Stop..." }));
    stop();
    let sheet = screen.getByRole("dialog", { name: "Stop" });
    fireEvent.click(within(sheet).getByRole("button", { name: "Stop at the bar" }));
    expect(upto(s, "leader.stop")).toContain('leader.stop("bar")');
    stop();
    sheet = screen.getByRole("dialog", { name: "Stop" });
    fireEvent.click(within(sheet).getByRole("button", { name: "Stop at section end" }));
    expect(upto(s, "leader.stop")).toContain('leader.stop("section_end")');
    stop();
    sheet = screen.getByRole("dialog", { name: "Stop" });
    fireEvent.click(within(sheet).getByRole("button", { name: "Stop now" }));
    expect(upto(s, "leader.stop")).toContain('leader.stop("now")');
  });

  it("stand right under the now card, before the timeline and everything that is pressed often, stopped and playing", async () => {
    const s = await leaderTab();
    const before = (a: Element, b: Element) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
    const inPlace = (ending: Element) => {
      expect(before(screen.getByRole("heading", { name: "Gentle Hill" }), ending)).toBe(true);
      const buttons = screen.getAllByRole("button");
      const often = [screen.getByTestId("leader-wave"), screen.getByRole("group", { name: "Queue" }), screen.getByRole("radiogroup", { name: "Jumps land" }),
        ...buttons.filter((b) => /^(Jump to|Repeat|Next|More)/.test(b.getAttribute("aria-label") ?? b.textContent ?? ""))];
      expect(often.length).toBeGreaterThan(10);
      for (const x of often) expect(before(ending, x), x.textContent ?? "").toBe(true);
    };
    inPlace(screen.getByRole("button", { name: "Play" }));
    await playing(s);
    inPlace(screen.getByRole("button", { name: "Fade tracks out" }));
    inPlace(screen.getByRole("button", { name: "Stop..." }));
  });

  it("a double tap on Stop... opens the sheet and stops nothing: the sheet rises under the finger", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "Stop..." }));
    const sheet = screen.getByRole("dialog", { name: "Stop" });
    // the second tap of the double tap lands on whatever the sheet put there
    fireEvent.click(within(sheet).getByRole("button", { name: "Stop at section end" }), { detail: 2 });
    expect(upto(s, "leader.stop")).toEqual([]);
    expect(screen.getByRole("dialog", { name: "Stop" })).toBeTruthy();
    await new Promise((r) => setTimeout(r, 650));
    fireEvent.click(within(sheet).getByRole("button", { name: "Stop at section end" }), { detail: 2 });
    expect(upto(s, "leader.stop")).toContain('leader.stop("section_end")');
  });

  it("a double tap on Play plays and fades nothing: the endings that take its place wait a moment", async () => {
    const s = await leaderTab();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Play" })); });
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "Fade tracks out" }));
    expect(upto(s, "leader.stop")).toEqual([]);
    expect(screen.queryByRole("dialog", { name: "Stop" })).toBeNull();
  });

  it("fades the tracks out, then the same button brings them back", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "Fade tracks out" }));
    expect(upto(s, "leader.stop")).toContain('leader.stop("fade")');
    // the endings row says it, and so does the queue strip: both bring the tracks back
    const back = await screen.findAllByRole("button", { name: "Bring tracks back" });
    // the one that took the place of "Fade tracks out" (the other one is in the queue strip)
    const same = back.find((b) => b.closest(".lends"))!;
    fireEvent.click(same); // the second tap of a double tap: it undoes nothing
    expect(upto(s, "leader.unfade")).toEqual([]);
    await new Promise((r) => setTimeout(r, 650));
    fireEvent.click(same);
    expect(upto(s, "leader.unfade")).toContain("leader.unfade()");
    expect(await screen.findByRole("button", { name: "Fade tracks out" })).toBeTruthy();
  });

  it("offers Play while only the click runs: it starts the next song of the setlist", async () => {
    const s = await leaderTab();
    await act(async () => {
      s.patchView({ transport: { ...s.getView().transport, state: "click" } });
    });
    fireEvent.click(await screen.findByRole("button", { name: "Stop the click" })); // the click's own controls stay
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    expect(upto(s, "leader.play")).toContain("leader.play()");
  });

  it("while stopped it is one Play button, and Play sends play", async () => {
    const s = await leaderTab();
    expect(screen.queryByRole("button", { name: "Fade tracks out" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    expect(upto(s, "leader.play")).toContain("leader.play()");
  });
});

describe("the queue strip", () => {
  it("says Nothing queued when the queue is empty", async () => {
    await leaderTab();
    expect(within(screen.getByRole("group", { name: "Queue" })).getByText("Nothing queued")).toBeTruthy();
  });

  it("shows the latest entry first with who pressed it, +1 for the rest, and Cancel sends its id", async () => {
    const s = await leaderTab();
    await playing(s);
    await queue(s, [
      { id: 1, type: "jump", by: "Ana", bars_left: 1, section_id: "bridge-1", at_sample: 1 },
      { id: 2, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 },
    ]);
    const strip = screen.getByRole("group", { name: "Queue" });
    expect(strip.textContent).toContain("Jump to Chorus 1 at the next bar - Ana");
    expect(strip.textContent).not.toContain("Bridge");
    expect(strip.textContent).toContain("+1");
    fireEvent.click(within(strip).getByRole("button", { name: "Cancel" }));
    expect(upto(s, "leader.cancelQueued")).toContain("leader.cancelQueued(2)");
    // +1 opens the whole queue, and the entry behind it can be cancelled too
    await queue(s, [
      { id: 1, type: "next_item", by: "Ana", bars_left: null, item_id: "i2", song_id: "ml" },
      { id: 2, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 },
    ]);
    fireEvent.click(within(strip).getByRole("button", { name: "1 more queued" }));
    const all = screen.getByRole("dialog", { name: "Queued" });
    const row = within(all).getByText(/^Next: Morning Light when this song ends/).closest("li")!;
    fireEvent.click(within(row).getByRole("button", { name: "Cancel" }));
    expect(upto(s, "leader.cancelQueued")).toContain("leader.cancelQueued(1)");
  });
});

describe("the sections grid", () => {
  it("jumps at the next bar by default and at the section end once the switch is moved, which the phone remembers", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "Jump to Chorus 1" }));
    expect(upto(s, "leader.jump")).toContain('leader.jump("chorus-1","bar")');
    fireEvent.click(screen.getByRole("radio", { name: "At the section end" }));
    expect(localStorage.getItem("wedgeless.phoneJumpsAt")).toBe("section_end");
    fireEvent.click(screen.getByRole("button", { name: "Jump to Bridge" }));
    expect(upto(s, "leader.jump")).toContain('leader.jump("bridge-1","section_end")');
  });

  it("marks the section playing and the one queued, and pressing the queued one again sends nothing", async () => {
    const s = await leaderTab();
    await playing(s);
    await queue(s, [{ id: 1, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 }]);
    const playingNow = screen.getByRole("button", { name: "Jump to Verse 1" });
    expect(playingNow.getAttribute("aria-current")).toBe("true");
    const queued = screen.getByRole("button", { name: "Jump to Chorus 1" });
    expect(within(queued).getByText("NEXT")).toBeTruthy();
    fireEvent.click(queued);
    expect(upto(s, "leader.jump")).toEqual([]);
  });

  it("does not jump while the song is stopped", async () => {
    await leaderTab();
    const verse = screen.getByRole("button", { name: "Jump to Verse 1" });
    expect(verse.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(verse);
    expect(screen.getByText("Play the song, then a tap jumps there at the next bar.")).toBeTruthy();
  });

  it("keeps the old grid for a second after a song change, without taps, then shows the new song's sections", async () => {
    const s = await leaderTab();
    await playing(s);
    vi.useFakeTimers();
    await act(async () => {
      s.patchView({
        setlist: { ...s.getView().setlist, index: 1 },
        transport: { ...lastTransport(s), song_id: "ml", index: 1, item_id: "i2" },
      });
    });
    // the old song's sections are still the ones a finger would hit, and the line over the grid names them
    expect(screen.getByRole("button", { name: "Jump to Bridge 2" })).toBeTruthy();
    expect(screen.getByText("Now: Gentle Hill")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Jump to Bridge 2" }));
    expect(upto(s, "leader.jump")).toEqual([]);
    act(() => { vi.advanceTimersByTime(1000); });
    // the grid is the new song's now: the line over it is gone, so it does not repeat the now card
    expect(screen.queryByText(/^Now: /)).toBeNull();
    expect(screen.queryByRole("button", { name: "Jump to Bridge 2" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Jump to Chorus" }));
    expect(upto(s, "leader.jump")).toContain('leader.jump("chorus-1","bar")');
  });
});

describe("the repeat control", () => {
  it("opens the three modes, sends the one pressed, and the bar button then shows the running mode", async () => {
    const s = await leaderTab();
    await playing(s);
    const open = () => fireEvent.click(screen.getByRole("button", { name: /^(Repeat|Again once|Repeating)/ }));
    open();
    let sheet = screen.getByRole("dialog", { name: "At the end of this section" });
    expect(within(sheet).getByRole("radio", { name: /Go on/ }).getAttribute("aria-checked")).toBe("true");
    fireEvent.click(within(sheet).getByRole("radio", { name: /Again once/ }));
    expect(upto(s, "leader.repeat")).toContain('leader.repeat("once")');
    expect(upto(s, "leader.repeat")).not.toContain('leader.repeat("off")');
    open();
    sheet = screen.getByRole("dialog", { name: "At the end of this section" });
    fireEvent.click(within(sheet).getByRole("radio", { name: /Keep repeating/ }));
    expect(upto(s, "leader.repeat")).toContain('leader.repeat("keep")');
    expect(screen.getByRole("button", { name: /^Repeating - pass 1/ })).toBeTruthy();
    open();
    sheet = screen.getByRole("dialog", { name: "At the end of this section" });
    fireEvent.click(within(sheet).getByRole("radio", { name: /Go on/ }));
    expect(upto(s, "leader.repeat")).toContain('leader.repeat("off")');
    expect(screen.getByRole("button", { name: /^Repeat/ })).toBeTruthy();
  });
});

describe("the sticky bar", () => {
  it("names the next item, and opens the next song's sheet instead of sending it at once", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: /^Next: Morning Light/ }));
    const sheet = screen.getByRole("dialog", { name: "Next song" });
    expect(within(sheet).getByText("Morning Light")).toBeTruthy();
    expect(within(sheet).getByRole("button", { name: "Go now" })).toBeTruthy();
    expect(upto(s, "leader.nextItem")).toEqual([]);
  });

  it("is off on the last song, with the reason in words", async () => {
    const s = await leaderTab();
    await playing(s);
    const last = s.getView().setlist.items.length - 1;
    await act(async () => {
      s.patchView({ setlist: { ...s.getView().setlist, index: last }, transport: { ...lastTransport(s), index: last } });
    });
    const next = screen.getByRole("button", { name: /last song/ });
    expect(next.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(next);
    expect(upto(s, "leader.nextItem")).toEqual([]);
  });
});

describe("More", () => {
  it("holds the setlist: a row makes that song next, and offers the message to the band", async () => {
    const s = await leaderTab();
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const sheet = screen.getByRole("dialog", { name: "More" });
    fireEvent.click(within(sheet).getByRole("button", { name: /Steady River/ }));
    expect(upto(s, "leader.selectSetlistItemById")).toContain('leader.selectSetlistItemById("sun","i3")');
    expect(within(sheet).getByRole("button", { name: "Message the band" })).toBeTruthy();
  });

  it("mutes a group in the house through group_mutes, and says House mute in words", async () => {
    const s = await leaderTab();
    await act(async () => { s.patchView({ group_mutes: { tracks: false, pads: false } }); });
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const sheet = screen.getByRole("dialog", { name: "More" });
    const mute = within(sheet).getByRole("button", { name: "House mute Tracks" });
    expect(mute.getAttribute("aria-pressed")).toBe("false");
    expect(mute.textContent).toContain("House mute");
    fireEvent.click(mute);
    expect(upto(s, "leader.setGroupMute")).toContain('leader.setGroupMute("tracks",true)');
  });

  it("holds Go now for half a second: a tap does nothing, the hold crossfades to the next song", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: /^Next: Morning Light/ }));
    const go = within(screen.getByRole("dialog", { name: "Next song" })).getByRole("button", { name: "Go now" });
    vi.useFakeTimers();
    fireEvent.pointerDown(go);
    fireEvent.pointerUp(go); // a quick tap is not a hold
    act(() => { vi.advanceTimersByTime(600); });
    expect(upto(s, "leader.goNext")).toEqual([]);
    fireEvent.pointerDown(go);
    act(() => { vi.advanceTimersByTime(500); });
    expect(upto(s, "leader.goNext")).toContain("leader.goNext()");
    fireEvent.pointerUp(go);
    expect(screen.queryByRole("dialog", { name: "Next song" })).toBeNull();
  });

  it("Choose another song in the sheet opens the setlist", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: /^Next: Morning Light/ }));
    fireEvent.click(within(screen.getByRole("dialog", { name: "Next song" })).getByRole("button", { name: "Choose another song" }));
    expect(screen.getByRole("dialog", { name: "More" })).toBeTruthy();
  });

  it("moves the playhead 5 s each way, and says why it cannot while stopped", async () => {
    const s = await leaderTab();
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    let sheet = screen.getByRole("dialog", { name: "More" });
    expect(within(sheet).getByText("Seek works while a song plays")).toBeTruthy();
    fireEvent.click(within(sheet).getByRole("button", { name: "+5 s" }));
    expect(upto(s, "leader.seek")).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: /^Close|Close/ }));
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    sheet = screen.getByRole("dialog", { name: "More" });
    fireEvent.click(within(sheet).getByRole("button", { name: "+5 s" }));
    expect(upto(s, "leader.seek")).toContain("leader.seek(240000)");
  });
});

describe("a transition, the click and the pad (CORE-API 11, player phases 3 and 4)", () => {
  it("says what waits after each setlist row, and the Next row goes to that song now", async () => {
    const s = await leaderTab();
    await playing(s);
    const it = s.getView().setlist.items;
    await act(async () => {
      s.patchView({
        setlist: { ...s.getView().setlist, items: [
          { ...it[0]!, transition: "crossfade", transition_ms: 5000 },
          { ...it[1]!, transition: "overlap", transition_ms: 8000 },
          { ...it[2]!, transition: "click_on" },
          { ...it[3]!, transition: "auto_next" },
        ] },
      });
    });
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const sheet = screen.getByRole("dialog", { name: "More" });
    expect(within(sheet).getByText("Crossfades 5 s")).toBeTruthy();
    expect(within(sheet).getByText("Overlaps 8 s")).toBeTruthy();
    expect(within(sheet).getByText("Click goes on")).toBeTruthy();
    expect(within(sheet).getByText("Plays on")).toBeTruthy();
    // a hold, as Go now in the Next sheet is: a tap on the way past does not start another song
    const go = within(sheet).getByRole("button", { name: "Go to Morning Light now" });
    vi.useFakeTimers();
    fireEvent.pointerDown(go);
    fireEvent.pointerUp(go);
    act(() => { vi.advanceTimersByTime(600); });
    expect(upto(s, "leader.goNext")).toEqual([]);
    fireEvent.pointerDown(go);
    act(() => { vi.advanceTimersByTime(500); });
    expect(upto(s, "leader.goNext")).toContain("leader.goNext()");
  });

  it("counts a running transition down in the now card, and turns Next and Go now off", async () => {
    const s = await leaderTab();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: /^Next: Morning Light/ }));
    const go = within(screen.getByRole("dialog", { name: "Next song" })).getByRole("button", { name: "Go now" });
    await act(async () => {
      s.patchView({
        transport: {
          ...lastTransport(s), song_id: "ml", index: 1, item_id: "i2",
          transition: { kind: "crossfade", from_song_id: "gg", ms_left: 4000 },
        },
      });
    });
    expect(screen.getByText("Crossfading to Morning Light - 4 s")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Next:/ }).getAttribute("aria-disabled")).toBe("true");
    expect(go.getAttribute("aria-disabled")).toBe("true");
    vi.useFakeTimers();
    fireEvent.pointerDown(go);
    act(() => { vi.advanceTimersByTime(600); });
    expect(upto(s, "leader.goNext")).toEqual([]);
  });

  it("shows a queued go_next in the queue strip, with Cancel", async () => {
    const s = await leaderTab();
    await playing(s);
    await queue(s, [{ id: 9, type: "go_next", by: "Ana", bars_left: 1, item_id: "i2", song_id: "ml" }]);
    const strip = screen.getByRole("group", { name: "Queue" });
    expect(strip.textContent).toContain("Crossfade to Morning Light - Ana");
    fireEvent.click(within(strip).getByRole("button", { name: "Cancel" }));
    expect(upto(s, "leader.cancelQueued")).toContain("leader.cancelQueued(9)");
  });

  it("says the click's tempo, and the endings stop it or take a tap tempo", async () => {
    const s = await leaderTab();
    vi.useFakeTimers();
    await act(async () => {
      s.patchView({ transport: { ...lastTransport(s), state: "click", song_id: "gg" } });
    });
    expect(screen.getByText(/^Click at 72 bpm/)).toBeTruthy();
    const tap = screen.getByRole("button", { name: "Tap tempo" });
    fireEvent.click(tap);
    act(() => { vi.advanceTimersByTime(500); });
    fireEvent.click(tap);
    expect(upto(s, "leader.setClick")).toContain("leader.setClick(true,120)");
    fireEvent.click(screen.getByRole("button", { name: "Stop the click" }));
    expect(upto(s, "leader.setClick")).toContain("leader.setClick(false)");
  });

  it("holds the pad in More: on or off, its sound, its key, its level and why it is silent", async () => {
    const s = await leaderTab();
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const pad = within(screen.getByRole("dialog", { name: "More" })).getByRole("group", { name: "Pad" });
    const on = within(pad).getByRole("switch", { name: "Pad on or off" });
    expect(on.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(on);
    expect(upto(s, "leader.setPad")).toContain('leader.setPad({"on":true})');
    fireEvent.change(within(pad).getByLabelText("Pad sound"), { target: { value: "warm" } });
    expect(upto(s, "leader.setPad")).toContain('leader.setPad({"padId":"warm"})');
    const key = within(pad).getByLabelText("Pad key") as HTMLSelectElement;
    expect(key.options[0]!.textContent).toBe("Follows the song");
    expect(key.options).toHaveLength(13);
    expect(within(pad).getByRole("slider", { name: "Pad level" })).toBeTruthy();
    expect(within(pad).getByText("Sounds in G")).toBeTruthy();
    fireEvent.change(key, { target: { value: "A" } });
    expect(upto(s, "leader.setPad")).toContain('leader.setPad({"key":"A"})');
    await act(async () => { s.patchView({ pad: { ...s.getView().pad!, problem: "No WAV for the pad warm in A." } }); });
    expect(within(screen.getByRole("dialog", { name: "More" })).getByText("No WAV for the pad warm in A.")).toBeTruthy();
  });
});

describe("what the leader cannot do", () => {
  it("shows the stage lock and the engine's refusal, and the song does not change", async () => {
    const s = await leaderTab({ stageLocked: true });
    expect(screen.getByText(/locked stage control/)).toBeTruthy();
    await playing(s);
    fireEvent.click(screen.getByRole("button", { name: "Jump to Chorus 1" }));
    expect((await screen.findByRole("alert")).textContent).toContain("locked stage control");
    expect(lastTransport(s).section_id).toBe("verse-1");
  });

  it("has one row and no repeat when the song has no sections", async () => {
    const s = await leaderTab();
    vi.useFakeTimers();
    await act(async () => {
      s.patchView({
        songs: { ...s.getView().songs, qh: { id: "qh", title: "Quiet Harbor", artist: "Sample", key: null, bpm: 120, sections: [] } },
        setlist: { ...s.getView().setlist, index: 3 },
        transport: { ...lastTransport(s), song_id: "qh", index: 3, item_id: "i4", state: "playing" },
      });
    });
    act(() => { vi.advanceTimersByTime(1000); });
    expect(screen.getByText("No sections yet - the engineer adds them on the desk")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /^Repeat/ }));
    const sheet = screen.getByRole("dialog", { name: "At the end of this section" });
    expect(within(sheet).getByText(/no sections/i)).toBeTruthy();
    // a guessed 120 bpm and an empty key are not facts, so they are not shown
    expect(screen.queryByText(/120 bpm/)).toBeNull();
    expect(screen.queryByText(/Key /)).toBeNull();
  });

  it("says No news from the engine when a second passes without a transport push, and clears it on the next one", async () => {
    const s = await leaderTab();
    vi.useFakeTimers();
    await playing(s);
    act(() => { vi.advanceTimersByTime(999); });
    expect(screen.queryByText("No news from the engine")).toBeNull();
    act(() => { vi.advanceTimersByTime(1); });
    expect(screen.getByText("No news from the engine")).toBeTruthy();
    await act(async () => {
      s.patchView({ transport: { ...lastTransport(s), bar: 4 } });
    });
    expect(screen.queryByText("No news from the engine")).toBeNull();
  });
});
