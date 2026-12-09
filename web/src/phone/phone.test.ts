// @vitest-environment jsdom
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions } from "./fake";

afterEach(() => { cleanup(); vi.useRealTimers(); });

async function listening(opts: FakeOptions = {}) {
  const session = createFakeSession(opts);
  render(createElement(App, { session }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return session;
}

describe("phone app", () => {
  it("Start listening joins the picked name, then starts the player", async () => {
    const s = await listening();
    expect(s.calls.filter((c) => c.startsWith("join") || c.startsWith("player."))).toEqual([
      "player.unlock()", 'join("ana")', 'player.connect("https://192.168.1.20:8843","ana")', "player.start()",
    ]);
  });

  it("More me calls moreMe(1)", async () => {
    const s = await listening();
    fireEvent.click(screen.getByRole("button", { name: /More me/ }));
    expect(s.calls).toContain("mix.moreMe(1)");
  });

  it("a tap on a fader track does not change the level", async () => {
    const s = await listening();
    const fader = screen.getByRole("slider", { name: "Kick level" });
    fireEvent.pointerDown(fader, { clientX: 100, pointerId: 1 });
    fireEvent.pointerUp(fader, { clientX: 100, pointerId: 1 });
    expect(s.calls.filter((c) => c.startsWith("mix.setSend"))).toEqual([]);
  });

  it("lock blocks faders and mute until hold-to-unlock", async () => {
    const s = await listening();
    fireEvent.click(screen.getByRole("button", { name: "Lock the screen" }));
    expect(screen.getByRole("slider", { name: "Kick level" }).getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Mute Kick" }));
    fireEvent.keyDown(screen.getByRole("slider", { name: "Kick level" }), { key: "ArrowRight" });
    expect(s.calls.filter((c) => c.startsWith("mix.setMute") || c.startsWith("mix.setSend"))).toEqual([]);

    vi.useFakeTimers();
    const unlock = screen.getByRole("button", { name: "Hold to unlock" });
    fireEvent.pointerDown(unlock);
    act(() => { vi.advanceTimersByTime(300); });
    fireEvent.pointerUp(unlock);
    act(() => { vi.advanceTimersByTime(1000); });
    expect(screen.getByRole("button", { name: "Hold to unlock" })).toBeTruthy(); // released early: still locked
    fireEvent.pointerDown(screen.getByRole("button", { name: "Hold to unlock" }));
    act(() => { vi.advanceTimersByTime(700); });
    expect(screen.getByRole("button", { name: "Lock the screen" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Mute Kick" }));
    expect(s.calls).toContain('mix.setMute("in:1",true)');
  });

  it("leader controls are hidden without the leader role", async () => {
    await listening({ role: "musician" });
    expect(screen.queryByRole("tab", { name: "Leader" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Leader controls" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Play/ })).toBeNull();
  });

  it("a leader enters the PIN and plays, then a section tap jumps at the next bar", async () => {
    const s = await listening({ role: "leader" });
    fireEvent.click(screen.getByRole("button", { name: "Leader controls" }));
    fireEvent.change(screen.getByLabelText("PIN from the engineer"), { target: { value: "1234" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Unlock leader controls" })); });
    fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
    // stopped: a section tap does nothing (the engine would answer not_playing), and the screen says why
    fireEvent.click(screen.getByRole("button", { name: "Jump to Chorus 1" }));
    expect(s.calls.some((c) => c.startsWith("leader.jump"))).toBe(false);
    expect(screen.getByText(/Play the song, then a tap jumps/)).toBeTruthy();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Play" })); });
    fireEvent.click(screen.getByRole("button", { name: "Jump to Chorus 1" }));
    expect(s.calls).toContain('leader.jump("chorus-1","bar")');
    // the queue strip names it, with who pressed it
    expect(await screen.findByText(/Jump to Chorus 1 at the next bar - You \(leader\)/)).toBeTruthy();
  });

  it("a wrong leader PIN is refused with a plain message", async () => {
    await listening({ role: "leader" });
    fireEvent.click(screen.getByRole("button", { name: "Leader controls" }));
    fireEvent.change(screen.getByLabelText("PIN from the engineer"), { target: { value: "0000" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Unlock leader controls" })); });
    expect((await screen.findByRole("alert")).textContent).toBe("That PIN is not right.");
    expect(screen.queryByRole("tab", { name: "Leader" })).toBeNull();
  });

  it("a stage_locked rejection shows the banner and the error", async () => {
    const s = await listening({ role: "leader", stageLocked: true });
    fireEvent.click(screen.getByRole("button", { name: "Leader controls" }));
    fireEvent.change(screen.getByLabelText("PIN from the engineer"), { target: { value: "1234" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Unlock leader controls" })); });
    fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
    expect(screen.getByText(/The engineer has locked stage control. Your buttons/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Play/ }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("The engineer has locked stage control."));
    expect(s.calls).toContain("leader.play()");
  });

  it("an in-use name says to ask the engineer to free it", async () => {
    render(createElement(App, { session: createFakeSession({ seatTaken: true }) }));
    fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
    expect(screen.getByText(/Ask the engineer to free it \(Musicians, Release\), or pick another name/)).toBeTruthy();
  });

  it("server lost shows the checks and Try again joins again", async () => {
    const s = await listening();
    await act(async () => { s.setPlayerState("server_lost"); });
    expect(screen.getByText(/The PC with Wedgeless is on/)).toBeTruthy();
    s.calls.length = 0;
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Try again" })); });
    expect(s.calls).toContain('join("ana")');
    expect(s.calls).toContain("player.start()");
  });

  it("a typed address that is wrong shows a named error", async () => {
    render(createElement(App, { session: createFakeSession() }));
    fireEvent.click(screen.getByRole("button", { name: /Type the address/ }));
    fireEvent.change(screen.getByLabelText(/Address on the engineer/), { target: { value: "not an address!" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Use this address" })); });
    expect((await screen.findByRole("alert")).textContent).toBe("That does not look like an address.");
  });
});
