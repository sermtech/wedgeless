// @vitest-environment jsdom
// The show's fade length (CORE-API 11, 2026-11-30 player phase 2; PLAN-PLAYER 2.4): a small Player settings dialog on the
// Playback page, and the length in words on every "Fade tracks out".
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
const transport = () => within(screen.getByRole("region", { name: "Transport" }));
const setlist = () => within(screen.getByRole("region", { name: "Setlist now" }));

describe("Player settings", () => {
  it("sets the fade length from the setlist pane, and Fade tracks out says it", async () => {
    const fake = open();
    fake.setTransport({ state: "playing" });
    const fade = await screen.findByRole("button", { name: "Fade tracks out" });
    expect(fade.getAttribute("title")).toBe("Fade the tracks out over 3 s");
    const user = userEvent.setup();
    // the sections pane keeps its one bottom row for the stage lock and where a jump lands; the show's settings live beside Plan
    expect(transport().queryByRole("button", { name: "Player settings" })).toBeNull();
    await user.click(setlist().getByRole("button", { name: "Player settings" }));
    const dialog = await screen.findByRole("dialog", { name: "Player settings" });
    const field = within(dialog).getByLabelText("Fade length");
    expect(field.getAttribute("min")).toBe("1");
    expect(field.getAttribute("max")).toBe("15");
    fireEvent.change(field, { target: { value: "6" } });
    fireEvent.keyDown(field, { key: "Enter" });
    await waitFor(() => expect(fake.callsOf("setPlayerFade").map((c) => c.args)).toEqual([[6000]]));
    await waitFor(() => expect(screen.getByRole("button", { name: "Fade tracks out" }).getAttribute("title")).toBe("Fade the tracks out over 6 s"));
    await user.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("sets the spoken cues: on or off, the pack and the level, and says who hears them", async () => {
    const fake = open({ cuePacks: ["announcer", "words"] });
    const user = userEvent.setup();
    await user.click(setlist().getByRole("button", { name: "Player settings" }));
    const dialog = await screen.findByRole("dialog", { name: "Player settings" });
    expect(within(dialog).getByText("When you jump, the band hears the section's name and the count. Ears only.")).toBeTruthy();
    // off by default; the pack is a select of the cue packs the library offers, and the saved one is words
    const pack = within(dialog).getByLabelText("Cue pack") as HTMLSelectElement;
    expect(pack.value).toBe("words");
    expect([...pack.options].map((o) => o.textContent)).toEqual(["announcer", "words"]);
    await user.click(within(dialog).getByRole("button", { name: "Spoken cues" }));
    await waitFor(() => expect(fake.callsOf("setPlayerCues").map((c) => c.args)).toEqual([[{ on: true, pack: "words", db: -6 }]]));
    await user.selectOptions(pack, "announcer");
    await waitFor(() => expect(fake.callsOf("setPlayerCues").at(-1)!.args).toEqual([{ on: true, pack: "announcer", db: -6 }]));
    const level = within(dialog).getByLabelText("Cue level");
    fireEvent.change(level, { target: { value: "-9" } });
    fireEvent.keyDown(level, { key: "Enter" });
    await waitFor(() => expect(fake.callsOf("setPlayerCues").at(-1)!.args).toEqual([{ on: true, pack: "announcer", db: -9 }]));
  });

  it("keeps the saved pack listed, marked, while its folder is gone", async () => {
    open({ cuePacks: ["announcer"] });
    const user = userEvent.setup();
    await user.click(setlist().getByRole("button", { name: "Player settings" }));
    const dialog = await screen.findByRole("dialog", { name: "Player settings" });
    const pack = within(dialog).getByLabelText("Cue pack") as HTMLSelectElement;
    expect(pack.value).toBe("words");
    expect([...pack.options].map((o) => o.textContent)).toEqual(["words (not found)", "announcer"]);
  });

  it("says where cue packs go when the library has none", async () => {
    open({ cuePacks: [] });
    const user = userEvent.setup();
    await user.click(setlist().getByRole("button", { name: "Player settings" }));
    const dialog = await screen.findByRole("dialog", { name: "Player settings" });
    expect(within(dialog).queryByLabelText("Cue pack")).toBeNull();
    expect(within(dialog).getByText("No cue packs. Put a folder of WAV words in C:/Wedgeless/library/cues (scripts/make-cues.py makes one with this PC's voice for your own use).")).toBeTruthy();
  });
});
