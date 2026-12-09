import { createRoot } from "react-dom/client";
import { App } from "./App";
import { createFakeSession } from "./fake";
import { createCore } from "../core/core";
import { createPhoneSession } from "./session";
import "../tokens.css";
import "./phone.css";

const q = new URLSearchParams(location.search);
const root = createRoot(document.getElementById("root")!);
if (q.get("mock") === "1" || q.get("mock") === "leader") {
  // ?arr=short: the sample queue's first song plays an arrangement (CORE-API 11, 2026-11-30 player phase 5)
  // ?wait=3000: every start waits that many ms for its audio (CORE-API 11, 2026-11-30)
  const fake = createFakeSession({ role: q.get("mock") === "leader" ? "leader" : "musician", arrangement: q.get("arr") ?? undefined, waitMs: Number(q.get("wait")) });
  // the sample page only: its session is in reach of the console and of the screenshot scripts (states, long names)
  (globalThis as { wlFake?: unknown }).wlFake = fake;
  root.render(<App session={fake} />);
} else {
  root.render(<App session={createPhoneSession(createCore({ app: "phone" }))} />);
}
