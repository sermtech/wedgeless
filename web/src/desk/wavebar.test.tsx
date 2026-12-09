// @vitest-environment jsdom
// The waveform strip under the top bar (CORE-API section 11, 2026-11-27): play and stop from any page, skip 5 s,
// the time, the song's waveform with its sections, and a click that seeks or cues.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { Setlist } from "../core/protocol";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = (page = "mix", opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage={page} />);
  return fake;
};

/** jsdom has no layout: give the waveform the size a click needs (0..width px from the left) */
function track(width = 1000) {
  const el = screen.getByTestId("wavebar-wave");
  el.getBoundingClientRect = (() => ({
    left: 0, top: 0, right: width, bottom: 40, width, height: 40, x: 0, y: 0, toJSON: () => ({}),
  })) as () => DOMRect;
  return el;
}
const clickAt = (fraction: number, width = 1000) => fireEvent.click(track(width), { clientX: fraction * width });

/** a loaded setlist of two songs, so the strip has a next song to offer */
const TWO_SONGS: Setlist[] = [{
  schema: 1, id: "sunday", name: "Sunday Set A",
  items: [
    { song_id: "gentle-hill", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
    { song_id: "paper-boats", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
  ],
}];
const twoSongs = { setlists: TWO_SONGS };
/** a loaded setlist with one song: nothing after it */
const ONE_SONG: Setlist[] = [{ ...TWO_SONGS[0]!, items: TWO_SONGS[0]!.items.slice(0, 1) }];

describe("the waveform strip", () => {
  it("shows the sections of the loaded song as labelled regions", async () => {
    open();
    expect(await screen.findByText("Intro")).toBeTruthy();
    expect(screen.getByText("Verse 1")).toBeTruthy();
    expect(screen.getByText("Chorus 1")).toBeTruthy();
    expect(screen.getByTestId("wavebar-wave")).toBeTruthy();
  });

  it("carries each section's short name too, for a section too narrow for its label", async () => {
    open();
    await screen.findByText("Chorus 1");
    expect(screen.getByText("V1")).toBeTruthy(); // "Verse 1"
    expect(screen.getByText("C1")).toBeTruthy(); // "Chorus 1"
    expect(screen.getByText("I")).toBeTruthy(); // "Intro"
  });

  it("says No song loaded when there is nothing to play", () => {
    open("mix", { setlistLoaded: false });
    expect(screen.getByText("No song loaded")).toBeTruthy();
  });

  it("queues a jump to the section clicked while playing, at the next bar", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    await screen.findByText("Chorus 1");
    clickAt(0.21); // 3064320 samples: inside chorus 1, the way its label is pressed
    await waitFor(() => expect(fake.callsOf("jump")[0]?.args).toEqual(["chorus-1", "bar"]));
    expect(fake.callsOf("seek")).toHaveLength(0);
  });

  it("does nothing for a click past the last section while playing: seeking is the 5 s buttons", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    await screen.findByText("Chorus 1");
    clickAt(0.99); // 14446080 samples: past the last marked section, in the outro tail
    await act(async () => { await Promise.resolve(); });
    expect(fake.callsOf("jump")).toHaveLength(0);
    expect(fake.callsOf("seek")).toHaveLength(0);
  });

  it("+5 s seeks five seconds on from the position the engine pushed", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", position: 3500000 });
    fireEvent.click(await screen.findByRole("button", { name: "+5 s" }));
    await waitFor(() => expect(fake.callsOf("seek")[0]?.args).toEqual([3740000]));
  });

  it("-5 s seeks five seconds back and never before the start of the song", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", position: 120000 });
    fireEvent.click(await screen.findByRole("button", { name: "-5 s" }));
    await waitFor(() => expect(fake.callsOf("seek")[0]?.args).toEqual([0]));
  });

  it("cues the song from the section under the click while stopped", async () => {
    const fake = open();
    await screen.findByText("Chorus 1");
    clickAt(0.21); // 3064320 samples: inside chorus 1
    await waitFor(() => expect(fake.callsOf("cue")[0]?.args).toEqual(["gentle-hill", "chorus-1"]));
    expect(fake.callsOf("seek")).toHaveLength(0);
  });

  it("asks for a song's waveform once, however often the transport moves", async () => {
    const fake = open();
    await screen.findByText("Chorus 1");
    expect(fake.callsOf("waveform")).toHaveLength(1);
    fake.setTransport({ position: 1000 });
    fake.setTransport({ state: "playing", position: 2000 });
    await waitFor(() => expect(screen.getByRole("button", { name: "Stop at the bar" })).toBeTruthy());
    expect(fake.callsOf("waveform")).toHaveLength(1);
  });

  it("jumps to the section whose label is pressed, at the next bar", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    fireEvent.click(await screen.findByRole("button", { name: "Jump to Chorus 1" }));
    await waitFor(() => expect(fake.callsOf("jump")[0]?.args).toEqual(["chorus-1", "bar"]));
  });

  it("offers every section as a button but cannot jump while the transport is stopped", async () => {
    open();
    const jumps = await screen.findAllByRole("button", { name: /^Jump to / });
    // the sample song's 14 sections, in order (the two stems' own labels)
    expect(jumps.map((b) => b.getAttribute("aria-label"))).toEqual([
      "Jump to Intro", "Jump to Verse 1", "Jump to Pre-chorus", "Jump to Chorus 1", "Jump to Verse 2",
      "Jump to Pre-chorus", "Jump to Chorus 2", "Jump to Interlude", "Jump to Bridge", "Jump to Bridge 2",
      "Jump to Chorus 3", "Jump to Tag", "Jump to Outro", "Jump to Prayer",
    ]);
    for (const b of jumps) expect((b as HTMLButtonElement).disabled).toBe(true);
  });

  it("marks the current section with aria-current", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", section_id: "verse-1" });
    await screen.findByText("Verse 1");
    await waitFor(() => expect(screen.getByText("Verse 1").closest('[aria-current="true"]')).toBeTruthy());
    expect(screen.getByText("Chorus 1").closest('[aria-current="true"]')).toBeNull();
  });

  it("stops the song at the end of the bar, and says so on the button", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    const stop = await screen.findByRole("button", { name: "Stop at the bar" });
    expect(stop.textContent).toBe("Stop at the bar");
    fireEvent.click(stop);
    await waitFor(() => expect(fake.callsOf("stop")[0]?.args).toEqual(["bar"]));
  });

  it("offers Play while only the click runs, and Play asks for the next song", async () => {
    const fake = open();
    fake.setTransport({ state: "click" }); // a song set to "the click goes on" has ended
    expect(screen.queryByRole("button", { name: "Stop at the bar" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Fade tracks out" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Play the song" }));
    await waitFor(() => expect(fake.callsOf("play")).toHaveLength(1));
  });

  it("keeps no focus after a transport press, so Space cannot press the button that took the other one's place", async () => {
    const user = userEvent.setup();
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    await user.click(await screen.findByRole("button", { name: "Stop at the bar" }));
    await waitFor(() => expect(fake.callsOf("stop")[0]?.args).toEqual(["bar"]));
    // the same button now says Play: a Space bar press must not start the song again
    fake.setTransport({ state: "stopped" });
    await screen.findByRole("button", { name: "Play the song" });
    await user.keyboard(" ");
    expect(fake.callsOf("play")).toHaveLength(0);
  });

  it("puts the two other endings in Other stops, and no ending that the strip already has", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    fireEvent.click(await screen.findByRole("button", { name: "Other stops" }));
    const menu = await screen.findByRole("menu", { name: "Stop choices" });
    expect(within(menu).getAllByRole("menuitem").map((b) => b.textContent)).toEqual(["Stop at section end", "Stop now"]);
  });

  it("fades the tracks out from the strip while a song plays", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", position: 0 });
    fireEvent.click(await screen.findByRole("button", { name: "Fade tracks out" }));
    await waitFor(() => expect(fake.callsOf("stop")[0]?.args).toEqual(["fade"]));
  });

  it("says the tracks are fading out, in the leader's phone's words", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", song_id: "gentle-hill", queue: [{ id: 1, type: "fade_out", by: "Ben", bars_left: null }] });
    expect(await screen.findByText("Fading out the tracks, pressed by Ben")).toBeTruthy();
  });

  it("offers no Fade tracks out while the transport is stopped", () => {
    open();
    expect(screen.queryByRole("button", { name: "Fade tracks out" })).toBeNull();
  });

  it("shows what is about to happen in the leader's phone's words", async () => {
    const fake = open();
    // the queue's first entry, not the old single `pending` (CORE-API 11, 2026-11-30: transport.queue)
    fake.setTransport({ state: "playing", song_id: "gentle-hill", queue: [
      { id: 1, type: "jump", by: "Ben", bars_left: 1, section_id: "chorus-1", at_sample: 0 },
      { id: 2, type: "stop", by: "Ana", bars_left: 2, at_sample: 0 },
    ] });
    expect(await screen.findByText("Jump to Chorus 1 at the next bar, pressed by Ben")).toBeTruthy();
    fake.setTransport({ queue: [{ id: 3, type: "stop", by: "Ben", bars_left: 1, at_sample: 0 }] });
    expect(await screen.findByText("Stop at the next bar, pressed by Ben")).toBeTruthy();
  });

  it("marks the section on repeat from transport.repeat", async () => {
    const fake = open();
    fake.setTransport({ state: "looping", song_id: "gentle-hill", section_id: "verse-1",
      repeat: { section_id: "chorus-1", mode: "keep", passes: 1 } });
    expect(await screen.findByRole("img", { name: "Repeating Chorus 1" })).toBeTruthy();
    expect(screen.queryByRole("img", { name: "Repeating Verse 1" })).toBeNull();
  });

  it("Play next song chooses the next song and starts it while stopped", async () => {
    const fake = open("mix", twoSongs);
    fireEvent.click(await screen.findByRole("button", { name: "Play next song" }));
    await waitFor(() => expect(fake.callsOf("play")).toHaveLength(1));
    expect(fake.calls.filter((c) => c.fn === "nextItem" || c.fn === "play").map((c) => c.fn)).toEqual(["nextItem", "play"]);
  });

  it("Play next song only queues the next song while one plays", async () => {
    const fake = open("mix", twoSongs);
    fake.setTransport({ state: "playing", song_id: "gentle-hill", index: 0 });
    fireEvent.click(await screen.findByRole("button", { name: "Play next song" }));
    await waitFor(() => expect(fake.callsOf("nextItem")).toHaveLength(1));
    expect(fake.callsOf("play")).toHaveLength(0);
  });

  it("offers no Play next song when the setlist has no next song", () => {
    open("mix", { setlists: ONE_SONG }); // a setlist that holds one song
    expect(screen.queryByRole("button", { name: "Play next song" })).toBeNull();
  });
});

describe("the playhead and the clock between transport pushes", () => {
  // performance.now and the animation frames are the test's, every other timer is real
  beforeEach(() => { vi.useFakeTimers({ toFake: ["performance", "requestAnimationFrame", "cancelAnimationFrame"] }); });
  afterEach(() => { vi.useRealTimers(); });
  const pass = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
  const push = (fake: ReturnType<typeof open>, t: Parameters<typeof fake.setTransport>[0]) => act(() => { fake.setTransport(t); });
  const clock = () => screen.getByTestId("wavebar-time").textContent;
  const head = () => document.querySelector<HTMLElement>(".whead")!.style.transform;
  const bar = () => within(screen.getByRole("group", { name: "Playback now" }));
  const AT = { song_id: "gentle-hill", section_id: "verse-1", bar: 3, position: 60 * 48000 }; // 1:00 of 5:04
  const loaded = async () => { const fake = open(); await screen.findByText("Chorus 1"); return fake; };

  it("stand still and say Loading while a start waits for its audio, then run on from there; the endings stay usable", async () => {
    const fake = await loaded();
    push(fake, { ...AT, state: "playing", waiting: true });
    const stood = head();
    expect(bar().getByText("Loading, bar 3")).toBeTruthy();
    pass(2000);
    expect(clock()).toBe("1:00 / 5:04");
    expect(head()).toBe(stood);
    expect(bar().getByRole("button", { name: "Fade tracks out" })).toBeTruthy();
    expect(bar().getByRole("button", { name: "Other stops" })).toBeTruthy();
    fireEvent.click(bar().getByRole("button", { name: "Stop at the bar" }));
    expect(fake.callsOf("stop")[0]?.args).toEqual(["bar"]);
    push(fake, { ...AT, state: "playing", waiting: false, queue: [] });
    expect(bar().getByText("Playing, bar 3")).toBeTruthy();
    expect(head()).toBe(stood); // no snap
    pass(2100);
    expect(clock()).toBe("1:02 / 5:04");
  });

  it("stand still during a count-in, and say Loading while the count-in itself waits", async () => {
    const fake = await loaded();
    push(fake, { ...AT, state: "count_in", waiting: true });
    expect(bar().getByText("Loading, bar 3")).toBeTruthy();
    pass(1000);
    expect(clock()).toBe("1:00 / 5:04");
    push(fake, { ...AT, state: "count_in", waiting: false });
    expect(bar().getByText("Counting in, bar 3")).toBeTruthy();
    pass(2000);
    expect(clock()).toBe("1:00 / 5:04");
    push(fake, { ...AT, state: "playing" });
    pass(2100);
    expect(clock()).toBe("1:02 / 5:04");
  });

  it("run from the position of the last push, also when that push repeats the one before", async () => {
    const fake = await loaded();
    push(fake, { ...AT, state: "playing" });
    pass(2100);
    expect(clock()).toBe("1:02 / 5:04");
    push(fake, { ...AT, state: "playing" });
    expect(clock()).toBe("1:00 / 5:04");
    act(() => { void fake.backend.api.setMixMaster("ana", -9); }); // not a transport push: the playhead runs on
    pass(1100);
    act(() => { void fake.backend.api.setMixMaster("ana", -8); });
    expect(clock()).toBe("1:01 / 5:04");
  });
});

describe("a waveform that is slow or fails", () => {
  it("says Loading the waveform... while the request is out", async () => {
    const fake = createFakeDesk();
    fake.backend.api.waveform = () => new Promise(() => {}); // the engine is still working it out
    render(<App backend={fake.backend} initialPage="mix" />);
    expect(await screen.findByText("Loading the waveform...")).toBeTruthy();
  });

  it("says No waveform yet when the request fails and asks again 15 s later, not before", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      const fake = createFakeDesk();
      let asked = 0;
      fake.backend.api.waveform = async () => { asked++; throw new Error("still working it out"); };
      render(<App backend={fake.backend} initialPage="mix" />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(screen.getByText("No waveform yet")).toBeTruthy();
      expect(asked).toBe(1);
      await act(async () => { await vi.advanceTimersByTimeAsync(14_000); });
      expect(asked).toBe(1);
      await act(async () => { await vi.advanceTimersByTimeAsync(1_500); });
      expect(asked).toBe(2);
      expect(screen.getByText("No waveform yet")).toBeTruthy();
    } finally { vi.useRealTimers(); }
  });
});
