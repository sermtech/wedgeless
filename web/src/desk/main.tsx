import { createRoot } from "react-dom/client";
import { App } from "./App";
import { DeskGate } from "./Gate";
import { createCore, isMockRequested } from "../core/core";
import { createFakeDesk } from "./fake";
import "../tokens.css";
import "./desk.css";

const q = new URLSearchParams(location.search);
const page = q.get("s") ?? undefined;
const root = createRoot(document.getElementById("root")!);

// ?mock=1: the in-memory fake desk. Otherwise the real engine over /ws; from another computer the desk asks for the engineer PIN.
if (isMockRequested()) {
  // ?wait=3000: every start waits that many ms for its audio (CORE-API 11, 2026-11-30)
  // ?stress=1: 60 setlist rows, 30 sections, 25 stems, 12 musicians, long and Spanish names
  // ?state=lost | nodevice | empty: the states a volunteer meets when something is missing
  const what = q.get("state");
  const fake = createFakeDesk({
    waitMs: Number(q.get("wait")), stress: q.get("stress") === "1", demo: what !== "empty",
    ...(what === "nodevice" ? { deviceStatus: { ok: false, reason: "device_lost", message: "The audio device was unplugged. Plug it in again, or pick another one." } } : {}),
    ...(what === "empty" ? { songs: [], setlists: [], setlistLoaded: false } : {}),
  });
  if (what === "lost") fake.setConnected(false);
  // sample meter movement, 15 times a second as the engine sends it: inputs always, tracks while a song plays
  let tick = 0;
  const wob = (base: number, i: number) => Math.round(base + 9 * Math.sin(tick / 3 + i * 1.7) + 5 * Math.sin(tick / 1.3 + i));
  setInterval(() => {
    tick++;
    const s = fake.backend.getSnapshot();
    const run = s.state.transport.state === "playing";
    const groups = Object.fromEntries(s.catalog.library.groups.map((g, i) => [g.id, run ? wob(-20, i) : null]));
    const stems = Object.fromEntries(Array.from({ length: 30 }, (_, i) => ["st" + (i + 1), run ? wob(-24, i) : null] as [string, number | null])
      .concat(["drums", "percussion", "bass", "keys-1", "keys-2", "eg", "ag", "lead-vox", "bgv-1", "bgv-2", "pad", "fx"].map((id, i) => [id, run ? wob(-22, i + 3) : null])));
    fake.emitMeters({
      inputs: Object.fromEntries(s.state.patch.inputs.map((inp, i) => [String(inp.in), wob(-26, i)])), groups, group_sources: groups, stems,
      mixes: Object.fromEntries(s.state.musicians.filter((m) => m.joined).map((m, i) => [m.id, [wob(-16, i), wob(-17, i + 1)] as [number, number]])),
      limiter_gr: Object.fromEntries(s.state.musicians.map((m) => [m.id, 0])),
    });
  }, 66);
  root.render(<App backend={fake.backend} initialPage={page} />);
} else {
  root.render(<DeskGate core={createCore({ app: "desk" })} initialPage={page} />);
}
