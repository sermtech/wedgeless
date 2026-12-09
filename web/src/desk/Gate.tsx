// The desk's entry: connects, and when the server does not give this page the engineer role (another computer, or
// the Vite dev proxy: CORE-API section 2) asks for the engineer PIN before the desk opens.

import { useEffect, useState } from "react";
import { App } from "./App";
import { createDeskBackend, errorInfo } from "./backend";
import type { DeskBackend } from "./backend";
import type { Core } from "../core/types";

type Phase = { kind: "connecting" } | { kind: "pin" } | { kind: "ready"; backend: DeskBackend } | { kind: "failed"; message: string };

const PIN_TEXT: Record<string, string> = {
  pin_wrong: "Wrong PIN. Try again.",
  pin_locked: "Too many wrong PINs from this computer. Wait 5 minutes, or open the desk on the sound PC.",
  pin_not_set: "No engineer PIN is set yet. Set one on the sound PC, on the Musicians page.",
};

export function DeskGate({ core, initialPage }: { core: Core; initialPage?: string }) {
  const [phase, setPhase] = useState<Phase>({ kind: "connecting" });
  const [pin, setPin] = useState("");
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const start = async () => {
    const backend = await createDeskBackend(core);
    setPhase({ kind: "ready", backend });
  };
  useEffect(() => {
    let live = true;
    core.open().then(
      (w) => {
        if (!live) return;
        if (w.role === "engineer") start().catch((e) => live && setPhase({ kind: "failed", message: errorInfo(e).message }));
        else setPhase({ kind: "pin" });
      },
      (e: unknown) => live && setPhase({ kind: "failed", message: errorInfo(e).message }),
    );
    return () => { live = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [core]);

  if (phase.kind === "ready") return <App backend={phase.backend} initialPage={initialPage} />;
  if (phase.kind === "failed") return <div className="gate"><p className="card" role="alert">{phase.message}</p></div>;
  if (phase.kind === "connecting") return <div className="gate"><p className="sub">Connecting to the engine...</p></div>;

  const submit = async () => {
    setBusy(true);
    setMsg(null);
    try {
      const w = await core.pin("engineer", pin);
      if (w.role !== "engineer") setMsg("That PIN did not give the engineer role.");
      else await start();
    } catch (e) {
      const { code, message } = errorInfo(e);
      setMsg(PIN_TEXT[code] ?? message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="gate"><form className="card" aria-label="Engineer PIN" onSubmit={(e) => { e.preventDefault(); void submit(); }}>
      <h2>Engineer PIN</h2>
      <p className="sub">This page was not opened on the sound PC, so the desk needs the engineer PIN (six digits). No PIN yet? Set one on the sound PC, on the Musicians page.</p>
      <label className="field">PIN <input type="password" inputMode="numeric" maxLength={6} autoFocus autoComplete="off" value={pin} onChange={(e) => setPin(e.target.value)} /></label>
      <button type="submit" className="primary" disabled={busy || !/^[0-9]{6}$/.test(pin)}>Open the desk</button>
      {msg && <p role="alert" className="err">{msg}</p>}
    </form></div>
  );
}
