// @vitest-environment jsdom
// MIDI pedals in words (CORE-API 11, 2026-11-30 player phase 2): the message, what it does and a Learn button per row
// that waits for the pedal (midi.input), ends on Cancel, after 30 s and when the page goes, and never loses a mapping
// whose action has no words.
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { MidiMap } from "../core/protocol";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); vi.useRealTimers(); });

const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="routing" />);
  return fake;
};
const table = () => within(screen.getByRole("table", { name: "MIDI input map" }));
const rows = () => table().getAllByRole("row").slice(1);

describe("The MIDI pedals table", () => {
  it("says the message in words and the action in words, with a Learn button on each row", async () => {
    open();
    const row = rows()[0]!;
    expect(within(row).getByText("Note 60 on channel 16")).toBeTruthy();
    const does = within(row).getByLabelText("MIDI does 1");
    expect((does as HTMLSelectElement).selectedOptions[0]!.textContent).toBe("Play or stop at the bar");
    expect(within(row).getByRole("button", { name: "Learn" })).toBeTruthy();
    // a row with words keeps its raw fields out of the way
    expect(within(row).queryByText("Show details")).toBeNull();
  });

  it("Learn waits for the pedal and fills the message from the push", async () => {
    const fake = open();
    const user = userEvent.setup();
    const row = rows()[0]!;
    await user.click(within(row).getByRole("button", { name: "Learn" }));
    await waitFor(() => expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true]]));
    expect(within(row).getByText("Press the pedal...")).toBeTruthy();
    act(() => fake.emitMidiInput({ type: "cc", channel: 15, number: 20, value: 127 }));
    await waitFor(() => expect(within(row).getByText("Controller 20 on channel 15")).toBeTruthy());
    await waitFor(() => expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true], [false]]));
    expect(within(row).queryByText("Press the pedal...")).toBeNull();
  });

  it("Cancel ends learn and keeps the message the row had", async () => {
    const fake = open();
    const user = userEvent.setup();
    const row = rows()[0]!;
    await user.click(within(row).getByRole("button", { name: "Learn" }));
    await user.click(within(row).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true], [false]]));
    expect(within(row).queryByText("Press the pedal...")).toBeNull();
    expect(within(row).getByText("Note 60 on channel 16")).toBeTruthy();
  });

  it("ends by itself after 30 s", async () => {
    vi.useFakeTimers();
    const fake = open();
    const row = rows()[0]!;
    fireEvent.click(within(row).getByRole("button", { name: "Learn" }));
    expect(within(row).getByText("Press the pedal...")).toBeTruthy();
    act(() => { vi.advanceTimersByTime(30_000); });
    expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true], [false]]);
    expect(within(row).queryByText("Press the pedal...")).toBeNull();
  });

  it("ends when the page goes", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(within(rows()[0]!).getByRole("button", { name: "Learn" }));
    cleanup();
    await waitFor(() => expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true], [false]]));
  });

  it("Add mapping starts in learn mode", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Add mapping" }));
    const row = rows().at(-1)!;
    expect(within(row).getByText("Press the pedal...")).toBeTruthy();
    expect(fake.callsOf("setMidiLearn").map((c) => c.args)).toEqual([[true]]);
  });

  it("an unknown mapping survives an edit of another row and keeps its raw fields", async () => {
    const fake = createFakeDesk();
    const map: MidiMap = {
      schema: 1,
      in: [
        { match: { type: "note_on", channel: 16, number: 60, min_value: 1 }, action: "transport.play_or_stop", args: { when: "bar" } },
        { match: { type: "note_on", channel: 3, number: 7, min_value: 0 }, action: "transport.weird", args: { bar: 2 } },
      ],
      out: { channel: 15, song_program: true, section_cc: 102, kind_cc: 103, stop_cc: 104 },
    };
    await fake.backend.api.setMidi({ map });
    render(<App backend={fake.backend} initialPage="routing" />);
    const user = userEvent.setup();
    const unknown = rows()[1]!;
    expect(within(unknown).getByText("Note 7 on channel 3")).toBeTruthy();
    await user.click(within(unknown).getByText("Show details"));
    expect((within(unknown).getByLabelText("MIDI action 2") as HTMLSelectElement).value).toBe("transport.weird");
    await user.selectOptions(within(rows()[0]!).getByLabelText("MIDI does 1"), "stop_now");
    await user.click(screen.getByRole("button", { name: "Save MIDI map" }));
    await waitFor(() => expect(fake.callsOf("setMidi")).toHaveLength(2));
    const saved = fake.callsOf("setMidi")[1]!.args[0] as { map: MidiMap };
    expect(saved.map.in[1]).toEqual({ match: { type: "note_on", channel: 3, number: 7, min_value: 0 }, action: "transport.weird", args: { bar: 2 } });
    expect(saved.map.in[0]!.action).toBe("transport.stop");
    expect(saved.map.in[0]!.args).toEqual({ when: "now" });
  });
});
