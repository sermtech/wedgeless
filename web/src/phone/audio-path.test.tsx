// @vitest-environment jsdom
// The phone's audio path (CORE-API section 11, the entry "2026-11-28 audio over WebRTC"): WebSocket stays the
// default, WebRTC is a per-phone choice for testing, saved on the phone, and the Connection sheet names the path the
// audio actually arrives on.
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeSession } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });

async function listening(): Promise<FakeSession> {
  const session = createFakeSession();
  render(createElement(App, { session }));
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return session;
}

/** the value beside a row of a sheet ("Path"); the row's "sample" tag is not part of it */
const rowValue = (sheet: HTMLElement, name: string): string | null => {
  const label = [...sheet.querySelectorAll(".srow b")].find((b) => b.textContent === name);
  const val = label?.parentElement?.querySelector(".val");
  return val ? (val.firstChild?.textContent ?? null) : null;
};

describe("the phone's audio path", () => {
  it("Settings offers WebSocket and WebRTC (test), and the choice is saved on the phone", async () => {
    await listening();
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const ws = screen.getByRole("radio", { name: "WebSocket" });
    const rtc = screen.getByRole("radio", { name: "WebRTC (test)" });
    expect(ws.getAttribute("aria-checked")).toBe("true"); // the default
    fireEvent.click(rtc);
    expect(rtc.getAttribute("aria-checked")).toBe("true");
    expect(localStorage.getItem("wedgeless.audio_path")).toBe("webrtc");
    fireEvent.click(ws);
    expect(ws.getAttribute("aria-checked")).toBe("true");
    expect(localStorage.getItem("wedgeless.audio_path")).toBe("websocket");
  });

  it("the Connection sheet names the path, and says so when WebRTC did not connect", async () => {
    const s = await listening();
    await act(async () => { s.setStats({ transport: "webrtc", webrtc_failed: false }); });
    fireEvent.click(screen.getByRole("button", { name: /Good|Okay/ }));
    let sheet = screen.getByRole("dialog", { name: "Connection" });
    expect(rowValue(sheet, "Path")).toBe("WebRTC");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));

    await act(async () => { s.setStats({ transport: "websocket", webrtc_failed: false }); });
    fireEvent.click(screen.getByRole("button", { name: /Good|Okay/ }));
    sheet = screen.getByRole("dialog", { name: "Connection" });
    expect(rowValue(sheet, "Path")).toBe("WebSocket");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));

    // WebRTC was chosen and its channel did not open: /audio carries the sound
    await act(async () => { s.setStats({ transport: "websocket", webrtc_failed: true }); });
    fireEvent.click(screen.getByRole("button", { name: /Good|Okay/ }));
    sheet = screen.getByRole("dialog", { name: "Connection" });
    expect(rowValue(sheet, "Path")).toBe("WebSocket (this phone went back to the normal path)");
  });
});
