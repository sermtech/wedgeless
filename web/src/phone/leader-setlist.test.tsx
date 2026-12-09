// @vitest-environment jsdom
// The leader's setlist on a phone: a double tap on Next song or Previous moves one song, a row is chosen by its own id
// (the list may have changed under the finger), and the sections grid is the one of the row that plays, not of the first
// row that holds the same song.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeSession } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });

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
const upto = (s: FakeSession, name: string) => s.calls.filter((c) => c.startsWith(name));

describe("the leader's setlist on a phone", () => {
  it("a double tap on Next song moves one song, and so does one on Previous", async () => {
    const s = await leaderTab();
    await act(async () => { s.patchView({ setlist: { ...s.getView().setlist, index: 1 } }); });
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const sheet = screen.getByRole("dialog", { name: "More" });
    const next = within(sheet).getByRole("button", { name: "Next song" });
    fireEvent.click(next);
    fireEvent.click(next);
    expect(upto(s, "leader.nextItem")).toEqual(["leader.nextItem()"]);
    const prev = within(sheet).getByRole("button", { name: "Previous" });
    fireEvent.click(prev);
    fireEvent.click(prev);
    expect(upto(s, "leader.prevItem")).toEqual(["leader.prevItem()"]);
  });

  it("a setlist row is chosen by its id, not by where it stood in the list", async () => {
    const s = await leaderTab();
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    const sheet = screen.getByRole("dialog", { name: "More" });
    const third = s.getView().setlist.items[2]!;
    fireEvent.click(within(sheet).getByRole("button", { name: /Steady River/ }));
    expect(upto(s, "leader.selectSetlistItemById")).toEqual(['leader.selectSetlistItemById("sun",' + JSON.stringify(third.id) + ")"]);
    expect(upto(s, "leader.selectSetlistItem(")).toEqual([]);
  });

  it("the grid is the one of the row that plays when the same song stands twice in the setlist", async () => {
    const s = await leaderTab();
    const items = s.getView().setlist.items;
    await act(async () => {
      s.patchView({
        setlist: { ...s.getView().setlist, index: 1, items: [items[0]!, { ...items[0]!, id: "again", arrangement_id: "short" }, ...items.slice(1)] },
        transport: { ...s.getView().transport, state: "playing", song_id: "gg", index: 1, item_id: "again", position: 48000 },
      });
    });
    const grid = within(screen.getByRole("group", { name: "Sections" }));
    expect(grid.getByRole("button", { name: "Jump to Chorus 1" })).toBeTruthy();
    expect(grid.queryByRole("button", { name: "Jump to Prayer" })).toBeNull(); // the short arrangement has no Prayer
  });
});
