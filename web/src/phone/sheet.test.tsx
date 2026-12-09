// @vitest-environment jsdom
// Sheets on the phone: a sheet that can be closed is dragged down by its top, and a keyboard stays inside it.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });

async function settingsSheet() {
  render(createElement(App, { session: createFakeSession() }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
  return screen.getByRole("dialog", { name: "Settings" });
}

describe("a sheet on the phone", () => {
  it("closes when its top is dragged down, and stays when the drag starts on a control", async () => {
    const sheet = await settingsSheet();
    // a finger that goes down on a choice inside the sheet moves nothing
    const safer = screen.getByRole("radio", { name: "Safer" });
    fireEvent.pointerDown(safer, { clientY: 10, pointerId: 1 });
    fireEvent.pointerMove(safer, { clientY: 300, pointerId: 1 });
    fireEvent.pointerUp(safer, { clientY: 300, pointerId: 1 });
    expect(sheet.style.transform).toBe("");
    // the top of the sheet follows the finger and, let go far down, the sheet closes
    fireEvent.pointerDown(sheet, { clientY: 10, pointerId: 2 });
    fireEvent.pointerMove(sheet, { clientY: 250, pointerId: 2 });
    expect(sheet.style.transform).toBe("translateY(240px)");
    fireEvent.pointerUp(sheet, { clientY: 250, pointerId: 2 });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("keeps Tab inside: after the last control comes the first, and before the first the last", async () => {
    const sheet = await settingsSheet();
    const stops = [...sheet.querySelectorAll<HTMLElement>("button")];
    const first = stops[0]!;
    const last = stops[stops.length - 1]!;
    last.focus();
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(first);
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(last);
  });
});
