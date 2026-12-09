// @vitest-environment jsdom
// An arrangement on a setlist row (CORE-API 11, 2026-11-30 player phase 5): "Plays" picks the recording or one of the
// song's arrangements; with an arrangement the row ends where the arrangement ends, and "From" is limited to its sections.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const openPlan = async () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="playback" />);
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Plan" }));
  await user.click(await screen.findByRole("button", { name: "Sunday Set A" }));
  const editor = within((await screen.findByRole("heading", { name: "Edit setlist" })).closest(".editor") as HTMLElement);
  return { fake, user, editor };
};

describe("Plays, on a setlist row", () => {
  it("offers the recording and each arrangement of the row's song", async () => {
    const { editor } = await openPlan();
    const plays = editor.getByLabelText("Plays 1") as HTMLSelectElement;
    expect([...plays.options].map((o) => o.textContent)).toEqual(["As recorded", "Sunday short", "The whole song"]);
    expect(editor.getByLabelText("Plays 2")).toBeTruthy();
  });

  it("choosing an arrangement hides Ends after, limits From to its sections, and saves schema 2", async () => {
    const { fake, user, editor } = await openPlan();
    await user.selectOptions(editor.getByLabelText("Transition 1"), "crossfade");
    expect(await editor.findByLabelText("Ends after 1")).toBeTruthy();
    await user.selectOptions(editor.getByLabelText("Plays 1"), "short");
    expect(editor.queryByLabelText("Ends after 1")).toBeNull();
    const from = editor.getByLabelText("Start section 1") as HTMLSelectElement;
    expect([...from.options].map((o) => o.textContent)).toEqual(["From the start", "From Intro", "From Verse 1", "From Chorus 1"]);
    await user.selectOptions(from, "chorus-1");
    await user.click(editor.getByRole("button", { name: "Save setlist" }));
    await waitFor(() => expect(fake.callsOf("saveSetlist")).toHaveLength(1));
    const saved = fake.callsOf("saveSetlist")[0]!.args[0] as { schema: number; items: { arrangement_id?: string | null; start_section: string | null }[] };
    expect(saved.schema).toBe(2);
    expect(saved.items[0]).toMatchObject({ arrangement_id: "short", start_section: "chorus-1" });
    expect(saved.items[1]!.arrangement_id ?? null).toBeNull();
  });

  it("going back to As recorded brings the whole song's sections back", async () => {
    const { user, editor } = await openPlan();
    await user.selectOptions(editor.getByLabelText("Plays 1"), "short");
    const from = (await editor.findByLabelText("Start section 1")) as HTMLSelectElement;
    expect(from.options).toHaveLength(4);
    await user.selectOptions(editor.getByLabelText("Plays 1"), "");
    expect((editor.getByLabelText("Start section 1") as HTMLSelectElement).options).toHaveLength(15);
  });
});
