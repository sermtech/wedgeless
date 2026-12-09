// @vitest-environment jsdom
// The leader's phone on an item that plays an arrangement (CORE-API 11, 2026-11-30 player phase 5): the grid and the
// waveform are the arrangement's blocks in order, and a jump or a 5 s seek is one of the arrangement.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeSession } from "./fake";

afterEach(() => { cleanup(); vi.useRealTimers(); });

/** the Leader tab of a phone playing the sample song as "Sunday short": Intro, Verse 1, Chorus 1 in 17 bars */
async function leaderTab() {
  const s = createFakeSession({ role: "leader", arrangement: "short" });
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  await act(async () => { s.patchView({ isLeader: true }); });
  fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
  return s;
}
const grid = () => within(screen.getByRole("group", { name: "Sections" }));
const strip = () => within(screen.getByTestId("leader-wave"));

describe("the leader's phone on an arrangement", () => {
  it("shows the arrangement's blocks as the section buttons, in their order", async () => {
    await leaderTab();
    expect(grid().getByRole("button", { name: "Jump to Intro" })).toBeTruthy();
    expect(grid().getByRole("button", { name: "Jump to Verse 1" })).toBeTruthy();
    expect(grid().getByRole("button", { name: "Jump to Chorus 1" })).toBeTruthy();
    expect(grid().queryByRole("button", { name: "Jump to Prayer" })).toBeNull();
    expect(strip().getByText("Chorus 1")).toBeTruthy();
    expect(strip().queryByText("Prayer")).toBeNull();
  });

  it("a block's button jumps by block, not by section", async () => {
    const s = await leaderTab();
    await act(async () => {
      s.patchView({ transport: { ...s.getView().transport, state: "playing", position: 48000 } });
    });
    fireEvent.click(grid().getByRole("button", { name: "Jump to Chorus 1" }));
    await waitFor(() => expect(s.calls).toContain('leader.jumpBlock("b-chorus","bar")'));
    expect(s.calls.filter((c) => c.startsWith("leader.jump("))).toEqual([]);
  });

  it("counts the arrangement's own time, and the 5 s buttons seek in arrangement time", async () => {
    // the fake's 250 ms clock would move the position under this fixed expectation: freeze it
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const s = await leaderTab();
    await act(async () => {
      s.patchView({
        transport: { ...s.getView().transport, state: "playing", position: 1_000_000, block: { id: "b-verse", index: 1, count: 3 }, arr_position: 952_000, arr_length: 2_720_000 },
      });
    });
    await waitFor(() => expect(screen.getByTestId("leader-wave-time").textContent).toBe("0:19 / 0:56"));
    expect(screen.getByRole("button", { name: "Jump to Verse 1" }).getAttribute("aria-current")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    fireEvent.click(await screen.findByRole("button", { name: "+5 s" }));
    await waitFor(() => expect(s.calls).toContain("leader.seekArr(1192000)"));
    expect(s.calls.filter((c) => c.startsWith("leader.seek("))).toEqual([]);
  });
});
