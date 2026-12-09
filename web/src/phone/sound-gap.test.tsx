// @vitest-environment jsdom
// A sound gap on a phone (CORE-API section 8 and 11, the entry "2026-11-27 Sunday wave 3"): while no audio packet
// arrives the phone says so and gives no delay number; while its own ramp runs it says the sound is fading in.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";

afterEach(cleanup);

async function listening() {
  const session = createFakeSession();
  render(createElement(App, { session }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return session;
}

describe("a sound gap", () => {
  it("says reconnecting with no delay number, then that the sound is fading in while the phone ramps", async () => {
    const s = await listening();
    expect(screen.queryByText("Reconnecting: no sound from the server")).toBeNull();
    await act(async () => { s.setPlayerState("reconnecting"); });
    const banner = screen.getByText("Reconnecting: no sound from the server");
    expect(banner.closest('[role="status"]'), "the reconnecting banner is not a status").toBeTruthy();
    const chip = screen.getByRole("button", { name: /Reconnecting/ });
    expect(chip.textContent).not.toMatch(/ms/); // the delay figure gives no number meanwhile

    // the packets are back and the phone ramps its own output
    await act(async () => { s.setPlayerState("playing"); s.setStats({ fading_in: true }); });
    expect(screen.queryByText("Reconnecting: no sound from the server")).toBeNull();
    expect(screen.getByText("Sound is fading in.").closest('[role="status"]')).toBeTruthy();
    await act(async () => { s.setStats({ fading_in: false }); });
    expect(screen.queryByText("Sound is fading in.")).toBeNull();
  });
});
