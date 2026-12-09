// @vitest-environment jsdom
// The phone failures of docs/research/15-e2e-phone.md, each as the behaviour a person sees.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions } from "./fake";
import { errorText } from "./session";
import { ConnectionLostError } from "../core/ws-client";

afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

async function listening(opts: FakeOptions = {}) {
  const session = createFakeSession(opts);
  render(createElement(App, { session }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return session;
}
const wide = () => vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ width: 232, height: 40, x: 0, y: 0, top: 0, left: 0, right: 232, bottom: 40, toJSON: () => ({}) });
const asLeader = async (s: ReturnType<typeof createFakeSession>) => {
  await act(async () => { s.patchView({ isLeader: true }); });
  fireEvent.click(await screen.findByRole("tab", { name: "Leader" }));
};
const setCalls = (s: ReturnType<typeof createFakeSession>, name: string) => s.calls.filter((c) => c.startsWith(name));

describe("faders", () => {
  it("the Volume fader reaches 0 dB (the limiter, not the fader, holds the ceiling)", async () => {
    const s = await listening();
    wide();
    const vol = screen.getByRole("slider", { name: "Volume" });
    fireEvent.pointerDown(vol, { clientX: 100, pointerId: 1 });
    fireEvent.pointerMove(vol, { clientX: 400, pointerId: 1 });
    fireEvent.pointerUp(vol, { clientX: 400, pointerId: 1 });
    expect(setCalls(s, "mix.setMaster").pop()).toBe("mix.setMaster(0)");
  });

  it("a fader that loses pointer capture stops following the finger", async () => {
    const s = await listening();
    wide();
    const f = screen.getByRole("slider", { name: "Kick level" });
    fireEvent.pointerDown(f, { clientX: 100, pointerId: 1 });
    fireEvent.pointerMove(f, { clientX: 150, pointerId: 1 });
    const moved = setCalls(s, "mix.setSend").length;
    expect(moved).toBe(1);
    fireEvent(f, new Event("lostpointercapture", { bubbles: true }));
    fireEvent.pointerMove(f, { clientX: 200, pointerId: 1 });
    await new Promise((r) => setTimeout(r, 120));
    expect(setCalls(s, "mix.setSend").length).toBe(moved);
  });
});

describe("Me and More me", () => {
  it("a musician marks a channel as their own sound, which More me then raises", async () => {
    const s = await listening({ me: [] });
    fireEvent.click(screen.getByRole("button", { name: /^Kick/ }));
    fireEvent.click(screen.getByRole("switch", { name: "This is me" }));
    expect(s.calls).toContain('mix.setMe(["in:1"]) '.trim());
    expect(await screen.findByText("ME")).toBeTruthy();
    fireEvent.click(screen.getByRole("switch", { name: "This is me" }));
    expect(s.calls).toContain("mix.setMe([])");
  });
});

describe("leader controls with nothing to act on", () => {
  it("the repeat sheet says why it is off when the song has no sections, and sends nothing", async () => {
    const s = await listening({ role: "leader" });
    await act(async () => { s.patchView({ songs: { gg: { id: "gg", title: "Gentle Hill", artist: "Sample", sections: [] } } }); });
    await asLeader(s);
    expect(screen.getByText(/No sections yet/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /^Repeat/ }));
    const sheet = await screen.findByRole("dialog", { name: "At the end of this section" });
    expect(within(sheet).getByText(/no sections/i)).toBeTruthy();
    fireEvent.click(within(sheet).getByRole("radio", { name: /Keep repeating/ }));
    expect(s.calls.filter((c) => /leader\.(repeat|loop|vamp)/.test(c))).toEqual([]);
  });

  it("the bar's Next is off on the last item, with the reason", async () => {
    const s = await listening({ role: "leader" });
    // the sample setlist's last row
    const last = s.getView().setlist.items.length - 1;
    await act(async () => { s.patchView({ transport: { ...s.getView().transport, index: last }, setlist: { ...s.getView().setlist, index: last } }); });
    await asLeader(s);
    const next = screen.getByRole("button", { name: /last song/ });
    expect(next.getAttribute("aria-disabled")).toBe("true");
    expect(screen.getAllByText(/last song/).length).toBeGreaterThan(0);
    fireEvent.click(next);
    expect(s.calls).not.toContain("leader.nextItem()");
  });

  it("Fade tracks out lowers the tracks over 3 s while the band carries on", async () => {
    const s = await listening({ role: "leader" });
    await asLeader(s);
    await act(async () => { s.patchView({ transport: { ...s.getView().transport, state: "playing", song_id: "gg", bar: 1, beat: 1 } }); });
    fireEvent.click(await screen.findByRole("button", { name: "Fade tracks out" }));
    expect(setCalls(s, "leader.stop")).toContain('leader.stop("fade")');
    // the queue strip says what the engine is doing, and who pressed it
    expect(await screen.findByText("Fading out the tracks - You (leader)")).toBeTruthy();
    expect((await screen.findAllByRole("button", { name: "Bring tracks back" })).length).toBeGreaterThan(0);
  });

  it("offers no Fade tracks out while the transport is stopped", async () => {
    const s = await listening({ role: "leader" });
    await asLeader(s);
    expect(screen.queryByRole("button", { name: "Fade tracks out" })).toBeNull();
    expect(screen.getByRole("button", { name: /^Play$/ })).toBeTruthy();
  });

  it("with no setlist loaded the leader can load one, from More", async () => {
    const s = await listening({ role: "leader" });
    await act(async () => { s.patchView({ setlist: { id: null, index: null, items: [] }, transport: { ...s.getView().transport, song_id: null, index: null } }); });
    await asLeader(s);
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    fireEvent.click(await screen.findByRole("button", { name: /Sunday/ }));
    expect(s.calls).toContain('leader.selectSetlistItem("sun",0)');
  });
});

describe("plain messages", () => {
  it("raw codes become plain words", () => {
    expect(errorText({ code: "not_found", message: "no such musician" }, "me")).not.toMatch(/not_found|no such/);
    expect(errorText({ code: "not_found", message: "x" }, "me")).toMatch(/This is me/);
    expect(errorText({ code: "not_found", message: "x" })).not.toBe("x");
    expect(errorText({ code: "busy", message: "seat" }, "join")).toMatch(/listening as this name/);
    expect(errorText({ code: "busy", message: "x" })).toBe("Already playing.");
    expect(errorText(new ConnectionLostError())).not.toMatch(/not connected/);
    expect(errorText({ code: "device_error", message: "x" })).toMatch(/audio/i);
  });
});

describe("health chip", () => {
  it("counts only the glitches of the last 10 seconds, so the counters from the join do not stick", async () => {
    const s = await listening({ stats: { underruns: 3, lost: 0 } });
    expect(screen.getByRole("button", { name: /Good/ })).toBeTruthy();
    vi.useFakeTimers();
    await act(async () => { s.setStats({ underruns: 9 }); });
    expect(screen.getByRole("button", { name: /A few glitches/ })).toBeTruthy();
    act(() => { vi.advanceTimersByTime(11000); });
    await act(async () => { s.setStats({ underruns: 9 }); });
    expect(screen.getByRole("button", { name: /Good/ })).toBeTruthy();
  });

  it("shows the fading-in banner while the packets carry the fade flag", async () => {
    const s = await listening();
    expect(screen.queryByText("Sound is fading in.")).toBeNull();
    await act(async () => { s.setStats({ fading_in: true }); });
    expect(screen.getByText("Sound is fading in.")).toBeTruthy();
  });
});

describe("reload", () => {
  it("a phone that holds its seat from the stored token has its name picked, no password and no moving warning", async () => {
    const session = createFakeSession({ seatTaken: true, ownSeat: true });
    render(createElement(App, { session }));
    expect(screen.getByRole("radio", { name: /Ana/ }).getAttribute("aria-checked")).toBe("true");
    expect(screen.queryByText(/Listening on another phone/)).toBeNull();
    expect(screen.queryByText(/Starting here moves it/)).toBeNull();
    expect(screen.queryByLabelText("Band password")).toBeNull();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
    await screen.findByRole("button", { name: "Settings" });
    expect(session.calls).toContain('join("ana")');
  });

  it("a seat held by another phone still warns", () => {
    render(createElement(App, { session: createFakeSession({ seatTaken: true }) }));
    expect(screen.getAllByText(/Listening on another phone/).length).toBeGreaterThan(0);
  });
});
