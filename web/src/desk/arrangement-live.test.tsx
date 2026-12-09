// @vitest-environment jsdom
// Live, on a setlist item that plays an arrangement (CORE-API 11, 2026-11-30 player phase 5): the strip and the sections
// pane show the arrangement's blocks in their order, the block playing, and the arrangement's own time.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import type { Setlist, Transport } from "../core/protocol";

afterEach(cleanup);
/** the sample setlist, its first song played as "Sunday short": Intro, Verse 1, Chorus 1 in 17 bars (0:56) */
const SHORT: Setlist[] = [{
  schema: 2, id: "sunday", name: "Sunday Set A",
  items: [
    { id: "i1", song_id: "gentle-hill", count_in_bars: 1, start_section: null, transition: "stop", arrangement_id: "short", notes: "" },
    { id: "i2", song_id: "paper-boats", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
  ],
}];
/** playing, one second into Verse 1: 0:19 in the arrangement */
const open = (t: Partial<Transport> = {}) => {
  const fake = createFakeDesk({ setlists: SHORT });
  render(<App backend={fake.backend} initialPage="playback" />);
  fake.setTransport({ state: "playing", song_id: "gentle-hill", index: 0, item_id: "i1", position: 1_000_000, ...t });
  return fake;
};
const strip = () => within(screen.getByRole("group", { name: "Playback now" }));
const transport = () => within(screen.getByRole("region", { name: "Transport" }));

describe("the strip and the sections pane on an arrangement", () => {
  it("shows the arrangement's blocks, in their order, and not the sections it leaves out", async () => {
    open();
    const wave = within(await screen.findByTestId("wavebar-wave"));
    expect(await wave.findByText("Chorus 1")).toBeTruthy();
    expect(wave.getByText("Intro")).toBeTruthy();
    expect(wave.queryByText("Prayer")).toBeNull();
    expect(transport().getByRole("button", { name: "Jump to Chorus 1" })).toBeTruthy();
    expect(transport().queryByRole("button", { name: "Jump to Prayer" })).toBeNull();
  });

  it("counts time in arrangement time and skips through seekArr", async () => {
    const fake = open();
    await waitFor(() => expect(screen.getByTestId("wavebar-time").textContent).toBe("0:19 / 0:56"));
    const user = userEvent.setup();
    await user.click(strip().getByRole("button", { name: "+5 s" }));
    await waitFor(() => expect(fake.callsOf("seekArr").map((c) => c.args)).toEqual([[1_192_000]]));
    expect(fake.callsOf("seek")).toEqual([]);
  });

  it("a jump from the sections pane or a block's label sends jumpBlock", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(transport().getByRole("button", { name: "Jump to Chorus 1" }));
    await waitFor(() => expect(fake.callsOf("jumpBlock").map((c) => c.args)).toEqual([["b-chorus", "bar"]]));
    const wave = within(await screen.findByTestId("wavebar-wave"));
    await user.click(wave.getByRole("button", { name: "Jump to Verse 1" }));
    await waitFor(() => expect(fake.callsOf("jumpBlock").map((c) => c.args)).toEqual([["b-chorus", "bar"], ["b-verse", "bar"]]));
    expect(fake.callsOf("jump")).toEqual([]);
  });

  it("marks the block playing, and the one a queued jump lands on", async () => {
    const fake = open();
    await waitFor(() => expect(transport().getByRole("button", { name: "Jump to Verse 1" }).getAttribute("aria-current")).toBe("true"));
    expect(transport().getByRole("button", { name: "Jump to Intro" }).getAttribute("aria-current")).toBeNull();
    fake.setTransport({ queue: [{ id: 7, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1_500_000 }] });
    await waitFor(() => expect(transport().getByRole("button", { name: "Jump to Chorus 1" }).closest("li")!.textContent).toContain("NEXT"));
    expect(transport().getByRole("button", { name: "Jump to Intro" }).closest("li")!.textContent).not.toContain("NEXT");
  });
});
