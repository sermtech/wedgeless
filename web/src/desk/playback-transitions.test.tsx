// @vitest-environment jsdom
// Transitions (CORE-API 11, 2026-11-30 player phase 3; PLAN-PLAYER section 6): the plan editor's five transitions with
// their length and where an item ends, the live rows' words, "Go to <title> now" on the Next row, and what the queue
// strip says while a crossfade runs.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="playback" />);
  return fake;
};
const queueStrip = () => within(screen.getByRole("group", { name: "Queue" }));
const live = () => within(screen.getByRole("region", { name: "Setlist now" }));
const lists = () => within(screen.getByRole("region", { name: "Setlists" }));

describe("The plan editor's transitions", () => {
  it("offers the five transitions in words and writes a crossfade with its length and its end section", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(live().getByRole("button", { name: "Plan" }));
    await user.click(await lists().findByRole("button", { name: "Sunday Set A" }));
    const select = await lists().findByLabelText("Transition 1");
    expect(within(select).getAllByRole("option").map((o) => o.textContent)).toEqual([
      "Then wait for Play", "Then play the next song", "Crossfade into the next song", "Overlap with the next song", "Then keep the click going",
    ]);
    // a wait has no length and no end: those fields appear with a crossfade
    expect(lists().queryByLabelText("Transition length 1")).toBeNull();
    await user.selectOptions(select, "crossfade");
    const length = await lists().findByLabelText("Transition length 1");
    expect(length.getAttribute("min")).toBe("0.5");
    expect(length.getAttribute("max")).toBe("15");
    expect(length.getAttribute("step")).toBe("0.5");
    expect((length as HTMLInputElement).value).toBe("5"); // the default 5000 ms
    fireEvent.change(length, { target: { value: "8" } });
    fireEvent.keyDown(length, { key: "Enter" });
    await user.selectOptions(lists().getByLabelText("Ends after 1"), "chorus-1");
    await user.click(lists().getByRole("button", { name: "Save setlist" }));
    await waitFor(() => expect(fake.callsOf("saveSetlist")).toHaveLength(1));
    const saved = fake.callsOf("saveSetlist")[0]!.args[0] as { schema: number; items: Record<string, unknown>[] };
    expect(saved.schema).toBe(2); // a new value makes it a schema 2 list
    expect(saved.items[0]).toMatchObject({ transition: "crossfade", transition_ms: 8000, end_section: "chorus-1" });
  });
});

describe("The live rows' transitions", () => {
  it("says Waits, Plays on, Crossfades 5 s, Overlaps 8 s and Click goes on", async () => {
    open({
      setlists: [{
        schema: 2, id: "sunday", name: "Sunday Set A",
        items: [
          { id: "i1", song_id: "gentle-hill", count_in_bars: 1, start_section: null, transition: "stop", notes: "" },
          { id: "i2", song_id: "paper-boats", count_in_bars: 1, start_section: null, transition: "crossfade", transition_ms: 5000, notes: "" },
          { id: "i3", song_id: "morning-light", count_in_bars: 0, start_section: null, transition: "overlap", transition_ms: 8000, notes: "" },
          { id: "i4", song_id: "steady-river", count_in_bars: 0, start_section: null, transition: "click_on", notes: "" },
          { id: "i5", song_id: "all-my-days", count_in_bars: 0, start_section: null, transition: "auto_next", notes: "" },
        ],
      }],
    });
    const row = (title: string) => live().getByRole("button", { name: title }).closest("li")!;
    await waitFor(() => expect(row("Paper Boats").textContent).toContain("Crossfades 5 s"));
    expect(row("Gentle Hill").textContent).toContain("Waits");
    expect(row("Morning Light").textContent).toContain("Overlaps 8 s");
    expect(row("Steady River").textContent).toContain("Click goes on");
    expect(row("All My Days").textContent).toContain("Plays on");
  });

  it("Go to <title> now is on the Next row while playing, gone while stopped, and off while a transition runs", async () => {
    const fake = open();
    const user = userEvent.setup();
    expect(live().queryByRole("button", { name: /^Go to .* now$/ })).toBeNull(); // stopped: nothing to go to yet
    fake.setTransport({ state: "playing", index: 0, section_id: "intro" });
    const go = await live().findByRole("button", { name: "Go to Paper Boats now" });
    expect(go.closest("li")!.textContent).toContain("Next");
    await user.click(go);
    await waitFor(() => expect(fake.callsOf("goNext")).toHaveLength(1));
    fake.setTransport({ transition: { kind: "crossfade", from_song_id: "gentle-hill", ms_left: 4000 } });
    await waitFor(() => expect((live().getByRole("button", { name: "Go to Paper Boats now" }) as HTMLButtonElement).disabled).toBe(true));
    fake.setTransport({ transition: null, state: "stopped" });
    await waitFor(() => expect(live().queryByRole("button", { name: /^Go to .* now$/ })).toBeNull());
  });
});

describe("The queue strip in a transition", () => {
  it("counts the crossfade down in words", async () => {
    const fake = open();
    fake.setTransport({ state: "playing", index: 1, song_id: "paper-boats", transition: { kind: "crossfade", from_song_id: "gentle-hill", ms_left: 4000 } });
    await waitFor(() => expect(queueStrip().getByText("Crossfading to Paper Boats - 4 s")).toBeTruthy());
    fake.setTransport({ transition: { kind: "crossfade", from_song_id: "gentle-hill", ms_left: 900 } });
    await waitFor(() => expect(queueStrip().getByText("Crossfading to Paper Boats - 1 s")).toBeTruthy());
  });

  it("names a go_next entry in words and Cancel drops it", async () => {
    const fake = open();
    fake.setTransport({
      state: "playing",
      queue: [{ id: 9, type: "go_next", by: "Ana", bars_left: 1, item_id: "i2", song_id: "paper-boats" }],
    });
    const user = userEvent.setup();
    await waitFor(() => expect(queueStrip().getByText("Crossfade to Paper Boats at the next bar - Ana")).toBeTruthy());
    await user.click(queueStrip().getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(fake.callsOf("cancelQueued").map((c) => c.args)).toEqual([[9]]));
  });
});
