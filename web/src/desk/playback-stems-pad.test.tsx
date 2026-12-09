// @vitest-environment jsdom
// Live stems and the pad (CORE-API 11, 2026-11-30 player phase 4; PLAN-PLAYER section 6): the Groups / Stems switch and
// its memory, one row per stem with its level, meter, Mute and Solo, "Keep for this song" and "Undo all", a stem the
// engine says out_of_range shows "fixed", and the pad row at the end of the pane.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { Song } from "../core/protocol";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="playback" />);
  return fake;
};
const ears = () => within(screen.getByRole("region", { name: "Ears and house" }));
const stemsView = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(ears().getByRole("button", { name: "Stems" }));
  return ears().findByRole("group", { name: "Keys 1" });
};

/** one song whose stems are all "Other": 66 of them, past the 64 a stem level can be set on */
const manyStems = (n: number): Song => ({
  schema: 1, id: "many", title: "Many stems", artist: "Sample data", key: "G", sample_rate: 48000,
  length_samples: 48000 * 100, first_downbeat_sample: 48000,
  tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] }],
  stems: Array.from({ length: n }, (_, i) => ({
    id: "s" + (i + 1), file: "Stem " + (i + 1) + ".wav", name: "Stem " + (i + 1), channels: 1 as const,
    role: "other" as const, group: "other", default_db: 0, pan: 0, house: true,
  })),
  sections: [], midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
});

describe("The tracks pane's Groups / Stems switch", () => {
  it("Stems shows one row per stem, and the choice is remembered", async () => {
    const fake = open();
    const user = userEvent.setup();
    expect(ears().getByRole("button", { name: "Groups" }).getAttribute("aria-pressed")).toBe("true");
    await stemsView(user);
    expect(ears().getByRole("button", { name: "Stems" }).getAttribute("aria-pressed")).toBe("true");
    expect(ears().queryByRole("group", { name: "Keys 1" })).toBeTruthy();
    // click and guide keep their rows on top in both views
    expect(ears().getByRole("group", { name: "Click for everyone" })).toBeTruthy();
    cleanup();
    render(<App backend={fake.backend} initialPage="playback" />);
    await waitFor(() => expect(ears().getByRole("button", { name: "Stems" }).getAttribute("aria-pressed")).toBe("true"));
    expect(await ears().findByRole("group", { name: "Keys 1" })).toBeTruthy();
  });
});

describe("Thin strips on Playback", () => {
  it("half-width strips say M and S, still mute and solo, and the choice is remembered", async () => {
    const fake = open();
    const user = userEvent.setup();
    let row = within(await stemsView(user));
    expect(row.getByRole("button", { name: "Mute Keys 1" }).textContent).toBe("Mute");
    await user.click(ears().getByRole("button", { name: "Thin strips" }));
    row = within(ears().getByRole("group", { name: "Keys 1" }));
    expect(row.getByRole("button", { name: "Mute Keys 1" }).textContent).toBe("M");
    expect(row.getByRole("button", { name: "Solo Keys 1" }).textContent).toBe("S");
    await user.click(row.getByRole("button", { name: "Mute Keys 1" }));
    expect(fake.callsOf("setStem")[0]!.args.slice(1)).toEqual([expect.any(String), { mute: true }]);
    cleanup();
    render(<App backend={fake.backend} initialPage="playback" />);
    expect((await ears().findByRole("button", { name: "Thin strips" })).getAttribute("aria-pressed")).toBe("true");
    await user.click(ears().getByRole("button", { name: "Groups" }));
    expect(ears().getByRole("button", { name: "Drums ears only" }).textContent).toBe("E");
  });
});

describe("A stem's row", () => {
  it("sets its level, mutes it, solos it on the listen bus, and a dot says it differs from the song", async () => {
    const fake = open();
    const user = userEvent.setup();
    const row = await stemsView(user);
    fireEvent.change(within(row).getByRole("slider", { name: "Keys 1 level" }), { target: { value: "-6" } });
    await waitFor(() => expect(fake.callsOf("setStem").map((c) => c.args)).toEqual([["gentle-hill", "keys-1", { db: -6 }]]));
    await waitFor(() => expect(within(row).getByRole("img", { name: "Changed for now" })).toBeTruthy());
    expect(row.textContent).toContain("-6.0 dB");
    await user.click(within(row).getByRole("button", { name: "Mute Keys 1" }));
    await waitFor(() => expect(fake.callsOf("setStem").map((c) => c.args).at(-1)).toEqual(["gentle-hill", "keys-1", { mute: true }]));
    await waitFor(() => expect(within(row).getByRole("button", { name: "Mute Keys 1" }).getAttribute("aria-pressed")).toBe("true"));
    await user.click(within(row).getByRole("button", { name: "Solo Keys 1" }));
    await waitFor(() => expect(fake.callsOf("setSolo").map((c) => c.args)).toEqual([["stem:keys-1", null, true]]));
  });

  it("Keep for this song saves the levels, Undo all drops them, and the footer goes with them", async () => {
    const fake = open();
    const user = userEvent.setup();
    const row = await stemsView(user);
    fireEvent.change(within(row).getByRole("slider", { name: "Keys 1 level" }), { target: { value: "-6" } });
    const foot = await ears().findByText("Changed for now");
    const bar = foot.closest(".changed")!;
    await user.click(within(bar as HTMLElement).getByRole("button", { name: "Keep for this song" }));
    await waitFor(() => expect(fake.callsOf("keepStems").map((c) => c.args)).toEqual([["gentle-hill"]]));
    // the song keeps -6 dB now, so nothing differs any more
    await waitFor(() => expect(ears().queryByText("Changed for now")).toBeNull());
    fireEvent.change(within(row).getByRole("slider", { name: "Keys 1 level" }), { target: { value: "0" } });
    await ears().findByText("Changed for now");
    await user.click(within(ears().getByText("Changed for now").closest(".changed") as HTMLElement).getByRole("button", { name: "Undo all" }));
    await waitFor(() => expect(fake.callsOf("resetStems").map((c) => c.args)).toEqual([["gentle-hill"]]));
    await waitFor(() => expect(ears().queryByText("Changed for now")).toBeNull());
  });

  it("a stem saved as off (default_db null) draws as off, and a nudge up starts from the bottom", async () => {
    const song = manyStems(1);
    const fake = open({
      songs: [{ ...song, stems: [{ ...song.stems[0]!, default_db: null }] }],
      setlists: [{ schema: 1, id: "sunday", name: "Sunday Set A", items: [{ id: "i1", song_id: "many", count_in_bars: 0, start_section: null, transition: "stop", notes: "" }] }],
    });
    fake.setTransport({ song_id: "many", index: 0 });
    const user = userEvent.setup();
    await user.click(ears().getByRole("button", { name: "Stems" }));
    const row = await ears().findByRole("group", { name: "Stem 1" });
    const level = within(row).getByRole("slider", { name: "Stem 1 level" }) as HTMLInputElement;
    expect(level.value).toBe("-40"); // the bottom of the fader
    expect(level.getAttribute("aria-valuetext")).toBe("off");
    expect(row.textContent).toContain("off");
    const track = level.closest(".hs")!;
    fireEvent.pointerDown(track, { clientY: 100, button: 0, pointerId: 1 });
    fireEvent.pointerMove(track, { clientY: 96, pointerId: 1 }); // 1 dB of its travel up
    await waitFor(() => expect(fake.callsOf("setStem").map((c) => c.args)).toEqual([["many", "s1", { db: -39 }]]));
    fireEvent.pointerUp(track, { pointerId: 1 });
  });

  it("a stem the engine refuses as out_of_range says fixed and cannot be moved", async () => {
    const fake = open({
      songs: [manyStems(66)],
      setlists: [{ schema: 1, id: "sunday", name: "Sunday Set A", items: [{ id: "i1", song_id: "many", count_in_bars: 0, start_section: null, transition: "stop", notes: "" }] }],
    });
    fake.setTransport({ song_id: "many", index: 0 });
    const user = userEvent.setup();
    await user.click(ears().getByRole("button", { name: "Stems" }));
    const row = await ears().findByRole("group", { name: "Stem 66" });
    fireEvent.change(within(row).getByRole("slider", { name: "Stem 66 level" }), { target: { value: "-6" } });
    await waitFor(() => expect(within(row).getByText("fixed")).toBeTruthy());
    expect(within(row).queryByRole("slider")).toBeNull();
    expect(fake.callsOf("setStem")).toHaveLength(1);
  });
});

// the pad is a panel of its own, under the setlist
const padRow = () => within(screen.getByRole("group", { name: "Pad" }));
/** the pad's settings dialog opens from the words on its row */
const openPad = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(padRow().getByRole("button", { name: /^(ambient|strings|No pad sounds|No sound)/ }));
  return await screen.findByRole("dialog", { name: "Pad details" });
};

describe("The pad", () => {
  it("says its sound and the key that sounds now on its one row", () => {
    open();
    expect(padRow().getByRole("button", { name: "ambient - in G" })).toBeTruthy();
  });

  it("turns on and off on its row, and sound, key and level sit in its dialog", async () => {
    const fake = open();
    const user = userEvent.setup();
    const on = padRow().getByRole("button", { name: "Pad on or off" });
    await user.click(on);
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args)).toEqual([[{ on: true }]]));
    await waitFor(() => expect(on.textContent).toBe("On"));
    expect(ears().queryByLabelText("Pad sound")).toBeNull(); // nothing but the row until it is asked for
    const pad = await openPad(user);
    await user.selectOptions(within(pad).getByLabelText("Pad sound"), "strings");
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args).at(-1)).toEqual([{ padId: "strings" }]));
    await user.selectOptions(within(pad).getByLabelText("Pad key"), "D");
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args).at(-1)).toEqual([{ key: "D" }]));
    expect(pad.textContent).toContain("Sounds in D"); // the key that sounds now
    await user.selectOptions(within(pad).getByLabelText("Pad key"), "follow");
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args).at(-1)).toEqual([{ key: "follow" }]));
    expect((within(pad).getByLabelText("Pad key") as HTMLSelectElement).selectedOptions[0]!.textContent).toBe("Follows the song");
    fireEvent.change(within(pad).getByRole("slider", { name: "Pad level" }), { target: { value: "-18" } });
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args).at(-1)).toEqual([{ db: -18 }]));
  });

  it("Esc closes its dialog and never fades the ears", async () => {
    const fake = open();
    const user = userEvent.setup();
    await openPad(user);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Pad details" })).toBeNull());
    expect(fake.callsOf("fadeAllEars")).toHaveLength(0);
  });

  it("says in words, in its dialog, why the pad has no sound", async () => {
    const fake = open();
    fake.setPadState({ problem: "No key of this pad sound is called G." });
    const user = userEvent.setup();
    const pad = await openPad(user);
    expect(within(pad).getByText("No key of this pad sound is called G.")).toBeTruthy();
  });

  it("says where pad sounds go when there are none", async () => {
    open({ pads: [] });
    const user = userEvent.setup();
    expect(padRow().getByRole("button", { name: "No pad sounds" })).toBeTruthy();
    const pad = await openPad(user);
    expect(within(pad).getByText("No pad sounds. Put a folder of WAV keys in C:/Wedgeless/library/pads (scripts/make-pads.py makes one on this PC for your own use).")).toBeTruthy();
    expect(within(pad).queryByLabelText("Pad sound")).toBeNull();
  });

  it("keeps its crossfade length in its dialog", async () => {
    const fake = open();
    const user = userEvent.setup();
    const pad = await openPad(user);
    const fade = within(pad).getByLabelText("Pad fade");
    fireEvent.change(fade, { target: { value: "8" } });
    fireEvent.keyDown(fade, { key: "Enter" });
    await waitFor(() => expect(fake.callsOf("setPad").map((c) => c.args)).toEqual([[{ fadeMs: 8000 }]]));
  });
});
