// @vitest-environment jsdom
// A message over the phone's screen (CORE-API 11, entry "2026-11-27 Sunday wave 3"): it shows its text and who sent
// it, tells the server it was seen, goes by itself after 5 s, and lets a second message replace it (a tap closes it).
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";

afterEach(() => { cleanup(); vi.useRealTimers(); });

/** a phone that is listening: it lands on the mix screen */
async function mixScreen() {
  const s = createFakeSession();
  render(createElement(App, { session: s }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return s;
}

/** the status element over the screen that carries `text` ("from Engineer" and the message itself) */
const over = (text: string) => screen.queryByText(text)?.closest('[role="status"]') ?? null;

describe("a message on a phone", () => {
  it("shows the text and who sent it, tells the server it was seen, and goes after 5 s", async () => {
    const s = await mixScreen();
    vi.useFakeTimers();
    act(() => s.pushMessage({ message_id: "m-1", from: "Engineer", text: "Check your earbuds" }));
    const box = over("Check your earbuds");
    expect(box).toBeTruthy();
    expect(box!.textContent).toContain("from Engineer");
    expect(s.calls).toContain('messageSeen("m-1")');
    act(() => { vi.advanceTimersByTime(4999); });
    expect(over("Check your earbuds")).toBeTruthy();
    act(() => { vi.advanceTimersByTime(1); });
    expect(over("Check your earbuds")).toBeNull();
  });

  it("a second message replaces the first, and a tap closes it sooner", async () => {
    const s = await mixScreen();
    act(() => s.pushMessage({ message_id: "m-1", from: "Engineer", text: "Chorus again" }));
    act(() => s.pushMessage({ message_id: "m-2", from: "Ana (leader)", text: "Last time" }));
    expect(over("Chorus again")).toBeNull();
    expect(over("Last time")!.textContent).toContain("from Ana (leader)");
    act(() => { fireEvent.click(over("Last time")!); });
    expect(over("Last time")).toBeNull();
  });
});
