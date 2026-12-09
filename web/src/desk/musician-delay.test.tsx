// @vitest-environment jsdom
// The Sunday walk (docs/research/17-sunday-stories.md, section F item 14) and the delay a musician hears
// (CORE-API 11, 2026-11-27 wave 3): the word comes from the phone's own ear delay, `latency_ms` in its stats, never
// from the buffer, the output estimate or the round trip.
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

/** Ana's card, the word beside "Delay" */
const delayWord = () => {
  const card = document.querySelector('article[aria-label="Ana"]') as HTMLElement;
  const label = [...card.querySelectorAll(".fact span")].find((s) => s.textContent === "Delay")!;
  return label.parentElement!.querySelector("b")!.textContent;
};

describe("the Delay word on a Musician card", () => {
  it("follows the phone's own ear delay in latency_ms, not the round trip", () => {
    const fake = open();
    const show = (p: PhoneStats) => { act(() => fake.setPhones([p])); return delayWord(); };
    // a 280 ms ear is slow, whatever the buffer, the output estimate or the round trip say
    expect(show(phone({ latency_ms: 280, buffer_ms: 20, output_latency_ms: 2, rtt_ms: 3 }))).toBe("Slow");
    expect(show(phone({ latency_ms: 70, rtt_ms: 3 }))).toBe("Fair");
    expect(show(phone({ latency_ms: 40, rtt_ms: 400 }))).toBe("Low");
    expect(show(phone({ latency_ms: 20, rtt_ms: 3 }))).toBe("Very low");
    // no figure from the phone yet: nothing to say (a browser that reports no output latency never gets one)
    expect(show(phone({ latency_ms: null, output_latency_ms: null }))).toBe("Measuring");
  });
});
