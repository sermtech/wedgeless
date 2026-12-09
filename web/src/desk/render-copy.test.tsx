// @vitest-environment jsdom
// A copy of a song in another key or tempo (CORE-API 11, 2026-11-30 player phase 6): a dialog on the song's Library row
// that says the key and the tempo the copy will have, renders it like an import, and never touches the original.
import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="library" />);
  return { fake, user: userEvent.setup() };
};
const dialog = async (user: ReturnType<typeof userEvent.setup>, title = "Gentle Hill") => {
  await user.click(screen.getByRole("button", { name: "Make a copy of " + title + " in another key or tempo" }));
  return within(await screen.findByRole("dialog", { name: "Make a copy" }));
};

describe("Making a copy in another key or tempo", () => {
  it("says the key and the tempo the copy will have, and makes it", async () => {
    const { fake, user } = open();
    const box = await dialog(user);
    expect(box.getByText("Takes a few minutes. The original stays as it is. Listen before you use it on Sunday.")).toBeTruthy();
    const semi = box.getByLabelText("Semitones");
    fireEvent.change(semi, { target: { value: "2" } });
    fireEvent.keyDown(semi, { key: "Enter" });
    expect(await box.findByText("It will be in A, and run at 72 bpm.")).toBeTruthy();
    const pct = box.getByLabelText("Tempo percent");
    fireEvent.change(pct, { target: { value: "125" } });
    fireEvent.keyDown(pct, { key: "Enter" });
    expect(await box.findByText("It will be in A, and run at 90 bpm.")).toBeTruthy();
    await user.click(box.getByRole("button", { name: "Make the copy" }));
    await waitFor(() => expect(fake.callsOf("renderCopy").map((c) => c.args)).toEqual([["gentle-hill", 2, 125]]));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText(/is in the library/)).toBeTruthy();
    expect(fake.callsOf("saveSong")).toEqual([]); // the original is not touched
  });

  it("shows the copy's progress while it renders, and Cancel stops it", async () => {
    const { fake, user } = open();
    const release = fake.holdCopy();
    const box = await dialog(user);
    const semi = box.getByLabelText("Semitones");
    fireEvent.change(semi, { target: { value: "-2" } });
    fireEvent.keyDown(semi, { key: "Enter" });
    await user.click(box.getByRole("button", { name: "Make the copy" }));
    act(() => fake.emitImport({ path: "Gentle Hill", state: "running", stem: "vocals", index: 3, total: 12, percent: 25 }));
    const bar = await box.findByRole("progressbar", { name: "Copy progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("25");
    expect(box.getByText(/Stem 3 of 12: vocals/)).toBeTruthy();
    await user.click(box.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(fake.callsOf("renderCancel")).toHaveLength(1));
    act(() => release());
    expect(screen.queryByTestId("copy-progress")).toBeNull();
  });

  it("says in words that an import or another copy is running", async () => {
    const { fake, user } = open();
    const release = fake.holdImport();
    const box = await dialog(user);
    const semi = box.getByLabelText("Semitones");
    fireEvent.change(semi, { target: { value: "1" } });
    fireEvent.keyDown(semi, { key: "Enter" });
    await user.click(box.getByRole("button", { name: "Make the copy" }));
    expect(await box.findByRole("alert")).toBeTruthy();
    expect(box.getByRole("alert").textContent).toContain("An import or another copy is running. Wait for it to finish.");
    act(() => release());
  });
});
