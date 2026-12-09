// @vitest-environment jsdom
// The path a phone's audio arrives on, on its Musician card (CORE-API section 11, the entry
// "2026-11-28 audio over WebRTC"): from the engineer's stats push, beside Delay and Buffer.
import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import type { PhoneStats } from "../core/protocol";

afterEach(() => { cleanup(); localStorage.clear(); });

const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="musicians" />);
  return fake;
};

const phone = (over: Partial<PhoneStats>): PhoneStats => ({
  musician_id: "ana", buffer_ms: 40, underruns: 0, lost: 0, rtt_ms: 5, output_latency_ms: 12, latency_ms: 25, last_seen: 1, ...over,
});

/** Ana's card, the value beside "Path" */
const pathWord = () => {
  const card = document.querySelector('article[aria-label="Ana"]') as HTMLElement;
  const label = [...card.querySelectorAll(".fact span")].find((s) => s.textContent === "Path")!;
  return label.parentElement!.querySelector("b")!.textContent;
};

describe("the Path on a Musician card", () => {
  it("names the path the phone's audio arrives on, from the engineer's stats push", () => {
    const fake = open();
    const show = (p: PhoneStats) => { act(() => fake.setPhones([p])); return pathWord(); };
    expect(show(phone({ transport: "webrtc" }))).toBe("WebRTC");
    expect(show(phone({ transport: "websocket" }))).toBe("WebSocket");
    // a phone that reports none still uses /audio (an old phone, or the WebRTC fallback)
    expect(show(phone({ transport: null }))).toBe("WebSocket");
    expect(show(phone({ transport: undefined }))).toBe("WebSocket");
  });
});
