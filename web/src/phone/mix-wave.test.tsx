// @vitest-environment jsdom
// The song strip on every phone (CORE-API section 11, entry "2026-11-27 owner, the strip on every phone"): the mix
// screen shows the loaded song, its state in plain words and the read-only strip, and nothing there seeks.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions, FakeSession } from "./fake";
import type { Transport } from "../core/protocol";

afterEach(() => { cleanup(); vi.useRealTimers(); });

/** a phone that is listening: it lands on the mix screen */
async function mixScreen(opts: FakeOptions = {}) {
  const s = createFakeSession(opts);
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return s;
}

const seeking = (s: FakeSession) => s.calls.filter((c) => c.startsWith("leader.seek"));
const playing = (s: FakeSession, position = 0) => act(async () => {
  s.patchView({ transport: { ...s.getView().transport, state: "playing", section_id: "chorus-1", bar: 3, position } });
});

/** jsdom has no layout: give the strip the size a tap needs (0..width px from its left) */
function track(el: HTMLElement, width = 1000) {
  el.getBoundingClientRect = (() => ({
    left: 0, top: 0, right: width, bottom: 44, width, height: 44, x: 0, y: 0, toJSON: () => ({}),
  })) as () => DOMRect;
  return el;
}

/** the frames and performance.now are the test's, and so are the transport pushes: the fake's own 250 ms ones stop */
async function byHand() {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "performance", "requestAnimationFrame", "cancelAnimationFrame"] });
  const s = await mixScreen();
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

describe("the song strip on the mix screen", () => {
  it("shows the song, its state in plain words, and the sections on the strip", async () => {
    const s = await mixScreen();
    const card = await screen.findByTestId("mix-wave");
    const strip = within(card).getByTestId("leader-wave");
    expect(within(card).getByText("Gentle Hill")).toBeTruthy();
    expect(within(card).getByText("Stopped")).toBeTruthy();
    await within(strip).findByText("Verse 1"); // the waveform is drawn
    expect(within(strip).getByText("Chorus 1")).toBeTruthy();
    expect(within(strip).getByText("Bridge")).toBeTruthy();
    await playing(s);
    expect(within(card).getByText("Playing - Chorus 1")).toBeTruthy();
  });

  it("stands still and says Loading while a start waits for its audio, and during its count-in, then runs on from there", async () => {
    const { push } = await byHand();
    const card = within(screen.getByTestId("mix-wave"));
    await push({ state: "count_in", waiting: true });
    const stood = head();
    expect(card.getByText("Loading - Chorus 1")).toBeTruthy();
    pass(2000);
    expect(clock()).toBe("1:00 / 5:04");
    await push({ state: "count_in", waiting: false });
    expect(card.getByText("Counting in - Chorus 1")).toBeTruthy();
    pass(2000);
    expect(clock()).toBe("1:00 / 5:04");
    expect(head()).toBe(stood);
    await push({ state: "playing" });
    expect(head()).toBe(stood); // no snap
    pass(1100);
    expect(clock()).toBe("1:01 / 5:04");
  });

  it("is read-only: no 5 s buttons, and a tap on the strip seeks nothing", async () => {
    const s = await mixScreen();
    const card = await screen.findByTestId("mix-wave");
    const strip = within(card).getByTestId("leader-wave");
    await within(strip).findByText("Chorus 1"); // the waveform is drawn
    await playing(s);
    expect(screen.queryByRole("button", { name: "-5 s" })).toBeNull();
    expect(screen.queryByRole("button", { name: "+5 s" })).toBeNull();
    expect(screen.queryByText("Seek works while a song plays")).toBeNull();
    fireEvent.click(track(strip), { clientX: 250 });
    await act(async () => {});
    expect(seeking(s)).toEqual([]);
  });

  it("says No song loaded instead of the strip when no song is loaded", async () => {
    const s = await mixScreen();
    await screen.findByTestId("mix-wave");
    await act(async () => {
      s.patchView({
        transport: { ...s.getView().transport, song_id: null, index: null },
        setlist: { id: null, index: null, items: [] },
      });
    });
    expect(await screen.findByText("No song loaded")).toBeTruthy();
    expect(screen.queryByTestId("leader-wave")).toBeNull();
  });

  it("the Leader tab keeps the 5 s buttons, in its More sheet", async () => {
    const s = await mixScreen({ role: "leader" });
    fireEvent.click(screen.getByRole("button", { name: "Leader controls" }));
    fireEvent.change(screen.getByLabelText("PIN from the engineer"), { target: { value: "1234" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Unlock leader controls" })); });
    fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    expect(await screen.findByRole("button", { name: "-5 s" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "+5 s" })).toBeTruthy();
  });
});
