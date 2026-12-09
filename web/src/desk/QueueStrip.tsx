// The queue strip under the transport (PLAN-PLAYER section 6): every queued action in words, with who pressed it, and
// Cancel; a fade out says so and offers "Bring tracks back" instead (CORE-API 11 transport.queue and unfade); while a
// transition runs it counts it down, and a go_next entry says what it will crossfade to (player phase 3).
// Two places that never move: what happens in this song on the left, the next song on the right; in each one the Cancel
// stands first (by CSS), so the words may grow and shrink ("in 12 bars", "at the next bar") without moving it under the pointer.

import type { QueueEntry } from "../core/protocol";
import { queueWords } from "./queue-words";
import { useCmd, useDesk } from "./ui";

/** the seconds a transition has left, rounded up: the strip counts 4 s, 3 s, ... */
const secsLeft = (ms: number) => Math.max(1, Math.ceil(ms / 1000));
/** an entry about the next song; the rest are about the song that plays */
const isNext = (e: QueueEntry) => e.type === "next_item" || e.type === "go_next";

export function QueueStrip() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const t = state.transport;
  const kindOf = (id: string) => snap.catalog.songs.find((s) => s.id === t.song_id)?.sections.find((s) => s.id === id)?.kind ?? "custom";
  const sectionOf = (id: string) => snap.catalog.songs.find((s) => s.id === t.song_id)?.sections.find((s) => s.id === id)?.label ?? id;
  const songOf = (id: string) => snap.catalog.songs.find((s) => s.id === id)?.title ?? id;
  const tr = t.transition ?? null;
  const entry = (e: QueueEntry) => {
    const text = queueWords(e, sectionOf, songOf);
    return (
      <li key={e.id} className={"qent" + (isNext(e) ? " qsong" : "")}>
        {/* a jump carries its section's colour, as the timeline and the section's button do */}
        {e.type === "jump" && <i className={"qsw k-" + kindOf(e.section_id)} aria-hidden="true" />}
        <span className="qtext" title={text}>{text}{e.by ? " - " + e.by : ""}</span>
        {e.type === "fade_out"
          ? <button className="sm" onClick={() => void cmd(() => api.unfade())}>Bring tracks back</button>
          : <button className="sm" onClick={() => void cmd(() => api.cancelQueued(e.id))}>Cancel</button>}
      </li>
    );
  };
  return (
    <div className={"queue" + (t.queue.length > 0 || tr ? " some" : "")} role="group" aria-label="Queue">
      {tr && <span className="qtr" role="status">{tr.kind === "crossfade" ? "Crossfading to " : "Overlapping with "}{songOf(t.song_id ?? "")} - {secsLeft(tr.ms_left)} s</span>}
      {t.queue.length === 0
        ? !tr && <span className="qempty">Nothing queued</span>
        : <ul className="qlist">{t.queue.map(entry)}</ul>}
    </div>
  );
}
