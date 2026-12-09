// @vitest-environment jsdom
// The click on its own (CORE-API 11, 2026-11-30 player phase 3; PLAN-PLAYER section 6): the transport line in words, a
// tap tempo, plus and minus 1 bpm, Stop the click, and the small Click button while the transport is stopped.
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); vi.useRealTimers(); });
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="playback" />);
  return fake;
};
const transport = () => within(screen.getByRole("region", { name: "Transport" }));

describe("The click on its own", () => {
  it("says Click at 72 bpm, and -1, +1 and Stop the click send the click", async () => {
    const fake = open();
    fake.setTransport({ state: "click" });
    await waitFor(() => expect(transport().getByText("Click at 72 bpm")).toBeTruthy());
    const user = userEvent.setup();
    await user.click(transport().getByRole("button", { name: "+1 bpm" }));
    await waitFor(() => expect(fake.callsOf("setClick").map((c) => c.args)).toEqual([[true, 73]]));
    await waitFor(() => expect(transport().getByText("Click at 73 bpm")).toBeTruthy());
    await user.click(transport().getByRole("button", { name: "-1 bpm" }));
    await waitFor(() => expect(fake.callsOf("setClick").map((c) => c.args)).toEqual([[true, 73], [true, 72]]));
    await user.click(transport().getByRole("button", { name: "Stop the click" }));
    await waitFor(() => expect(fake.callsOf("setClick").map((c) => c.args)).toEqual([[true, 73], [true, 72], [false]]));
  });

  it("Tap tempo averages the last taps and sends the tempo it found", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-30T10:00:00Z"));
    const fake = createFakeDesk();
    fake.setTransport({ state: "click" });
    render(<App backend={fake.backend} initialPage="playback" />);
    const tap = transport().getByRole("button", { name: "Tap tempo" });
    fireEvent.click(tap);
    expect(fake.callsOf("setClick")).toHaveLength(0); // one tap is not a tempo
    vi.setSystemTime(new Date("2026-11-30T10:00:00.500Z"));
    fireEvent.click(tap);
    vi.setSystemTime(new Date("2026-11-30T10:00:01.000Z"));
    fireEvent.click(tap);
    // 500 ms between taps: 120 bpm
    expect(fake.callsOf("setClick").map((c) => c.args)).toEqual([[true, 120], [true, 120]]);
    expect(transport().getByText("Click at 120 bpm")).toBeTruthy();
  });

  it("While stopped, the small Click button starts it at the ready song's tempo", async () => {
    const fake = open();
    const user = userEvent.setup();
    await user.click(transport().getByRole("button", { name: "Click" }));
    await waitFor(() => expect(fake.callsOf("setClick").map((c) => c.args)).toEqual([[true, 72]]));
  });
});
