// @vitest-environment jsdom
// Compact mix list (owner, 2026-11-28): with a lot of tracks the phone's "Everything in your mix" list must fit
// on one short row per sound, so a musician can find their sound fast.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); vi.useRealTimers(); });

/** a phone that is listening: it lands on the mix screen */
async function mixScreen(opts: FakeOptions = {}) {
  const s = createFakeSession(opts);
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return s;
}

const list = () => document.querySelector(".mixlist") as HTMLElement;
/** jsdom has no layout: give the slider the width a drag needs */
function laidOut(el: HTMLElement, width = 300) {
  el.getBoundingClientRect = (() => ({
    left: 0, top: 0, right: width, bottom: 40, width, height: 40, x: 0, y: 0, toJSON: () => ({}),
  })) as () => DOMRect;
  return el;
}

describe("compact mix list on the phone", () => {
  it("Compact puts the list on one row per sound and its slider still changes the level", async () => {
    const s = await mixScreen();
    const toggle = screen.getByRole("button", { name: "Compact" });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(list().className).not.toContain("compact");
    // the first visit: the roomy rows and the two helping lines, in the flow above the list
    expect(screen.getByText("Drag a level sideways to change it. Tap a name for more.")).toBeTruthy();
    expect(screen.getByText(/^More me raises your own sound/)).toBeTruthy();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(list().className).toContain("compact");
    const fader = laidOut(screen.getByRole("slider", { name: "Kick level" }));
    fireEvent.pointerDown(fader, { clientX: 10, pointerId: 1 });
    fireEvent.pointerMove(fader, { clientX: 70, pointerId: 1 });
    fireEvent.pointerUp(fader, { clientX: 70, pointerId: 1 });
    expect(s.calls.some((c) => c.startsWith("mix.setSend"))).toBe(true);
  });

  it("restores the choice from localStorage", async () => {
    localStorage.setItem("wedgeless.compact_mix", "1");
    await mixScreen();
    expect(list().className).toContain("compact");
    expect(screen.getByRole("button", { name: "Compact" }).getAttribute("aria-pressed")).toBe("true");
  });
});

/** jsdom has no layout: a box at a given distance down the screen */
const at = (top: number, height = 800) => (() => ({
  left: 0, top, right: 390, bottom: top + height, width: 390, height, x: 0, y: top, toJSON: () => ({}),
})) as () => DOMRect;

describe("the mix after the first visit", () => {
  it("starts compact and without the helping lines, and a stored choice still wins", async () => {
    await mixScreen();
    cleanup(); // the first visit is over: the phone remembers it was here
    await mixScreen();
    expect(list().className).toContain("compact");
    expect(screen.queryByText("Drag a level sideways to change it. Tap a name for more.")).toBeNull();
    expect(screen.queryByText(/^More me raises your own sound/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Compact" })); // back to the roomy rows, and kept
    cleanup();
    await mixScreen();
    expect(list().className).not.toContain("compact");
  });
});

describe("jump to a group on the phone", () => {
  it("Jump to a group holds one button per group region, in order, and a tap scrolls the list to it", async () => {
    await mixScreen();
    const jump = screen.getByRole("group", { name: "Jump to a group" });
    const regions = [...document.querySelectorAll(".mixlist > section")].map((el) => el.getAttribute("aria-label"));
    expect(regions).toEqual(["Vocals", "Drums", "Bass", "Guitars", "Keys", "Tracks"]); // the fake's mix
    expect(within(jump).getAllByRole("button").map((b) => b.textContent)).toEqual(regions);
    // one tap brings that region's heading to the top of the list's own container
    const box = document.querySelector(".scroll") as HTMLElement;
    const tracks = document.querySelector('[data-jump="tracks"]') as HTMLElement;
    box.getBoundingClientRect = at(0);
    tracks.getBoundingClientRect = at(500);
    fireEvent.click(within(jump).getByRole("button", { name: "Tracks" }));
    expect(box.scrollTop).toBe(500);
    // a jump only scrolls, so it still works while the screen is locked (user story M4)
    fireEvent.click(screen.getByRole("button", { name: "Lock the screen" }));
    const drums = document.querySelector('[data-jump="drums"]') as HTMLElement;
    drums.getBoundingClientRect = at(200);
    const was = box.scrollTop;
    fireEvent.click(within(jump).getByRole("button", { name: "Drums" }));
    expect(box.scrollTop).toBe(was + 200);
  });
});
