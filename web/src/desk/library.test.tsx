// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import { findImportSongs, findSongs } from "./Library";
import { ConnectionLostError } from "../core/ws-client";
import type { BrowseEntry, Song } from "../core/protocol";

afterEach(cleanup);
const MUSIC = "C:/Users/sample/Music";
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="library" />);
  return { fake, user: userEvent.setup() };
};
const browseTo = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(screen.getByRole("button", { name: "Choose a folder" }));
  const browser = within(await screen.findByRole("region", { name: "Folder browser" }));
  await user.click(await browser.findByRole("button", { name: "Open " + MUSIC }));
  await browser.findByText("New Song");
  return browser;
};

describe("Importing from the folder browser", () => {
  it("lists the import folders, walks into one, shows how many stems a folder has, and imports the picked folder", async () => {
    const { fake, user } = open();
    expect(screen.queryByLabelText("Folder or ZIP path")).toBeNull(); // no path to paste
    const browser = await browseTo(user);
    expect(fake.callsOf("browseLibrary").map((c) => c.args[0] ?? null)).toEqual([null, MUSIC]);
    expect(browser.getByText("3 stems")).toBeTruthy();
    expect(browser.queryByRole("button", { name: "Import Christmas set" })).toBeNull(); // no stems directly in it
    await user.click(browser.getByRole("button", { name: "Open Christmas set" }));
    expect(await browser.findByText("9 stems")).toBeTruthy();
    await user.click(browser.getByRole("button", { name: "Up one folder" }));
    await user.click(await browser.findByRole("button", { name: "Import New Song" }));
    await screen.findByLabelText("Song editor");
    expect(fake.callsOf("importSong")[0]!.args).toEqual([MUSIC + "/New Song"]);
  });

  it("shows the engine's progress while the import runs: which stem and how far", async () => {
    const { fake, user } = open();
    const release = fake.holdImport();
    const browser = await browseTo(user);
    await user.click(browser.getByRole("button", { name: "Import New Song" }));
    act(() => fake.emitImport({ path: MUSIC + "/New Song", state: "running", stem: "Bass DI", index: 2, total: 7, percent: 28 }));
    const bar = await screen.findByRole("progressbar", { name: "Import progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("28");
    expect(screen.getByTestId("import-progress").textContent).toContain("Stem 2 of 7: Bass DI");
    act(() => release());
    await screen.findByLabelText("Song editor");
    expect(screen.queryByRole("progressbar")).toBeNull();
  });

  it("importing the same folder again opens the saved song as an update and saving keeps one song", async () => {
    const { fake, user } = open();
    let browser = await browseTo(user);
    await user.click(browser.getByRole("button", { name: "Import New Song" }));
    await user.selectOptions(await screen.findByLabelText("Role of CL"), "guitar");
    await user.click(screen.getByText("Save song"));
    await waitFor(() => expect(fake.backend.getSnapshot().catalog.songs.filter((s) => s.id === "new-song")).toHaveLength(1));
    browser = await browseTo(user);
    await user.click(browser.getByRole("button", { name: "Import New Song" }));
    const editor = await screen.findByLabelText("Song editor");
    expect(within(editor).getByTestId("update-banner").textContent).toContain("imported before");
    await user.click(screen.getByText("Save song"));
    await waitFor(() => expect(screen.queryByLabelText("Song editor")).toBeNull());
    expect(fake.backend.getSnapshot().catalog.songs.filter((s) => s.title === "New Song")).toHaveLength(1);
  });

  it("a folder outside the import folders is refused with the reason", async () => {
    const { fake, user } = open();
    await user.click(screen.getByText("Folders you can import from"));
    const roots = within(screen.getByRole("group", { name: "Import folders" }));
    expect(roots.getByText(MUSIC)).toBeTruthy();
    await user.type(roots.getByLabelText("Folder to add"), "D:/Stems");
    await user.click(roots.getByRole("button", { name: "Add folder" }));
    await waitFor(() => expect(fake.callsOf("setImportRoots")[0]!.args).toEqual([[MUSIC, "D:/Stems"]])); // the library is always one and is not sent
    expect(await roots.findByText("D:/Stems")).toBeTruthy();
    await user.type(roots.getByLabelText("Folder to add"), "Stems");
    await user.click(roots.getByRole("button", { name: "Add folder" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Stems is not a folder");
    await user.click(roots.getByRole("button", { name: "Remove " + MUSIC }));
    await waitFor(() => expect(fake.callsOf("setImportRoots").at(-1)!.args).toEqual([["D:/Stems"]]));
  });
});

describe("Deleting a song", () => {
  it("asks first, then removes the song from the list", async () => {
    const { fake, user } = open();
    // Open Hands is in the library but not in the sample setlist, so it may be deleted
    await user.click(screen.getByRole("button", { name: "Delete Open Hands" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Delete song" }));
    expect(fake.callsOf("deleteSong")).toHaveLength(0);
    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    expect(fake.callsOf("deleteSong")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Delete Open Hands" }));
    await user.click(within(await screen.findByRole("dialog", { name: "Delete song" })).getByRole("button", { name: "Delete song" }));
    await waitFor(() => expect(screen.queryByText("Open Hands")).toBeNull());
    expect(fake.callsOf("deleteSong")[0]!.args).toEqual(["open-hands"]);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("a song in the loaded setlist stays, and the dialog says why", async () => {
    const { fake, user } = open();
    await user.click(screen.getByRole("button", { name: "Delete Gentle Hill" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Delete song" }));
    await user.click(dialog.getByRole("button", { name: "Delete song" }));
    const why = await dialog.findByRole("alert");
    expect(why.textContent).toContain("is in the loaded setlist Sunday Set A");
    expect(why.getAttribute("data-code")).toBe("busy");
    expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "gentle-hill")).toBe(true);
  });

  it("a playing song stays, and the dialog says to stop it first", async () => {
    const { fake, user } = open();
    act(() => fake.setTransport({ state: "playing", song_id: "paper-boats" }));
    await user.click(screen.getByRole("button", { name: "Delete Paper Boats" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Delete song" }));
    await user.click(dialog.getByRole("button", { name: "Delete song" }));
    expect((await dialog.findByRole("alert")).textContent).toContain("is playing: stop it first");
  });
});

describe("Songs in the import folders", () => {
  it("finds the songs directly in a folder and one folder deeper, and nothing further down", async () => {
    const fake = createFakeDesk();
    const found = await findImportSongs(fake.backend.api);
    expect(found.map((s) => s.name)).toEqual(["Joy to the World", "Silent Night", "New Song", "old-tracks.zip"]);
    expect(found.every((s) => s.song_id === null)).toBe(true);
    expect(found.some((s) => s.name === "Hidden Song")).toBe(false);
    expect(fake.callsOf("browseLibrary").map((c) => c.args[0] ?? null)).not.toContain(MUSIC + "/Christmas set/Archive");
  });

  it("skips a ZIP in a song folder that also holds a folder with stems, keeps ZIPs in a root and in a folder with no stems folder", async () => {
    const e = (name: string, kind: "zip" | "folder", stems: number): BrowseEntry => ({ name, path: "R/" + name, kind, stems, song_id: null });
    const tree: Record<string, BrowseEntry[]> = {
      R: [e("root.zip", "zip", 0), e("both", "folder", 0), e("zips-only", "folder", 0)],
      "R/both": [e("both.zip", "zip", 0), e("both-stems", "folder", 5)],
      "R/zips-only": [e("one.zip", "zip", 0), e("notes", "folder", 0)],
    };
    const found = await findSongs({ browseLibrary: async (p) => ({ path: p ?? null, parent: null, entries: tree[p ?? ""] ?? [] }) }, "R");
    expect(found.map((s) => s.name)).toEqual(["root.zip", "both-stems", "one.zip"]);
  });

  const openSetlist = async () => {
    const fake = createFakeDesk();
    render(<App backend={fake.backend} initialPage="playback" />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Plan" })); // the setlists and their editor live behind Plan
    await user.click(await screen.findByRole("button", { name: "New setlist" }));
    await user.type(screen.getByPlaceholderText("Sunday Set A"), "Christmas");
    await user.click(screen.getByRole("button", { name: "Add song" }));
    const picker = within(await screen.findByRole("region", { name: "Add a song" }));
    return { fake, user, picker };
  };

  it("adding a song from an import folder imports it, saves it as it came, then puts the saved song in the setlist", async () => {
    const { fake, user, picker } = await openSetlist();
    expect(picker.getByText("In the library")).toBeTruthy();
    await user.click(await picker.findByRole("button", { name: "Add Joy to the World" }));
    await waitFor(() => expect((screen.getByLabelText("Song 1") as HTMLSelectElement).value).toBe("joy-to-the-world"));
    const order = fake.calls.filter((c) => c.fn === "importSong" || c.fn === "saveSong").map((c) => c.fn);
    expect(order).toEqual(["importSong", "saveSong"]);
    expect(fake.callsOf("importSong")[0]!.args).toEqual([MUSIC + "/Christmas set/Joy to the World"]);
    expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "joy-to-the-world")).toBe(true);
    expect(picker.getAllByRole("button", { name: "Add Joy to the World" })).toHaveLength(1); // only in the library list now, no longer offered from the folder
  });

  it("a song whose stems need a role is not added; the editor says to open it in the Library", async () => {
    const { fake, user, picker } = await openSetlist();
    await user.click(await picker.findByRole("button", { name: "Add New Song" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Open it in the Library to give every stem a role");
    expect(fake.callsOf("saveSong")).toHaveLength(1);
    expect(screen.queryByLabelText("Song 1")).toBeNull();
    expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "new-song")).toBe(false);
  });

  it("a song already in the library is added without importing", async () => {
    const { fake, user, picker } = await openSetlist();
    await user.click(picker.getByRole("button", { name: "Add Gentle Hill" }));
    expect((screen.getByLabelText("Song 1") as HTMLSelectElement).value).toBe("gentle-hill");
    expect(fake.callsOf("importSong")).toHaveLength(0);
  });
});

describe("Import review notes", () => {
  it("the draft notes name the click or guide the song is missing", async () => {
    const { user } = open();
    const browser = await browseTo(user);
    await user.click(browser.getByRole("button", { name: "Import New Song" }));
    await screen.findByLabelText("Song editor");
    expect(screen.getByTestId("draft-notes").textContent).toContain("No guide in this song.");
    await user.selectOptions(screen.getByLabelText("Role of Click Track"), "drums");
    expect(screen.getByTestId("draft-notes").textContent).toContain("No click or guide in this song: the band hears no click from it.");
  });
});

describe("Import all", () => {
  const SILENT = MUSIC + "/Christmas set/Silent Night";
  const openAll = async () => {
    const { fake, user } = open();
    const r = await fake.backend.api.importSong(SILENT); // Silent Night is already in the library
    await fake.backend.api.saveSong(r.song);
    fake.calls.length = 0;
    await user.click(screen.getByRole("button", { name: "Choose a folder" }));
    const browser = within(await screen.findByRole("region", { name: "Folder browser" }));
    await user.click(await browser.findByRole("button", { name: "Open " + MUSIC }));
    await browser.findByText("New Song");
    return { fake, user, browser };
  };

  it("saves every song that is not in the library, in order, skips the ones that are, lists the one that needs a role", async () => {
    const { fake, user, browser } = await openAll();
    expect(browser.queryAllByText("In library")).toHaveLength(0); // the top level shows folders and the zip, none saved
    await user.click(browser.getByRole("button", { name: "Import all" }));
    const sum = await browser.findByTestId("import-all-summary");
    expect(fake.callsOf("importSong").map((c) => c.args[0])).toEqual([MUSIC + "/Christmas set/Joy to the World", MUSIC + "/New Song", MUSIC + "/old-tracks.zip"]);
    expect(fake.callsOf("saveSong").map((c) => (c.args[0] as { id: string }).id)).toEqual(["joy-to-the-world", "new-song", "old-tracks"]);
    expect(sum.textContent).toContain("Imported 2: Joy to the World, old-tracks.zip");
    expect(sum.textContent).toContain("Already in the library, skipped: 1");
    expect(sum.textContent).toContain("Needs a role, not saved: New Song");
    expect(fake.backend.getSnapshot().catalog.songs.map((s) => s.id)).toEqual(expect.arrayContaining(["joy-to-the-world", "old-tracks"]));
    expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "new-song")).toBe(false);
  });

  it("shows n of m and the song's name while it runs, and Stop ends it after the current song", async () => {
    const { fake, user, browser } = await openAll();
    const release = fake.holdImport();
    await user.click(browser.getByRole("button", { name: "Import all" }));
    expect((await browser.findByTestId("import-all-now")).textContent).toContain("1 of 3: Joy to the World");
    await user.click(browser.getByRole("button", { name: "Stop" }));
    act(() => release());
    const sum = await browser.findByTestId("import-all-summary");
    expect(sum.textContent).toContain("Stopped");
    expect(sum.textContent).toContain("Imported 1: Joy to the World");
    expect(fake.callsOf("importSong")).toHaveLength(1);
  });

  it("stops at the first lost connection and says which songs were not tried", async () => {
    const { fake, user, browser } = await openAll();
    const api = fake.backend.api;
    const save = api.saveSong.bind(api);
    api.saveSong = async (s) => { if (s.id === "joy-to-the-world") throw new ConnectionLostError(); return save(s); };
    await user.click(browser.getByRole("button", { name: "Import all" }));
    const sum = await browser.findByTestId("import-all-summary");
    expect(fake.callsOf("importSong")).toHaveLength(1);
    expect(sum.textContent).toContain("Failed: Joy to the World: not connected");
    expect(sum.textContent).toContain("Connection lost: not tried: New Song, old-tracks.zip");
    expect(sum.textContent).not.toContain("Failed: New Song");
  });

  it("a folder opened one level down marks saved songs In library", async () => {
    const { user, browser } = await openAll();
    await user.click(browser.getByRole("button", { name: "Open Christmas set" }));
    await browser.findByText("Silent Night");
    expect(browser.getAllByText("In library")).toHaveLength(1);
  });
});

describe("Sections as text", () => {
  const openEditor = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: "Edit Gentle Hill" }));
    return within(await screen.findByLabelText("Song editor"));
  };
  const rows = (editor: ReturnType<typeof within>) => editor.getByRole("table", { name: "Sections" }).querySelectorAll("tbody tr");
  const barOf = (editor: ReturnType<typeof within>, which: "Start" | "End", i: number) => Number((editor.getByLabelText(which + " bar " + i) as HTMLInputElement).value);

  it("fills the section rows at once when the song has none", async () => {
    const { user } = open();
    const editor = await openEditor(user);
    while (rows(editor).length > 0) await user.click(editor.getByRole("button", { name: "Remove section 1" }));
    await user.type(editor.getByLabelText("Sections as text"), "Intro 2, Chorus 4");
    await user.click(editor.getByRole("button", { name: "Use these sections" }));
    expect(screen.queryByRole("dialog")).toBeNull(); // nothing to replace
    expect(rows(editor)).toHaveLength(2);
    expect([barOf(editor, "Start", 1), barOf(editor, "Start", 2)]).toEqual([1, 3]);
    expect([barOf(editor, "End", 1), barOf(editor, "End", 2)]).toEqual([3, 7]);
    expect((editor.getByLabelText("Label 2") as HTMLInputElement).value).toBe("Chorus");
    expect((editor.getByLabelText("Kind 2") as HTMLSelectElement).value).toBe("chorus");
  });

  it("asks before it replaces the sections it has; Cancel changes nothing, Replace puts the new ones in", async () => {
    const { user } = open();
    const editor = await openEditor(user);
    const before = (editor.getByLabelText("Label 2") as HTMLInputElement).value;
    await user.type(editor.getByLabelText("Sections as text"), "Intro 1, Verse 2, Chorus 2");
    await user.click(editor.getByRole("button", { name: "Use these sections" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByRole("heading", { name: "Replace the 14 sections?" })).toBeTruthy();
    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(rows(editor)).toHaveLength(14);
    expect((editor.getByLabelText("Label 2") as HTMLInputElement).value).toBe(before);
    await user.click(editor.getByRole("button", { name: "Use these sections" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Replace" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(rows(editor)).toHaveLength(3);
    expect([barOf(editor, "Start", 1), barOf(editor, "Start", 2), barOf(editor, "Start", 3)]).toEqual([1, 2, 4]);
    expect([barOf(editor, "End", 1), barOf(editor, "End", 2), barOf(editor, "End", 3)]).toEqual([2, 4, 6]);
    expect(["Label 1", "Label 2", "Label 3"].map((l) => (editor.getByLabelText(l) as HTMLInputElement).value)).toEqual(["Intro", "Verse", "Chorus"]);
  });

  it("a line it cannot read is refused with a sentence naming it, and nothing changes", async () => {
    const { user } = open();
    const editor = await openEditor(user);
    const before = (editor.getByLabelText("Label 1") as HTMLInputElement).value;
    await user.type(editor.getByLabelText("Sections as text"), "Intro 1, Chorus");
    await user.click(editor.getByRole("button", { name: "Use these sections" }));
    expect((await editor.findByRole("alert")).textContent).toContain('"Chorus"');
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(rows(editor)).toHaveLength(14);
    expect((editor.getByLabelText("Label 1") as HTMLInputElement).value).toBe(before);
  });
});

describe("Tempo: tap tempo and a tempo per section", () => {
  // the sample song cut back to three sections on bars 1, 5 and 13, as the bar count below reads
  const threeBars = (): Song => ({
    schema: 1, id: "gentle-hill", title: "Gentle Hill", artist: "Sample data", key: "G", sample_rate: 48000,
    length_samples: 8400000, first_downbeat_sample: 48000, tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] }],
    stems: [{ id: "drums", file: "Drums.wav", name: "Drums", channels: 2, role: "drums", group: "drums", default_db: 0, pan: 0, house: true }],
    sections: [
      { id: "intro", kind: "intro", label: "Intro", start_sample: 48000, end_sample: 688000 },
      { id: "verse-1", kind: "verse", label: "Verse 1", start_sample: 688000, end_sample: 1968000 },
      { id: "chorus-1", kind: "chorus", label: "Chorus 1", start_sample: 1968000, end_sample: 3248000 },
    ],
    midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
  });
  const openEditor = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: "Edit Gentle Hill" }));
    return within(await screen.findByLabelText("Song editor"));
  };
  // the heading counts the song's bars over the whole tempo map: "Sections (52 bars at 72 bpm)"
  const barCount = (editor: ReturnType<typeof within>) => Number(/\((\d+) bars at/.exec(editor.getByRole("heading", { level: 4, name: /^Sections/ }).textContent ?? "")?.[1]);
  const tempoField = (editor: ReturnType<typeof within>, row: number | "") => editor.getByLabelText(row === "" ? "Tempo" : "Tempo " + row) as HTMLInputElement;

  it("Tap tempo sets the song's tempo from the average of the last taps, and a pause starts again", async () => {
    const { fake, user } = open();
    const editor = await openEditor(user);
    expect(tempoField(editor, 1).value).toBe("72"); // the song's first tempo, on its first section
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      for (let i = 0; i < 5; i++) {
        fireEvent.click(editor.getByRole("button", { name: "Tap tempo" }));
        if (i < 4) act(() => { vi.advanceTimersByTime(500); });
      }
      expect(tempoField(editor, "").value, "five taps half a second apart do not make 120").toBe("120");
      // a pause over 2 s starts again: one press after it sets nothing, and the two after it count on their own
      act(() => { vi.advanceTimersByTime(2500); });
      fireEvent.click(editor.getByRole("button", { name: "Tap tempo" }));
      expect(tempoField(editor, "").value).toBe("120");
      act(() => { vi.advanceTimersByTime(400); });
      fireEvent.click(editor.getByRole("button", { name: "Tap tempo" }));
      expect(tempoField(editor, "").value, "the presses before the pause are still counted").toBe("150");
    } finally {
      vi.useRealTimers();
    }
    await user.click(editor.getByRole("button", { name: "Save song" }));
    expect((fake.callsOf("saveSong")[0]!.args[0] as Song).tempo_map[0]!.bpm).toBe(150);
  });

  it("a section's own tempo adds a tempo_map entry at its start and the bar count follows the whole map", async () => {
    const { fake, user } = open({ songs: [threeBars()] });
    const editor = await openEditor(user);
    expect(barCount(editor)).toBe(52);
    // row 2 is Verse 1, which starts on bar 5: at 60 bpm the bars after it are longer, so the song is fewer bars long
    await user.type(tempoField(editor, 2), "60{Enter}");
    expect(tempoField(editor, 2).value).toBe("60");
    expect(barCount(editor)).toBe(44);
    expect(tempoField(editor, 3).value).toBe(""); // a row with no tempo of its own carries on
    // clearing it removes the entry: the tempo before carries on again
    await user.clear(tempoField(editor, 2));
    await user.tab();
    expect(tempoField(editor, 2).value).toBe("");
    expect(barCount(editor)).toBe(52);
    // and a value is saved with the song
    await user.type(tempoField(editor, 2), "60{Enter}");
    await user.click(editor.getByRole("button", { name: "Save song" }));
    expect((fake.callsOf("saveSong")[0]!.args[0] as Song).tempo_map).toEqual([
      { at_sample: 48000, bpm: 72, ts: [4, 4] },
      { at_sample: 688000, bpm: 60, ts: [4, 4] },
    ]);
  });

  it("a section that fell off the bar grid takes its tempo on its first bar line, and the desk says where", async () => {
    const { fake, user } = open({ songs: [threeBars()] });
    const editor = await openEditor(user);
    const start = editor.getByLabelText("Start bar 1") as HTMLInputElement;
    await user.clear(start);
    await user.type(start, "1.4{Enter}"); // off the bar grid, as a retapped tempo leaves it
    expect(editor.getByText("not on a bar line")).toBeTruthy();
    await user.type(tempoField(editor, 1), "100{Enter}");
    expect(editor.getByTestId("tempo-moved").textContent).toContain('"Intro"'); // the sentence names the section
    expect(editor.getByTestId("tempo-moved").textContent).toContain("bar 2"); // the first bar line after bar 1.4
    await user.click(editor.getByRole("button", { name: "Save song" }));
    expect((fake.callsOf("saveSong")[0]!.args[0] as Song).tempo_map).toEqual([
      { at_sample: 48000, bpm: 72, ts: [4, 4] },
      { at_sample: 208000, bpm: 100, ts: [4, 4] }, // bar 2, a bar line of the tempo before it
    ]);
  });

  it("a section with no bar line inside it is refused, naming it, and nothing changes", async () => {
    const { fake, user } = open();
    const editor = await openEditor(user);
    for (const [field, bar] of [["Start bar 1", "1.4"], ["End bar 1", "1.6"]] as const) {
      const box = editor.getByLabelText(field) as HTMLInputElement;
      await user.clear(box);
      await user.type(box, bar + "{Enter}");
    }
    await user.type(tempoField(editor, 1), "100{Enter}");
    const why = editor.getByRole("alert");
    expect(why.textContent).toContain('"Intro"'); // the sentence names the section
    expect(why.textContent).toContain("not on a bar line");
    expect(tempoField(editor, 1).value).toBe("");
    await user.click(editor.getByRole("button", { name: "Save song" }));
    expect((fake.callsOf("saveSong")[0]!.args[0] as Song).tempo_map).toEqual([{ at_sample: 48000, bpm: 72, ts: [4, 4] }]);
  });
});

describe("Marking a section here", () => {
  // the test song runs at 72 bpm in 4/4 at 48 kHz: one bar is 160 000 samples from the first downbeat
  const atBar = (bar: number) => 48000 + Math.round((bar - 1) * 160000);
  /** a song with no sections at all (the first press on it makes the first two) */
  const bare = (): Song => ({
    schema: 1, id: "bare", title: "Bare", artist: "Sample data", key: null, sample_rate: 48000, length_samples: 8400000,
    first_downbeat_sample: 48000, tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] }],
    stems: [{ id: "drums", file: "Drums.wav", name: "Drums", channels: 2, role: "drums", group: "drums", default_db: 0, pan: 0, house: true }],
    sections: [], midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
  });
  /** the sample song cut back to three sections on bars 1, 5 and 13: the layout these tests reason about */
  const threeBars = (): Song => ({
    ...bare(), id: "gentle-hill", title: "Gentle Hill", key: "G",
    sections: [
      { id: "intro", kind: "intro", label: "Intro", start_sample: atBar(1), end_sample: atBar(5) },
      { id: "verse-1", kind: "verse", label: "Verse 1", start_sample: atBar(5), end_sample: atBar(13) },
      { id: "chorus-1", kind: "chorus", label: "Chorus 1", start_sample: atBar(13), end_sample: atBar(21) },
    ],
  });
  const openEditor = async (song: string, transport: { song_id?: string; position: number; state?: "playing" | "stopped" | "count_in"; waiting?: boolean }) => {
    // three sections, and the other song the transport may be playing
    const fake = createFakeDesk(song === "Bare" ? { songs: [bare()] }
      : { songs: [threeBars(), { ...bare(), id: "paper-boats", title: "Paper Boats" }] });
    render(<App backend={fake.backend} initialPage="library" />);
    const user = userEvent.setup();
    act(() => fake.setTransport({ state: "playing", song_id: song.toLowerCase().replace(/ /g, "-"), ...transport }));
    await user.click(screen.getByRole("button", { name: "Edit " + song }));
    const editor = within(await screen.findByLabelText("Song editor"));
    const rows = () => editor.getByRole("table", { name: "Sections" }).querySelectorAll("tbody tr");
    const bars = (which: "Start" | "End") => Array.from(rows()).map((_, i) => Number((editor.getByLabelText(which + " bar " + (i + 1)) as HTMLInputElement).value));
    const labels = () => Array.from(rows()).map((_, i) => (editor.getByLabelText("Label " + (i + 1)) as HTMLInputElement).value);
    return { fake, user, editor, rows, bars, labels };
  };

  it("a press splits the section the playhead is in on the bar line nearest it", async () => {
    const { fake, user, editor, rows, bars, labels } = await openEditor("Gentle Hill", { position: atBar(7.4) });
    await user.click(editor.getByRole("button", { name: "Mark a section here" }));
    expect(Array.from(rows())).toHaveLength(4); // the verse the playhead is in is now two
    expect(bars("Start")).toEqual([1, 5, 7, 13]);
    expect(bars("End")).toEqual([5, 7, 13, 21]);
    expect(labels()).toEqual(["Intro", "Verse 1", "New section", "Chorus 1"]);
    expect((editor.getByLabelText("Kind 3") as HTMLSelectElement).value).toBe("custom");
    expect(fake.callsOf("saveSong")).toHaveLength(0); // nothing is saved until Save song
    await user.click(editor.getByRole("button", { name: "Save song" }));
    expect(fake.callsOf("saveSong")).toHaveLength(1);
    expect((fake.callsOf("saveSong")[0]!.args[0] as Song).sections.map((s) => s.label)).toEqual(["Intro", "Verse 1", "New section", "Chorus 1"]);
  });

  it.each([
    ["waits for its audio", { waiting: true }],
    ["counts in", { state: "count_in" as const }],
  ])("while a start %s a press marks where the playhead stands, however late it comes", async (_, start) => {
    vi.useFakeTimers({ toFake: ["performance", "requestAnimationFrame", "cancelAnimationFrame"] });
    try {
      const { user, editor, bars } = await openEditor("Gentle Hill", { position: atBar(7.4), ...start });
      act(() => { vi.advanceTimersByTime(10_000); }); // three bars and more at 72 bpm
      await user.click(editor.getByRole("button", { name: "Mark a section here" }));
      expect(bars("Start")).toEqual([1, 5, 7, 13]);
    } finally { vi.useRealTimers(); }
  });

  it("a press marks from the last push, also when that push repeats the one before", async () => {
    vi.useFakeTimers({ toFake: ["performance", "requestAnimationFrame", "cancelAnimationFrame"] });
    try {
      const { fake, user, editor, bars } = await openEditor("Gentle Hill", { position: atBar(7.4) });
      act(() => { vi.advanceTimersByTime(10_000); });
      act(() => fake.setTransport({ position: atBar(7.4) }));
      await user.click(editor.getByRole("button", { name: "Mark a section here" }));
      expect(bars("Start")).toEqual([1, 5, 7, 13]);
    } finally { vi.useRealTimers(); }
  });

  it("the first press on a song with no sections makes two rows: Section 1, then New section", async () => {
    const { user, editor, rows, bars, labels } = await openEditor("Bare", { position: atBar(7.4) });
    await user.click(editor.getByRole("button", { name: "Mark a section here" }));
    expect(Array.from(rows())).toHaveLength(2);
    expect(bars("Start")).toEqual([1, 7]);
    expect(bars("End")[0]).toBe(7);
    expect(bars("End")[1]).toBeGreaterThan(50); // the second row runs to the end of the song
    expect(labels()).toEqual(["Section 1", "New section"]);
  });

  it("a press on a bar that already starts a section changes nothing and says so", async () => {
    // a tap a beat early, still in the verse, lands on the bar the chorus starts on
    const { user, editor, rows, bars } = await openEditor("Gentle Hill", { position: atBar(12.6) });
    await user.click(editor.getByRole("button", { name: "Mark a section here" }));
    expect(Array.from(rows())).toHaveLength(3);
    expect(bars("Start")).toEqual([1, 5, 13]);
    const said = editor.getByRole("status").textContent ?? "";
    expect(said).toContain("bar 13");
    expect(said).toContain("Chorus 1");
  });

  it("a press a little after a section starts changes nothing and says so: the nearest bar is that start", async () => {
    // a tap on the downbeat of a new part, a little late: the nearest bar line is the one that already starts the chorus
    const { user, editor, rows, bars } = await openEditor("Gentle Hill", { position: atBar(13.2) });
    await user.click(editor.getByRole("button", { name: "Mark a section here" }));
    expect(Array.from(rows())).toHaveLength(3);
    expect(bars("Start")).toEqual([1, 5, 13]);
    const said = editor.getByRole("status").textContent ?? "";
    expect(said).toContain("already starts");
    expect(said).toContain("Chorus 1");
  });

  it("the button is disabled while the song is not playing, and its title says why", async () => {
    const stopped = await openEditor("Gentle Hill", { position: atBar(7), state: "stopped" });
    const off = stopped.editor.getByRole("button", { name: "Mark a section here" }) as HTMLButtonElement;
    expect(off.disabled).toBe(true);
    expect(off.title).toContain("not playing");
    cleanup();

    const other = await openEditor("Gentle Hill", { position: atBar(7), song_id: "paper-boats" });
    const away = other.editor.getByRole("button", { name: "Mark a section here" }) as HTMLButtonElement;
    expect(away.disabled).toBe(true);
    expect(away.title).toContain("Paper Boats");
  });
});
