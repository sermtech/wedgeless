// @vitest-environment jsdom
// The arrangement editor inside the Library's song editor (CORE-API 11, 2026-11-30 player phase 5): a song's
// arrangements, the blocks of the open one in the order they play, and the edits Save song keeps.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import type { Song } from "../core/protocol";

afterEach(cleanup);
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="library" />);
  return { fake, user: userEvent.setup() };
};
/** the song editor of a library song, opened from its row */
async function edit(user: ReturnType<typeof userEvent.setup>, title = "Gentle Hill") {
  await user.click(screen.getByRole("button", { name: "Edit " + title }));
  return within(await screen.findByLabelText("Song editor"));
}
/** the open arrangement: its blocks, in the order they play */
const blocks = (box: ReturnType<typeof within>) => within(box.getByTestId("arr-blocks")).getAllByRole("listitem").map((li) => li.textContent);
const lastSaved = (fake: ReturnType<typeof createFakeDesk>): Song => fake.callsOf("saveSong").at(-1)!.args[0] as Song;

describe("Arrangements in the song editor", () => {
  it("lists the song's arrangements; the open one shows its blocks in order, each with its bars, and the total", async () => {
    const { user } = open();
    const editor = await edit(user);
    expect(editor.getByRole("button", { name: "Open Sunday short" })).toBeTruthy();
    expect(editor.getByRole("button", { name: "Open The whole song" })).toBeTruthy();
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    expect(arr.getByRole("button", { name: "Intro 5 bars" })).toBeTruthy();
    expect(arr.getByRole("button", { name: "Verse 1 6 bars" })).toBeTruthy();
    expect(arr.getByRole("button", { name: "Chorus 1 6 bars" })).toBeTruthy();
    expect(blocks(arr).map((t) => t!.replace(/\s+/g, " "))).toEqual([
      "Intro 5 bars", "Verse 1 6 bars", "Chorus 1 6 bars",
    ]);
    expect(arr.getByTestId("arr-total").textContent).toContain("17 bars, 0:57");
  });

  it("New arrangement is every section in the order they were recorded, and saves with ids of its own", async () => {
    const { fake, user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "New arrangement" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement New arrangement" }));
    expect(within(arr.getByTestId("arr-blocks")).getAllByRole("listitem")).toHaveLength(14);
    expect(blocks(arr)[0]).toContain("Intro");
    expect(blocks(arr).at(-1)).toContain("Prayer");
    await user.click(editor.getByRole("button", { name: "Save song" }));
    const saved = lastSaved(fake).arrangements!.at(-1)!;
    expect(saved.blocks).toHaveLength(14);
    expect(saved.blocks.map((b) => b.section_id)).toEqual(["intro", "verse-1", "pre-chorus-1", "chorus-1", "verse-2", "pre-chorus-2", "chorus-2", "interlude", "bridge-1", "bridge-2", "chorus-3", "tag", "outro", "prayer"]);
    expect(new Set(saved.blocks.map((b) => b.id)).size).toBe(14);
  });

  it("Earlier, Later, Alt+arrow and a drag by the hand move the block that is open", async () => {
    const { user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    await user.click(arr.getByRole("button", { name: "Verse 1 6 bars" }));
    await user.click(arr.getByRole("button", { name: "Earlier" }));
    expect(blocks(arr)[0]).toContain("Verse 1");
    await user.click(arr.getByRole("button", { name: "Later" }));
    expect(blocks(arr)[1]).toContain("Verse 1");
    fireEvent.keyDown(arr.getByRole("button", { name: "Intro 5 bars" }), { key: "ArrowRight", altKey: true });
    expect(blocks(arr)[1]).toContain("Intro");
    // by the hand: the last block is dragged onto the first place
    fireEvent.dragStart(arr.getByRole("button", { name: "Move Chorus 1 by hand" }));
    fireEvent.dragOver(arr.getByRole("button", { name: "Verse 1 6 bars" }));
    fireEvent.drop(arr.getByRole("button", { name: "Verse 1 6 bars" }));
    expect(blocks(arr)[0]).toContain("Chorus 1");
  });

  it("Duplicate and Remove change the open arrangement, and Delete asks first", async () => {
    const { user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    await user.click(arr.getByRole("button", { name: "Verse 1 6 bars" }));
    await user.click(arr.getByRole("button", { name: "Duplicate block" }));
    expect(blocks(arr)).toHaveLength(4);
    await user.click(arr.getByRole("button", { name: "Remove block" }));
    expect(blocks(arr)).toHaveLength(3);
    expect(arr.queryByRole("button", { name: "Remove block" })).toBeNull(); // no block is open now
    await user.click(editor.getByRole("button", { name: "Delete The whole song" }));
    const ask = within(await screen.findByRole("dialog", { name: "Delete the arrangement" }));
    expect(ask.getByText(/is taken out of this song/)).toBeTruthy();
    await user.click(ask.getByRole("button", { name: "Delete arrangement" }));
    await waitFor(() => expect(editor.queryByRole("button", { name: "Open The whole song" })).toBeNull());
  });

  it("From bar, To bar and Pickup trim a block and keep a pickup, and Save song sends them", async () => {
    const { fake, user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    await user.click(arr.getByRole("button", { name: "Chorus 1 6 bars" }));
    const from = arr.getByLabelText("From bar");
    fireEvent.change(from, { target: { value: "3" } });
    fireEvent.keyDown(from, { key: "Enter" });
    await waitFor(() => expect(arr.getByRole("button", { name: "Chorus 1 4 bars" })).toBeTruthy());
    expect(arr.getByTestId("arr-total").textContent).toContain("15 bars");
    await user.selectOptions(arr.getByLabelText("Pickup beats"), "2");
    await user.click(editor.getByRole("button", { name: "Save song" }));
    const block = lastSaved(fake).arrangements![0]!.blocks.find((b) => b.section_id === "chorus-1")!;
    expect(block).toMatchObject({ id: "b-chorus", from_bar: 3, early_beats: 2 });
  });

  it("Add section puts one more block of that section after the last, with a new id", async () => {
    const { fake, user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    await user.click(arr.getByRole("button", { name: "Add Verse 1" }));
    expect(blocks(arr)).toHaveLength(4);
    expect(blocks(arr).at(-1)).toContain("Verse 1");
    await user.click(editor.getByRole("button", { name: "Save song" }));
    const saved = lastSaved(fake).arrangements![0]!;
    expect(saved.blocks.map((b) => b.id).slice(0, 3)).toEqual(["b-intro", "b-verse", "b-chorus"]);
    expect(new Set(saved.blocks.map((b) => b.id)).size).toBe(4);
  });

  it("a block whose section is gone says Section removed and stops the save with a sentence", async () => {
    const { fake, user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Open Sunday short" }));
    await user.click(editor.getByRole("button", { name: "Remove section 2" })); // Verse 1, a block of the open arrangement
    const arr = within(editor.getByRole("region", { name: "Arrangement Sunday short" }));
    expect(arr.getByRole("button", { name: "Section removed" })).toBeTruthy();
    await user.click(editor.getByRole("button", { name: "Save song" }));
    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("Sunday short, block 2: its section was removed");
    expect(fake.callsOf("saveSong")).toEqual([]);
  });

  it("Rename gives an arrangement another name", async () => {
    const { user } = open();
    const editor = await edit(user);
    await user.click(editor.getByRole("button", { name: "Rename Sunday short" }));
    const name = editor.getByLabelText("Name of Sunday short");
    await user.clear(name);
    await user.type(name, "Short Sunday{Enter}");
    expect(editor.getByRole("button", { name: "Open Short Sunday" })).toBeTruthy();
  });
});
