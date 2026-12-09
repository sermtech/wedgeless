// @vitest-environment jsdom
// The waveform strip on the Leader tab (CORE-API section 11, 2026-11-27): the song's waveform with its sections, the
// playhead, the time, and two 5 s buttons; a tap inside a section jumps while playing, any other tap does nothing.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeSession } from "./fake";
import type { Transport } from "../core/protocol";

afterEach(() => { cleanup(); vi.useRealTimers(); });

/** the Leader tab of a phone that holds the leader seat (the PIN is not what this file tests) */
async function leaderTab() {
  const s = createFakeSession({ role: "leader" });
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  await act(async () => { s.patchView({ isLeader: true }); });
  fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
  return s;
}

const seeking = (s: FakeSession) => s.calls.filter((c) => c.startsWith("leader.seek"));
const asking = (s: FakeSession) => s.calls.filter((c) => c.startsWith("leader.waveform"));

/** jsdom has no layout: give the waveform the size a tap needs (0..width px from its left) */
function track(width = 1000) {
  const el = screen.getByTestId("leader-wave");
  el.getBoundingClientRect = (() => ({
    left: 0, top: 0, right: width, bottom: 56, width, height: 56, x: 0, y: 0, toJSON: () => ({}),
  })) as () => DOMRect;
  return el;
}
const tapAt = (fraction: number, width = 1000) => fireEvent.click(track(width), { clientX: fraction * width });

/** the transport a phone hears: the song "gg" is 5:04 long, its first section Intro on bars 1 to 5 */
const playing = (s: FakeSession, position = 0) => act(async () => {
  s.patchView({ transport: { ...s.getView().transport, state: "playing", section_id: "chorus-1", bar: 3, position } });
});

/** the frames and performance.now are the test's, and so are the transport pushes: the fake's own 250 ms ones stop */
async function byHand() {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "performance", "requestAnimationFrame", "cancelAnimationFrame"] });
  const s = await leaderTab();
  await within(await screen.findByTestId("leader-wave")).findByText("Chorus 1"); // the waveform is drawn
  vi.clearAllTimers();
  const push = (t: Partial<Transport>) => act(async () => {
    s.patchView({ transport: { ...s.getView().transport, section_id: "chorus-1", bar: 3, position: 60 * 48000, ...t } }); // 1:00 of 5:04
  });
  return { s, push };
}
const pass = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
const clock = () => screen.getByTestId("leader-wave-time").textContent;
const head = () => document.querySelector<HTMLElement>(".lwhead")!.style.transform;

describe("the playhead and the clock on the Leader tab between transport pushes", () => {
  it("stand still and say Loading while a start waits for its audio, then run on from there; the endings stay usable", async () => {
    const { s, push } = await byHand();
    await push({ state: "playing", waiting: true });
    const stood = head();
    expect(screen.getByText("Loading - bar 3 - Chorus 1")).toBeTruthy();
    pass(900);
    await push({ state: "playing", waiting: true });
    pass(900);
    expect(clock()).toBe("1:00 / 5:04");
    expect(head()).toBe(stood);
    expect(screen.getByRole("button", { name: "Fade tracks out" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stop..." }));
    fireEvent.click(within(screen.getByRole("dialog", { name: "Stop" })).getByRole("button", { name: "Stop now" }));
    expect(s.calls).toContain('leader.stop("now")');
    await push({ state: "playing", waiting: false });
    expect(screen.getByText("Playing - bar 3 - Chorus 1")).toBeTruthy();
    expect(head()).toBe(stood); // no snap
    pass(1100);
    expect(clock()).toBe("1:01 / 5:04");
  });

  it("stand still during a count-in", async () => {
    const { push } = await byHand();
    await push({ state: "count_in" });
    expect(screen.getByText("Counting in - bar 3 - Chorus 1")).toBeTruthy();
    pass(2000);
    expect(clock()).toBe("1:00 / 5:04");
    await push({ state: "playing" });
    pass(1100);
    expect(clock()).toBe("1:01 / 5:04");
  });

  it("run from the position of the last push, also when that push repeats the one before", async () => {
    const { push } = await byHand();
    await push({ state: "playing" });
    pass(2100);
    expect(clock()).toBe("1:02 / 5:04");
    await push({ state: "playing" });
    expect(clock()).toBe("1:00 / 5:04");
  });
});

describe("the waveform strip on the Leader tab", () => {
  it("shows the sections of the loaded song on the waveform", async () => {
    await leaderTab();
    const strip = within(await screen.findByTestId("leader-wave"));
    expect(strip.getByText("Verse 1")).toBeTruthy();
    expect(strip.getByText("Chorus 1")).toBeTruthy();
    expect(strip.getByText("Bridge")).toBeTruthy();
  });

  it("a tap inside a section while playing jumps to that section, as the desk's strip does", async () => {
    const s = await leaderTab();
    await playing(s);
    await within(await screen.findByTestId("leader-wave")).findByText("Chorus 1"); // the waveform is drawn
    tapAt(0.09); // 1313280 of 14592000 samples: inside Verse 1
    await waitFor(() => expect(s.calls).toContain('leader.jump("verse-1","bar")'));
    expect(seeking(s)).toEqual([]);
  });

  it("a tap outside every section does nothing: only the 5 s buttons seek", async () => {
    const s = await leaderTab();
    await playing(s);
    await within(await screen.findByTestId("leader-wave")).findByText("Prayer"); // the waveform is drawn
    tapAt(0.99); // 14446080 of 14592000 samples: the outro tail after the last section
    tapAt(0.09); // a tap inside a section still jumps, so the tap before it was handled
    await waitFor(() => expect(s.calls).toContain('leader.jump("verse-1","bar")'));
    expect(s.calls.filter((c) => c.startsWith("leader.jump"))).toHaveLength(1);
    expect(seeking(s)).toEqual([]);
  });

  it("+5 s seeks five seconds on from the position the engine pushed", async () => {
    // the fake pushes the transport four times a second on a real 250 ms clock: keep that clock from moving the
    // position between the push and the tap (a tick in that window read 60000, not 48000)
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const s = await leaderTab();
    await playing(s, 48000);
    fireEvent.click(screen.getByRole("button", { name: "More" })); // the leader's 5 s buttons live in More
    fireEvent.click(await screen.findByRole("button", { name: "+5 s" }));
    await waitFor(() => expect(seeking(s)).toContain("leader.seek(288000)")); // 48000 + 240000
  });

  it("a tap while stopped calls nothing and More says why", async () => {
    const s = await leaderTab();
    await screen.findByTestId("leader-wave");
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    expect(screen.getByText("Seek works while a song plays")).toBeTruthy();
    tapAt(0.5);
    fireEvent.click(screen.getByRole("button", { name: "+5 s" }));
    fireEvent.click(screen.getByRole("button", { name: "-5 s" }));
    expect(seeking(s)).toEqual([]);
  });

  it("carries each section's short name too, for a section too narrow for its label", async () => {
    await leaderTab();
    const strip = within(await screen.findByTestId("leader-wave"));
    expect(strip.getByText("V1")).toBeTruthy(); // "Verse 1"
    expect(strip.getByText("C1")).toBeTruthy(); // "Chorus 1"
    expect(strip.getByText("B")).toBeTruthy(); // "Bridge"
  });

  it("asks for a song's waveform once, and once more for another song", async () => {
    const s = await leaderTab();
    await screen.findByTestId("leader-wave");
    await waitFor(() => expect(asking(s)).toEqual(['leader.waveform("gg")']));
    await playing(s, 1000);
    expect(asking(s)).toHaveLength(1); // the transport moved, the song did not
    await act(async () => {
      s.patchView({ transport: { ...s.getView().transport, song_id: "ml", section_id: "verse-1" } });
    });
    await waitFor(() => expect(asking(s)).toEqual(['leader.waveform("gg")', 'leader.waveform("ml")']));
  });
});
