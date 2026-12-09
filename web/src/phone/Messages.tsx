// Messages on the phone (CORE-API 11, "2026-11-27 Sunday wave 3"): a message from the engineer or the leader shows over
// the top of the screen for 5 s without moving anything on the page (faders stay where they are), and the leader can
// send one from the Leader tab with the same choices the desk offers.

import { useEffect, useState } from "react";
import type { PhoneMessage } from "../core/protocol";
import { errorText } from "./session";
import { Icon, Sheet, useSession, useView } from "./ui";

/** how long a message stays on the screen (a tap closes it sooner) */
export const SHOW_MS = 5000;
/** message.send takes 1 to 80 characters (CORE-API 5.2) */
export const MAX_CHARS = 80;
const READY = ["Chorus again", "Watch me", "Last time", "Check your earbuds"];

/** the message over the top of this phone's screen */
export function MessagePop() {
  const s = useSession();
  const [msg, setMsg] = useState<PhoneMessage | null>(null);
  useEffect(() => s.onMessage((m) => {
    setMsg(m); // a second message replaces the first
    void s.messageSeen(m.message_id).catch(() => {}); // it is on the screen now
  }), [s]);
  useEffect(() => {
    if (!msg) return;
    const t = setTimeout(() => setMsg(null), SHOW_MS);
    return () => clearTimeout(t);
  }, [msg]);
  if (!msg) return null;
  return (
    <div className="msgpop" role="status" onClick={() => setMsg(null)}>
      <b className="mtxt">{msg.text}</b>
      <span className="mfrom">from {msg.from}</span>
    </div>
  );
}

/** the leader's own way to message the band: the same choices as the desk's dialog, as a sheet */
export function MessageSheet({ onClose }: { onClose: () => void }) {
  const s = useSession();
  const v = useView();
  const [to, setTo] = useState("everyone");
  const [text, setText] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const send = () => {
    const t = text.trim();
    if (!t) return;
    s.leader.sendMessage(to === "everyone" ? null : to, t).then(() => { setText(""); onClose(); },
      (e: unknown) => setErr(errorText(e)));
  };
  return (
    <Sheet title="Message the band" onClose={onClose}>
      <label className="f" htmlFor="msg-to">To</label>
      <select id="msg-to" className="txt" value={to} onChange={(e) => setTo(e.target.value)}>
        <option value="everyone">Everyone</option>
        {v.musicians.map((m) => <option key={m.id} value={m.id}>{m.name}</option>)}
      </select>
      <div className="msgready" role="group" aria-label="Ready-made messages">
        {READY.map((t) => (
          <button key={t} type="button" aria-pressed={text === t} onClick={() => setText(t)}>{t}</button>
        ))}
      </div>
      <label className="f" htmlFor="msg-text">Your message</label>
      <input id="msg-text" className="txt" maxLength={MAX_CHARS} placeholder="A few words: 80 characters at most" value={text}
        onChange={(e) => setText(e.target.value.slice(0, MAX_CHARS))} />
      {err && <p className="err" role="alert">{err}</p>}
      <button className="btn" disabled={!text.trim()} onClick={send}><Icon n="phones" />Send</button>
    </Sheet>
  );
}
