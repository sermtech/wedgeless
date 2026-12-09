// @vitest-environment jsdom
// The Playback page's "Ears and house" pane: a stem group can go to the ears only (silent in the house with its level
// kept, tracks.set_group_mute), and click and guide can be turned on or off for every musician at once.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = (fake = createFakeDesk()) => {
  render(<App backend={fake.backend} initialPage="playback" />);
  return fake;
};
const card = () => within(screen.getByRole("region", { name: "Ears and house" }));
const slider = (name: string) => screen.getByLabelText(name) as HTMLInputElement;

describe("Ears and house", () => {
  it("Ears only silences a group in the house and back, and the house level stays as it was", async () => {
    const fake = await createFakeDesk();
    await fake.backend.api.setGroupLevel("drums", -12);
    fake.calls.length = 0;
    open(fake);
    const user = userEvent.setup();
    const sw = card().getByRole("button", { name: "Drums ears only" });
    await user.click(sw);
    await waitFor(() => expect(fake.callsOf("setGroupMute").map((c) => c.args)).toEqual([["drums", true]]));
    expect(fake.callsOf("setGroupLevel")).toHaveLength(0); // the engine keeps the level, the desk never moves it
    await waitFor(() => expect(sw.getAttribute("aria-pressed")).toBe("true"));
    expect(slider("Drums house level").disabled).toBe(false);
    expect(slider("Drums house level").closest(".trow")!.textContent).toContain("-12 dB");
    await user.click(sw);
    await waitFor(() => expect(fake.callsOf("setGroupMute").map((c) => c.args)).toEqual([["drums", true], ["drums", false]]));
    await waitFor(() => expect(sw.getAttribute("aria-pressed")).toBe("false"));
  });

  it("a press on a house level's track moves nothing; only a drag does, from where the level is", async () => {
    const fake = open();
    const before = Number(slider("Drums house level").value);
    const track = slider("Drums house level").parentElement!;
    // the level stands up on its strip: the drag is read from the pointer's height
    fireEvent.pointerDown(track, { clientY: 5, button: 0, pointerId: 1 });
    fireEvent.pointerUp(track, { clientY: 5, pointerId: 1 });
    expect(fake.callsOf("setGroupLevel")).toHaveLength(0);
    fireEvent.pointerDown(track, { clientY: 100, button: 0, pointerId: 1 });
    fireEvent.pointerMove(track, { clientY: 120, pointerId: 1 });
    fireEvent.pointerUp(track, { clientY: 120, pointerId: 1 });
    await waitFor(() => expect(fake.callsOf("setGroupLevel")).toHaveLength(1));
    const [id, db] = fake.callsOf("setGroupLevel")[0]!.args as [string, number];
    expect(id).toBe("drums");
    expect(db).toBeLessThan(before);
    expect(db).toBeGreaterThan(before - 10); // 20 px of travel is a few dB, never a jump to the pointer
  });

  it("a group dragged down to off can be dragged back up", async () => {
    const fake = createFakeDesk();
    await fake.backend.api.setGroupLevel("drums", null);
    open(fake);
    const track = slider("Drums house level").parentElement!;
    expect(slider("Drums house level").closest(".trow")!.textContent).toContain("Off");
    fireEvent.pointerDown(track, { clientY: 60, button: 0, pointerId: 1 });
    fireEvent.pointerMove(track, { clientY: 0, pointerId: 1 });
    fireEvent.pointerUp(track, { clientY: 0, pointerId: 1 });
    await waitFor(() => expect(fake.backend.getSnapshot().state.group_levels.drums).toBeGreaterThan(-40));
  });

  it("Off for everyone on Click mutes click in every musician's mix and says how many hear it", async () => {
    const fake = open();
    const user = userEvent.setup();
    const click = within(card().getByRole("group", { name: "Click for everyone" }));
    expect(click.getByText("3 of 3 on")).toBeTruthy();
    await user.click(click.getByRole("button", { name: "Off for everyone" }));
    await waitFor(() => expect(fake.callsOf("setMixMute")).toHaveLength(3));
    const mixes = fake.backend.getSnapshot().state.mixes;
    for (const id of ["ana", "ben", "caio"]) expect(mixes[id]!.sends.click!.mute).toBe(true);
    expect(click.getByText("0 of 3 on")).toBeTruthy();
  });

  it("On and Off are one short word each, and their names for a screen reader stay the long ones", () => {
    open();
    const click = within(card().getByRole("group", { name: "Click for everyone" }));
    expect(click.getByRole("button", { name: "On for everyone" }).textContent).toBe("On");
    expect(click.getByRole("button", { name: "Off for everyone" }).textContent).toBe("Off");
  });

  it("with no musicians the click and guide rows ask for musicians and their controls are disabled", async () => {
    const fake = createFakeDesk();
    for (const id of ["ana", "ben", "caio"]) await fake.backend.api.removeMusician(id);
    open(fake);
    const guide = within(card().getByRole("group", { name: "Guide for everyone" }));
    expect(guide.getByText("Add musicians first")).toBeTruthy();
    expect((guide.getByRole("button", { name: "On for everyone" }) as HTMLButtonElement).disabled).toBe(true);
    expect((guide.getByRole("button", { name: "Off for everyone" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("Listen to the house soloes the house sum and the banner names it, until Clear solo", async () => {
    const fake = open();
    const user = userEvent.setup();
    const listen = card().getByRole("button", { name: "Listen to the house" });
    expect(listen.getAttribute("aria-pressed")).toBe("false");
    await user.click(listen);
    await waitFor(() => expect(fake.callsOf("setSolo").map((c) => c.args)).toEqual([["house", null, true]]));
    await waitFor(() => expect(listen.getAttribute("aria-pressed")).toBe("true"));
    expect(screen.getByTestId("listening").textContent).toContain("Listening: the house mix");
    await user.click(screen.getByRole("button", { name: "Clear solo" }));
    await waitFor(() => expect(fake.callsOf("setSolo").map((c) => c.args)).toEqual([["house", null, true], ["house", null, false]]));
    await waitFor(() => expect(screen.queryByTestId("listening")).toBeNull());
  });
});
