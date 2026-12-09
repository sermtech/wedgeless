// @vitest-environment jsdom
// On the Mix page nothing fades to say what it is: a muted send and a strip outside a solo carry a colour instead.
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
/** the Mix page with desk.css in the document, so getComputedStyle sees the real styles */
const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="mix" />);
  const style = document.createElement("style");
  style.textContent = readFileSync("src/desk/desk.css", "utf8");
  document.head.appendChild(style);
  return fake;
};

const stripOf = (n: number) => document.querySelector(`[data-strip="${n}"]`) as HTMLElement;
const opacityOf = (el: Element | null) => getComputedStyle(el!).opacity;
const bgOf = (el: Element | null) => getComputedStyle(el!).backgroundColor;

describe("Mix strip colours", () => {
  it("a muted send keeps its strip, fill and thumb at full opacity and paints the fill in the muted colour", async () => {
    const fake = open();
    const user = userEvent.setup();
    const kick = stripOf(1);
    const snare = stripOf(2);
    await user.click(within(kick).getByRole("button", { name: "Mute Kick" }));
    await waitFor(() => expect(fake.callsOf("setMixMute")[0]!.args).toEqual(["ana", "in:1", true]));
    await waitFor(() => expect(kick.className).toContain("muted"));
    expect(opacityOf(kick)).toBe("1");
    expect(opacityOf(kick.querySelector(".vfl"))).toBe("1");
    expect(opacityOf(kick.querySelector(".thumb"))).toBe("1");
    expect(bgOf(kick.querySelector(".vfl"))).not.toBe(bgOf(snare.querySelector(".vfl")));
  });

  it("a strip outside the solo keeps full opacity and shows a dashed border instead", async () => {
    open();
    const user = userEvent.setup();
    const kick = stripOf(1);
    await user.click(within(stripOf(2)).getByRole("button", { name: "Solo Snare" }));
    await waitFor(() => expect(kick.className).toContain("dim"));
    expect(opacityOf(kick)).toBe("1");
    expect(opacityOf(kick.querySelector(".vfl"))).toBe("1");
    expect(getComputedStyle(kick).borderStyle).toBe("dashed");
  });
});
