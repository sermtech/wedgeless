// Message the band from the desk (CORE-API 11, "2026-11-27 Sunday wave 3"): one short text to one phone or to every
// joined one. A message is not stage control, so the stage lock never stops it. Below the box: what this dialog sent,
// and "Seen by <name>" as each phone answers with message_seen.

import { useContext, useEffect, useState } from "react";
import type { MessageSeenPush } from "../core/protocol";
import { BackendCtx, Dialog, Field, Icon, useCmd, useDesk } from "./ui";

/** the texts an engineer sends far more often than anything else */
export const READY = ["Chorus again", "Watch me", "Last time", "Check your earbuds"];
/** message.send takes 1 to 80 characters (CORE-API 5.2) */
export const MAX_CHARS = 80;

interface Sent { id: string; to: string[]; seen: string[] }

/** the desk's "Message the band" dialog */
export function MessageDialog({ onClose }: { onClose: () => void }) {
  const { api, state } = useDesk();
  const cmd = useCmd();
  const backend = useContext(BackendCtx);
  const [to, setTo] = useState("everyone");
  const [text, setText] = useState("");
  const [sent, setSent] = useState<Sent[]>([]);
  // a phone that has shown a message answers on this desk's own socket
  useEffect(() => backend?.onMessageSeen((m: MessageSeenPush) => setSent((cur) =>
    cur.map((s) => (s.id === m.message_id && !s.seen.includes(m.musician_id) ? { ...s, seen: [...s.seen, m.musician_id] } : s)))), [backend]);
  const nameOf = (id: string) => state.musicians.find((m) => m.id === id)?.name ?? id;
  const send = () => {
    const t = text.trim();
    if (!t) return;
    void cmd(async () => {
      const r = await api.sendMessage(to === "everyone" ? null : to, t);
      setSent((cur) => [...cur, { id: r.message_id, to: r.to, seen: [] }]);
      setText("");
    });
  };
  return (
    <Dialog label="Message the band" title="Message the band" onCancel={onClose}>
      <Field label="To">
        <select aria-label="To" autoFocus value={to} onChange={(e) => setTo(e.target.value)}>
          <option value="everyone">Everyone</option>
          {state.musicians.map((m) => <option key={m.id} value={m.id}>{m.name}</option>)}
        </select>
      </Field>
      <div className="msgready" role="group" aria-label="Ready-made messages">
        {READY.map((t) => (
          <button key={t} type="button" aria-pressed={text === t} onClick={() => setText(t)}>{t}</button>
        ))}
      </div>
      <Field label="Your message">
        <input aria-label="Your message" maxLength={MAX_CHARS} placeholder="A few words: 80 characters at most" value={text}
          onChange={(e) => setText(e.target.value.slice(0, MAX_CHARS))} onKeyDown={(e) => { if (e.key === "Enter") send(); }} />
      </Field>
      <div className="msgfoot">
        <span className="note">{text.trim().length} of {MAX_CHARS} characters</span>
        <button className="primary" disabled={!text.trim()} onClick={send}><Icon n="phone" />Send</button>
        <button onClick={onClose}>Done</button>
      </div>
      {sent.length > 0 && (
        <ul className="msgs" aria-label="Messages sent">
          {sent.map((s) => (
            <li key={s.id}>
              <b>Sent to {s.to.length > 0 ? s.to.map(nameOf).join(", ") : "no phone listening"}</b>
              {s.seen.map((id) => <span key={id} className="seen">Seen by {nameOf(id)}</span>)}
            </li>
          ))}
        </ul>
      )}
    </Dialog>
  );
}
