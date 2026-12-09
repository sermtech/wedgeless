// @vitest-environment jsdom
// The one-screen player (PLAN-PLAYER section 6): the queue strip in words, the sections that queue a jump and the
// repeat control, the tracks' Ears only and solo, the setlist pane with its Plan switch, and the desk keys (D11).
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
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
const queueStrip = () => within(screen.getByRole("group", { name: "Queue" }));
const transport = () => within(screen.getByRole("region", { name: "Transport" }));
const ears = () => within(screen.getByRole("region", { name: "Ears and house" }));
const live = () => within(screen.getByRole("region", { name: "Setlist now" }));
const lists = () => within(screen.getByRole("region", { name: "Setlists" }));

describe("The queue strip", () => {
  it("says Nothing queued on an empty queue", () => {
    open();
    expect(queueStrip().getByText("Nothing queued")).toBeTruthy();
  });

  it("says every queued action in words with who pressed it, and Cancel drops it", async () => {
    const fake = open();
    fake.setTransport({
      state: "playing", section_id: "verse-1", queue: [
        { id: 4, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 },
        { id: 5, type: "stop", by: "Engineer", bars_left: 3, at_sample: 2 },
      ],
    });
    await waitFor(() => expect(queueStrip().getByText("Jump to Chorus 1 at the next bar - Ana")).toBeTruthy());
    expect(queueStrip().getByText("Stop in 3 bars - Engineer")).toBeTruthy();
    const user = userEvent.setup();
    await user.click(queueStrip().getAllByRole("button", { name: "Cancel" })[1]!);
    await waitFor(() => expect(fake.callsOf("cancelQueued").map((c) => c.args)).toEqual([[5]]));
    expect(fake.callsOf("cancelQueued")).toHaveLength(1);
  });

  it("says in this bar, in 2 bars, and nothing about the bar when it is not known", async () => {
    const fake = open();
    fake.setTransport({
      state: "playing", queue: [
        { id: 1, type: "jump", by: "Ben", bars_left: 0, section_id: "chorus-1", at_sample: 1 },
        { id: 2, type: "stop", by: "Ana", bars_left: 2, at_sample: 2 },
        { id: 3, type: "next_item", by: "Ana", bars_left: null, index: 1, item_id: "i2", song_id: "paper-boats" },
      ],
    });
    await waitFor(() => expect(queueStrip().getByText("Jump to Chorus 1 in this bar - Ben")).toBeTruthy());
    expect(queueStrip().getByText("Stop in 2 bars - Ana")).toBeTruthy();
    expect(queueStrip().getByText("Next: Paper Boats when this song ends - Ana")).toBeTruthy();
  });

  it("offers Bring tracks back on a fade out and sends unfade, with no Cancel", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", queue: [{ id: 6, type: "fade_out", by: "Engineer", bars_left: null, ms_left: 2000 }] });
    const user = userEvent.setup();
    await waitFor(() => expect(queueStrip().getByText("Fading out the tracks - Engineer")).toBeTruthy());
    expect(queueStrip().queryByRole("button", { name: "Cancel" })).toBeNull();
    await user.click(queueStrip().getByRole("button", { name: "Bring tracks back" }));
    await waitFor(() => expect(fake.callsOf("unfade")).toHaveLength(1));
    await waitFor(() => expect(queueStrip().getByText("Nothing queued")).toBeTruthy());
  });
});

describe("The sections pane", () => {
  it("queues a jump to the pressed section, with the landing that was chosen, and keeps the landing", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "intro" });
    const user = userEvent.setup();
    await user.selectOptions(transport().getByLabelText("Jump at"), "section_end");
    await user.click(transport().getByRole("button", { name: "Jump to Chorus 1" }));
    await waitFor(() => expect(fake.callsOf("jump").map((c) => c.args)).toEqual([["chorus-1", "section_end"]]));
    // a second press on the queued section sends nothing; the button says NEXT
    await user.click(transport().getByRole("button", { name: "Jump to Chorus 1" }));
    expect(fake.callsOf("jump")).toHaveLength(1);
    expect(transport().getByRole("button", { name: "Jump to Chorus 1" }).closest("li")!.textContent).toContain("NEXT");
    // the landing is remembered for the next visit
    cleanup();
    const again = createFakeDesk();
    render(<App backend={again.backend} initialPage="playback" />);
    expect((transport().getByLabelText("Jump at") as HTMLSelectElement).value).toBe("section_end");
  });

  it("fills the section that plays and moves focus off a pressed transport button", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "chorus-1" });
    const user = userEvent.setup();
    const now = transport().getByRole("button", { name: "Jump to Chorus 1" });
    await waitFor(() => expect(now.getAttribute("aria-current")).toBe("true"));
    expect(transport().getByRole("button", { name: "Jump to Intro" }).getAttribute("aria-current")).toBeNull();
    await user.click(now);
    expect(document.activeElement).not.toBe(now); // Space cannot press it again
  });

  it("has one repeat control that sends off, once and keep, and names the repeat that runs", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "verse-1" });
    const user = userEvent.setup();
    const group = transport().getByRole("group", { name: "At the end of this section" });
    await user.click(within(group).getByRole("radio", { name: "Again once" }));
    await waitFor(() => expect(fake.callsOf("repeat").map((c) => c.args)).toEqual([["once"]]));
    await user.click(within(group).getByRole("radio", { name: "Keep repeating" }));
    await waitFor(() => expect(fake.callsOf("repeat").map((c) => c.args)).toEqual([["once"], ["keep"]]));
    await waitFor(() => expect(transport().getByText("Repeating Verse 1 - pass 1")).toBeTruthy());
    await user.click(within(group).getByRole("radio", { name: "Go on" }));
    await waitFor(() => expect(fake.callsOf("repeat").map((c) => c.args)).toEqual([["once"], ["keep"], ["off"]]));
  });

  it("keeps the repeat explanation for a stopped song off the screen, on the control's own description", async () => {
    open();
    const group = transport().getByRole("group", { name: "At the end of this section" });
    expect(transport().queryByText("A repeat starts when a song plays.")).toBeNull();
    expect(group.getAttribute("title")).toContain("A repeat starts when a song plays");
    expect(group.getAttribute("aria-description")).toContain("A repeat starts when a song plays");
  });

  it("shows the state, the song, an empty key hidden and the bars and beat", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "verse-1", bar: 7, beat: 2 });
    await waitFor(() => expect(screen.getByTestId("transport-state").textContent).toBe("Playing - Gentle Hill"));
    const pane = screen.getByRole("region", { name: "Transport" });
    expect(pane.textContent).toContain("Now: Verse 1, bar 7, beat 2");
    expect(pane.textContent).toContain("Key G");
    expect(pane.textContent).toContain("72 bpm");
    // a start that waits for its audio plays nothing yet (CORE-API 11, 2026-11-30)
    fake.setTransport({ waiting: true });
    await waitFor(() => expect(screen.getByTestId("transport-state").textContent).toBe("Loading - Gentle Hill"));
    expect(pane.textContent).toContain("Now: Verse 1, bar 7, beat 2");
  });

  it("no sections: one row that opens the Library, a repeat that says why it is off, and no guessed tempo", async () => {
    const BARE: Song[] = [{
      schema: 1, id: "quiet-harbor", title: "Quiet Harbor", artist: "Sample data", key: null, sample_rate: 48000,
      length_samples: 12_096_000, first_downbeat_sample: 48000, tempo_map: [{ at_sample: 48000, bpm: 120, ts: [4, 4] }],
      stems: [{ id: "drums", file: "Drums.wav", name: "Drums", channels: 2, role: "drums", group: "drums", default_db: 0, pan: 0, house: true }],
      sections: [], midi: { program: null }, source: { kind: "import", from: "sample data", imported_at: "2026-11-26" },
    }];
    const fake = createFakeDesk({
      songs: BARE,
      setlists: [{
        schema: 1, id: "sunday", name: "Sunday Set A",
        items: [{ id: "i1", song_id: "quiet-harbor", count_in_bars: 1, start_section: null, transition: "stop", notes: "" }],
      }],
    });
    render(<App backend={fake.backend} initialPage="playback" />);
    fake.setTransport({ song_id: "quiet-harbor" });
    expect(await transport().findByText("No sections yet")).toBeTruthy();
    expect((transport().getByRole("radio", { name: "Keep repeating" }) as HTMLInputElement).disabled).toBe(true);
    expect(transport().getByText(/repeat needs sections/i)).toBeTruthy();
    expect(screen.getByRole("region", { name: "Transport" }).textContent).not.toContain("120 bpm");
    const user = userEvent.setup();
    await user.click(transport().getByRole("button", { name: "Mark sections" }));
    expect(await screen.findByRole("heading", { level: 2, name: "Music on this PC" })).toBeTruthy();
  });

  it("keeps the stage lock at the bottom of the pane, in two words", async () => {
    open();
    const lock = transport().getByRole("button", { name: /^Stage lock/ }) as HTMLButtonElement;
    expect(lock.disabled).toBe(false);
    expect(lock.textContent).toBe("Stage lock"); // the whole sentence stays its name and its title
    expect(lock.getAttribute("title")).toContain("stop phones and pedals from running playback");
  });
});

describe("The tracks pane", () => {
  it("sends set_group_mute for Ears only and keeps the house level", async () => {
    const fake = open();
    await fake.backend.api.setGroupLevel("drums", -12);
    fake.calls.length = 0;
    const user = userEvent.setup();
    const sw = ears().getByRole("button", { name: "Drums ears only" });
    await user.click(sw);
    await waitFor(() => expect(fake.callsOf("setGroupMute").map((c) => c.args)).toEqual([["drums", true]]));
    expect(fake.callsOf("setGroupLevel")).toHaveLength(0);
    await waitFor(() => expect(sw.getAttribute("aria-pressed")).toBe("true"));
    expect((ears().getByLabelText("Drums house level") as HTMLInputElement).disabled).toBe(false);
    expect(ears().getByLabelText("Drums house level").closest(".trow")!.textContent).toContain("-12 dB");
    await user.click(sw);
    await waitFor(() => expect(fake.callsOf("setGroupMute").map((c) => c.args)).toEqual([["drums", true], ["drums", false]]));
    await waitFor(() => expect(sw.getAttribute("aria-pressed")).toBe("false"));
  });

  it("has no click or guide level slider, and solos a group on the PC headphones", async () => {
    const fake = open();
    expect(ears().queryByLabelText("Click level in every ear")).toBeNull();
    const user = userEvent.setup();
    await user.click(ears().getByRole("button", { name: "Solo Drums" }));
    await waitFor(() => expect(fake.callsOf("setSolo").map((c) => c.args)).toEqual([["grp:drums", null, true]]));
    expect(screen.getByTestId("listening").textContent).toContain("Listening: Drums");
  });
});

describe("The setlist pane", () => {
  it("gives every row its key, tempo and transition in words, and makes a pressed title next by the row's own id", async () => {
    const fake = open();
    await waitFor(() => expect(live().getByText("Key G - 72 bpm")).toBeTruthy());
    expect(live().getByText("Key G - 72 bpm").closest("li")!.textContent).toContain("Waits");
    expect(live().getByText("Key A - 76 bpm").closest("li")!.textContent).toContain("Plays on");
    expect(live().getAllByText(/^Key /).length).toBeGreaterThan(0);
    expect(screen.getByRole("region", { name: "Setlist now" }).textContent).not.toContain("120 bpm");
    const user = userEvent.setup();
    await user.click(live().getByRole("button", { name: "Morning Light" }));
    // by id, never by place: a setlist saved from another screen may have moved the rows under this one
    const id = fake.backend.getSnapshot().state.setlist.items[2]!.id;
    expect(id).toBeTruthy();
    await waitFor(() => expect(fake.callsOf("selectSetlistItemById").map((c) => c.args)).toEqual([["sunday", id]]));
  });

  it("Plan switches to the setlists and their editor, and Back to live returns with the editor still open", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(live().getByRole("button", { name: "Plan" }));
    await user.click(await lists().findByRole("button", { name: "Sunday Set A" }));
    await lists().findByRole("button", { name: "Save setlist" });
    await user.click(lists().getByRole("button", { name: "Back to live" }));
    expect(screen.getByRole("region", { name: "Setlist now" })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Plan" }));
    expect(lists().getByRole("button", { name: "Save setlist" })).toBeTruthy();
    expect(fake.callsOf("selectSetlistItem")).toHaveLength(0);
  });
});

describe("The desk keys", () => {
  it("1-9 jump to the first nine sections, R repeats, N goes to the next song", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "intro" });
    const user = userEvent.setup();
    await user.keyboard("3");
    await waitFor(() => expect(fake.callsOf("jump").map((c) => c.args)).toEqual([["pre-chorus-1", "bar"]]));
    await user.keyboard("r");
    await waitFor(() => expect(fake.callsOf("repeat").map((c) => c.args)).toEqual([["keep"]]));
    await user.keyboard("r");
    await waitFor(() => expect(fake.callsOf("repeat").map((c) => c.args)).toEqual([["keep"], ["off"]]));
    await user.keyboard("n");
    await waitFor(() => expect(fake.callsOf("nextItem")).toHaveLength(1));
    // nothing on the keyboard stops the song
    await user.keyboard(" ");
    await user.keyboard("{Escape}");
    expect(fake.callsOf("stop")).toHaveLength(0);
  });

  it("does nothing while a field has focus, and nothing while a menu is open", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "intro" });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Plan" }));
    await user.click(await lists().findByRole("button", { name: "Sunday Set A" }));
    const name = lists().getByLabelText("Name");
    await user.click(name);
    await user.type(name, " 3rn");
    expect(fake.callsOf("jump")).toHaveLength(0);
    expect(fake.callsOf("repeat")).toHaveLength(0);
    expect(fake.callsOf("nextItem")).toHaveLength(0);
    // a menu has focus of its own: Esc closes it, and no key presses anything
    await user.click(screen.getByRole("button", { name: "Other stops" }));
    await screen.findByRole("menu", { name: "Stop choices" });
    await user.keyboard("3");
    expect(fake.callsOf("jump")).toHaveLength(0);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("menu", { name: "Stop choices" })).toBeNull());
  });
});

describe("The stop choices", () => {
  it("open a menu in the strip that stops where it says, and Esc closes it without fading the ears", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", section_id: "verse-1" });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Other stops" }));
    const menu = await screen.findByRole("menu", { name: "Stop choices" });
    expect(within(menu).getAllByRole("menuitem").map((b) => b.textContent)).toEqual(["Stop at section end", "Stop now"]);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("menu", { name: "Stop choices" })).toBeNull());
    expect(fake.callsOf("fadeAllEars")).toHaveLength(0);
    expect(fake.callsOf("stop")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Other stops" }));
    await user.click(within(await screen.findByRole("menu", { name: "Stop choices" })).getByRole("menuitem", { name: "Stop now" }));
    await waitFor(() => expect(fake.callsOf("stop").map((c) => c.args)).toEqual([["now"]]));
    await waitFor(() => expect(screen.queryByRole("menu", { name: "Stop choices" })).toBeNull());
  });
});
