// @vitest-environment jsdom
// The Mix page's strips row holds more strips than fit: the engineer must see there is more, and the strips a PC
// person reaches for all night (Click, Guide, the sound marked Me) stay at the left without scrolling.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="mix" />);
  return fake;
};

/** the faders of the strips inside a region, in the order they are drawn (the pan sliders are not faders) */
const fadersIn = (box: HTMLElement) => [...box.querySelectorAll('[data-testid^="fader:"]')].map((s) => s.getAttribute("aria-label"));

/** jsdom has no layout: give the strips row the size the desk page really has */
const rowSize = (over: { scrollWidth?: number; clientWidth?: number; scrollLeft?: number }) => {
  const el = document.querySelector(".strips") as HTMLElement;
  for (const [k, v] of Object.entries(over)) Object.defineProperty(el, k, { value: v, writable: true, configurable: true });
  return el;
};

describe("Mix strips row", () => {
  it("shows More strips only when strips are hidden on the right, and More and Back move the row", async () => {
    open();
    const user = userEvent.setup();
    expect(screen.queryByRole("button", { name: "More strips" })).toBeNull();
    const el = rowSize({ scrollWidth: 2924, clientWidth: 988, scrollLeft: 0 });
    fireEvent.scroll(el);
    await screen.findByRole("button", { name: "More strips" });
    expect(screen.queryByRole("button", { name: "Back" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "More strips" }));
    expect(el.scrollLeft).toBeGreaterThan(500);
    fireEvent.scroll(el);
    await screen.findByRole("button", { name: "Back" });
    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(el.scrollLeft).toBe(0);
  });

  it("the cue follows a resize: a row that then fits shows no cue at all", async () => {
    open();
    const el = rowSize({ scrollWidth: 2924, clientWidth: 988, scrollLeft: 400 });
    fireEvent.scroll(el);
    await screen.findByRole("button", { name: "Back" });
    expect(screen.getByRole("button", { name: "More strips" })).toBeTruthy();
    Object.defineProperty(el, "scrollWidth", { value: 900, writable: true, configurable: true });
    Object.defineProperty(el, "scrollLeft", { value: 0, writable: true, configurable: true });
    fireEvent(window, new Event("resize"));
    await waitFor(() => expect(screen.queryByRole("button", { name: "More strips" })).toBeNull());
    expect(screen.queryByRole("button", { name: "Back" })).toBeNull();
  });

  it("the Pinned strips group holds Click and Guide, and the Me strip once a sound is marked, each shown once", async () => {
    open();
    const user = userEvent.setup();
    const pinned = screen.getByRole("group", { name: "Pinned strips" });
    expect(fadersIn(pinned)).toEqual(["Click", "Guide"]);
    // the scrolling part holds the rest, and never a second copy of a pinned strip
    const tracks = screen.getByRole("region", { name: "Tracks" });
    expect(fadersIn(tracks)).toEqual(["Drums", "Percussion", "Bass", "Keys", "Guitars", "Backing vocals", "Pads and FX", "Other"]);
    // marking a channel Me carries it into the pinned group, once
    const kick = document.querySelector('[data-strip="1"]') as HTMLElement;
    await user.click(within(kick).getByRole("button", { name: /^Me$/ }));
    expect(fadersIn(pinned)).toEqual(["Click", "Guide", "Kick"]);
    expect(document.querySelectorAll('[data-strip="1"]')).toHaveLength(1);
    expect(fadersIn(document.querySelector("section[aria-label='Desk channels']") as HTMLElement)).not.toContain("Kick");
  });

  it("each group shortcut chip carries the full group name", () => {
    open();
    expect(screen.getByRole("button", { name: "Drums" }).getAttribute("title")).toBe("Drums");
    expect(screen.getByRole("button", { name: "Backing vocals" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Pads and FX" })).toBeTruthy();
  });
});
