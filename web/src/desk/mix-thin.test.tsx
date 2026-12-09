// @vitest-environment jsdom
// Thin strips (owner, 2026-11-28): on a song with many channels the engineer must move faster, so every strip
// can be about half as wide without losing Mute or Solo.
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });
/** the Mix page with desk.css in the document, so getComputedStyle sees the real styles */
const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="mix" />);
  const style = document.createElement("style");
  style.textContent = readFileSync("src/desk/desk.css", "utf8");
  document.head.appendChild(style);
  return fake;
};

const stripsRow = () => document.querySelector(".strips") as HTMLElement;
const stripOf = (n: number) => document.querySelector(`[data-strip="${n}"]`) as HTMLElement;
const widthOf = (el: Element) => parseFloat(getComputedStyle(el).width);

describe("thin strips on the Mix page", () => {
  it("Thin strips narrows every strip and turns Mute and Solo into M and S, which still mute and solo", async () => {
    const fake = open();
    const user = userEvent.setup();
    expect(widthOf(stripOf(1))).toBe(84); // the wide strip of the stage 2 console
    const toggle = screen.getByRole("button", { name: "Thin strips" });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    await user.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(stripsRow().className).toContain("thin");
    expect(widthOf(stripOf(1))).toBeLessThanOrEqual(42); // half the wide strip: twice as many faders in view
    const mute = within(stripOf(1)).getByRole("button", { name: "Mute Kick" });
    expect(mute.textContent).toBe("M");
    await user.click(mute);
    expect(fake.callsOf("setMixMute")[0]!.args).toEqual(["ana", "in:1", true]);
    const solo = within(stripOf(1)).getByRole("button", { name: "Solo Kick" });
    expect(solo.textContent).toBe("S");
    await user.click(solo);
    expect(fake.callsOf("setSolo")[0]!.args.slice(0, 2)).toEqual(["in:1", "ana"]);
  });

  it("keeps the choice in localStorage and restores it on the next render", async () => {
    open();
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Thin strips" }));
    expect(localStorage.getItem("wedgeless.thin_strips")).toBe("1");
    cleanup();
    open();
    expect(stripsRow().className).toContain("thin");
    expect(screen.getByRole("button", { name: "Thin strips" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("off is today's look: the wide strips with the full Mute and Solo words", () => {
    open();
    expect(stripsRow().className).not.toContain("thin");
    expect(widthOf(stripOf(1))).toBe(84); // the wide strip of the stage 2 console
    expect(within(stripOf(1)).getByRole("button", { name: "Mute Kick" }).textContent).toBe("Mute");
    expect(within(stripOf(1)).getByRole("button", { name: "Solo Kick" }).textContent).toBe("Solo");
  });
});
