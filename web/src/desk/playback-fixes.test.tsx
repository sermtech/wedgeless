// @vitest-environment jsdom
// The Playback and Library fixes: the setlist editor warns before it loses changes, the queued next
// song says when it starts, a new section is named by its kind, and the status line names the section once.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { Song } from "../core/protocol";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
/** the setlists and their editor live in the Playback page's third pane, behind Plan */
const openPlan = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(await screen.findByRole("button", { name: "Plan" }));
  return screen.findByRole("region", { name: "Setlists" });
};
const open = (page: string, opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage={page} />);
  return fake;
};

describe("Setlist edits are not lost", () => {
  it("Esc in the unsaved-changes question keeps editing and does not fade the ears", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await user.selectOptions(await within(lists).findByLabelText("Count-in 1"), "2");
    await user.click(within(lists).getByRole("button", { name: "Close" }));
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(within(lists).getByRole("button", { name: "Save setlist" })).toBeTruthy();
    expect(fake.callsOf("fadeAllEars")).toHaveLength(0);
    await user.keyboard("{Escape}"); // no dialog now: Esc is Fade all ears again
    await waitFor(() => expect(fake.callsOf("fadeAllEars")).toHaveLength(1));
  });

  it("Close on a changed setlist asks first: Keep editing stays, Discard throws the changes away", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    const countIn = await within(lists).findByLabelText("Count-in 1");
    expect(within(lists).queryByText("Unsaved changes")).toBeNull();
    await user.selectOptions(countIn, "2");
    expect(within(lists).getByText("Unsaved changes")).toBeTruthy();
    await user.click(within(lists).getByRole("button", { name: "Close" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Save the changes to Sunday Set A?");
    await user.click(within(dialog).getByRole("button", { name: "Keep editing" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(within(lists).getByRole("button", { name: "Save setlist" })).toBeTruthy();
    await user.click(within(lists).getByRole("button", { name: "Close" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull());
    expect(fake.callsOf("saveSetlist")).toHaveLength(0);
  });

  it("Save in that dialog saves the setlist and closes the editor", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await user.selectOptions(await within(lists).findByLabelText("Count-in 1"), "2");
    await user.click(within(lists).getByRole("button", { name: "Close" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(fake.callsOf("saveSetlist")).toHaveLength(1));
    const saved = fake.callsOf("saveSetlist")[0]!.args[0] as { id: string; items: { count_in_bars: number }[] };
    expect(saved.id).toBe("sunday");
    expect(saved.items[0]!.count_in_bars).toBe(2);
    expect(saved.items).toHaveLength(6); // the sample setlist's six rows
    await waitFor(() => expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull());
  });

  it("Close with nothing changed closes at once, with no question", async () => {
    open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await within(lists).findByRole("button", { name: "Save setlist" });
    expect(within(lists).queryByText("Unsaved changes")).toBeNull();
    await user.click(within(lists).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull());
  });
});

describe("Playback words", () => {
  it("the status line names the section once, as Now", async () => {
    const fake = open("playback");
    fake.setTransport({ state: "playing", section_id: "verse-1" });
    expect(await screen.findByText("Now: Verse 1")).toBeTruthy();
  });
});

describe("Section names in the Library", () => {
  /** a three-section song, so a new section has room after the last one (the sample song runs to its end) */
  const THREE: Song[] = [{
    schema: 1, id: "gentle-hill", title: "Gentle Hill", artist: "Sample data", key: "G", sample_rate: 48000,
    length_samples: 8400000, first_downbeat_sample: 48000, tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] }],
    stems: [{ id: "drums", file: "Drums.wav", name: "Drums", channels: 2, role: "drums", group: "drums", default_db: 0, pan: 0, house: true }],
    sections: [
      { id: "intro", kind: "intro", label: "Intro", start_sample: 48000, end_sample: 688000 },
      { id: "verse-1", kind: "verse", label: "Verse 1", start_sample: 688000, end_sample: 1968000 },
      { id: "chorus-1", kind: "chorus", label: "Chorus 1", start_sample: 1968000, end_sample: 3248000 },
    ],
    midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
  }];

  it("a new section is named by its kind, and changing the kind renames it until you type a label", async () => {
    open("library", { songs: THREE });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Edit Gentle Hill" }));
    const editor = await screen.findByLabelText("Song editor");
    await user.click(within(editor).getByRole("button", { name: "Add section" }));
    const label = () => within(editor).getByLabelText("Label 4") as HTMLInputElement;
    expect(label().value).toBe("Custom");
    await user.selectOptions(within(editor).getByLabelText("Kind 4"), "chorus");
    expect(label().value).toBe("Chorus");
    await user.selectOptions(within(editor).getByLabelText("Kind 4"), "pre_chorus");
    expect(label().value).toBe("Pre chorus");
    await user.clear(label());
    await user.type(label(), "Big build");
    await user.selectOptions(within(editor).getByLabelText("Kind 4"), "bridge");
    expect(label().value).toBe("Big build");
  });

  it("two sections of the same kind get different names, so their buttons can be told apart", async () => {
    open("library", { songs: THREE });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Edit Gentle Hill" }));
    const editor = await screen.findByLabelText("Song editor");
    for (let i = 0; i < 2; i++) await user.click(within(editor).getByRole("button", { name: "Add section" }));
    const label = (n: number) => (within(editor).getByLabelText("Label " + n) as HTMLInputElement).value;
    expect([label(4), label(5)]).toEqual(["Custom", "Custom 2"]);
    await user.selectOptions(within(editor).getByLabelText("Kind 4"), "tag");
    await user.selectOptions(within(editor).getByLabelText("Kind 5"), "tag");
    expect([label(4), label(5)]).toEqual(["Tag", "Tag 2"]);
  });
});

describe("Setlists are easy to copy, search and delete", () => {
  it("Duplicate on a setlist saves a copy named \"<name> copy\" with the same songs, and the loaded setlist stays loaded", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Duplicate Sunday Set A" }));
    await waitFor(() => expect(fake.callsOf("saveSetlist")).toHaveLength(1));
    const saved = fake.callsOf("saveSetlist")[0]!.args[0] as { id: string; name: string; items: { song_id: string }[] };
    expect(saved.name).toBe("Sunday Set A copy");
    expect(saved.id).toBe("sunday-set-a-copy");
    // the sample setlist's six rows come with the copy, ids and all
    expect(saved.items.map((it) => it.song_id)).toEqual(["gentle-hill", "paper-boats", "morning-light", "steady-river", "quiet-harbor", "all-my-days"]);
    expect(await within(lists).findByRole("button", { name: "Sunday Set A copy" })).toBeTruthy();
    expect(fake.callsOf("selectSetlistItem")).toHaveLength(0);
    expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull();
    await user.click(within(lists).getByRole("button", { name: "Back to live" }));
    expect(screen.getByRole("region", { name: "Setlist now" }).textContent).toContain("Sunday Set A");
  });

  it("Search songs filters the library and the import folders as you type, and says so when nothing matches", async () => {
    open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await user.click(within(lists).getByRole("button", { name: "Add song" }));
    const picker = within(within(lists).getByRole("region", { name: "Add a song" }));
    const search = picker.getByLabelText("Search songs");
    await picker.findByText("Joy to the World"); // the import folders have answered
    expect(picker.getByText("Gentle Hill")).toBeTruthy();
    await user.type(search, "PAPER");
    expect(picker.queryByText("Gentle Hill")).toBeNull();
    expect(picker.queryByText("Joy to the World")).toBeNull();
    expect(picker.getByText("Paper Boats")).toBeTruthy();
    await user.clear(search);
    expect(picker.getByText("Gentle Hill")).toBeTruthy();
    expect(picker.getByText("Joy to the World")).toBeTruthy();
    await user.type(search, "zzzz");
    expect(picker.queryByText("Gentle Hill")).toBeNull();
    expect(picker.getByText('No song in the library matches "zzzz".')).toBeTruthy();
    expect(picker.getByText('Nothing in your import folders matches "zzzz".')).toBeTruthy();
  });

  it("Delete setlist asks first: Cancel and Esc leave the setlist open, Delete deletes it", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    const deleteButton = () => within(lists).getByRole("button", { name: "Delete setlist" });
    await within(lists).findByRole("button", { name: "Save setlist" });
    await user.click(deleteButton());
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Delete Sunday Set A?");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(fake.callsOf("deleteSetlist")).toHaveLength(0);
    expect(within(lists).getByRole("button", { name: "Save setlist" })).toBeTruthy();
    await user.click(deleteButton());
    expect((await screen.findByRole("dialog")).getAttribute("aria-modal")).toBe("true");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(fake.callsOf("deleteSetlist")).toHaveLength(0);
    expect(fake.callsOf("fadeAllEars")).toHaveLength(0);
    expect(within(lists).getByRole("button", { name: "Save setlist" })).toBeTruthy();
    await user.click(deleteButton());
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(fake.callsOf("deleteSetlist")).toHaveLength(1));
    expect(fake.callsOf("deleteSetlist")[0]!.args[0]).toBe("sunday");
    await waitFor(() => expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull());
  });
});
