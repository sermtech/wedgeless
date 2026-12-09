// The sections pane (PLAN-PLAYER section 6): what plays now in one line, where jumps land, one big button per section
// that queues the jump, one repeat control, and the stage lock. Digits 1-9 jump to the first nine sections, R repeats
// and N goes to the next song, but only outside fields, dialogs and menus (D11: nothing on the keyboard stops the song).

import { useContext, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { JumpAt, RepeatMode, TransportMode } from "../core/protocol";
import { sectionStyle } from "../core/section-style";
import { blockForSection, formatTime, playheadMoves, playheadPosition } from "../core/waveform";
import { useSectionLengths, useSectionSpans } from "./section-lengths";
import { Icon, NavCtx, Toggle, dialogOpen, menuOpen, useCmd, useDesk } from "./ui";

const STATE_WORDS: Record<TransportMode, string> = {
  stopped: "Stopped", count_in: "Counting in", playing: "Playing", looping: "Looping", vamping: "Vamping", click: "Click",
};
export { STATE_WORDS };

// the words after "Jump at", short enough that the bottom row holds them beside the stage lock and the Click
const LANDING: [JumpAt, string][] = [["bar", "next bar"], ["section_end", "section end"], ["beat", "next beat"], ["now", "now"]];
const REPEAT: [RepeatMode, string][] = [["off", "Go on"], ["once", "Again once"], ["keep", "Keep repeating"]];
const LANDING_KEY = "wedgeless.jumpsAt"; // the landing survives a reload: it is a habit, not a per-song choice
const readLanding = (): JumpAt => {
  const v = localStorage.getItem(LANDING_KEY);
  return LANDING.some(([id]) => id === v) ? (v as JumpAt) : "bar";
};

/** how many rows the launcher takes: one while every tile keeps a readable width, never more than three */
const rowsFor = (n: number) => (n <= 8 ? 1 : n <= 30 ? 2 : 3);

export function SectionsPane({ queue }: { queue?: ReactNode }) {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const nav = useContext(NavCtx);
  const t = state.transport;
  const [jumpAt, setJumpAt] = useState<JumpAt>(readLanding);
  // the click's tempo: the ready song's until the desk changes it (CORE-API 11, 2026-11-30 player phase 3)
  const [bpm, setBpm] = useState<number | null>(null);
  const taps = useRef<number[]>([]);
  const songs = snap.catalog.songs;
  const playing = t.state !== "stopped";
  const click = t.state === "click";
  const song = songs.find((s) => s.id === (t.song_id ?? state.setlist.items[state.setlist.index ?? -1]?.song_id));
  const sections = song?.sections ?? [];
  // an item that plays an arrangement: its blocks in order are the buttons (CORE-API 11, 2026-11-30 player phase 5)
  const item = state.setlist.items[(playing ? t.index : state.setlist.index) ?? -1];
  const arr = item?.arrangement_id ? song?.arrangements?.find((a) => a.id === item.arrangement_id) ?? null : null;
  const secOf = (id: string) => sections.find((s) => s.id === id);
  // how long each button's section is: a block's own length in an arrangement, else what the strip has loaded
  const lengths = useSectionLengths(song?.id);
  const blockLen = new Map((arr?.blocks ?? []).map((b) => [b.id, b.length_samples]));
  const lenOf = (id: string): number | undefined => (arr ? blockLen.get(id) : lengths?.get(id));
  const rows = arr
    ? arr.blocks.map((b, i) => ({ id: b.id, section_id: b.section_id, label: secOf(b.section_id)?.label ?? "Section", kind: secOf(b.section_id)?.kind ?? "custom" as const, n: i }))
    : sections.map((s, i) => ({ id: s.id, section_id: s.id, label: s.label, kind: s.kind, n: i }));
  const tempo = bpm ?? song?.bpm ?? 120;
  useEffect(() => { if (!click) setBpm(null); }, [click]);
  const label = (id: string | null) => sections.find((s) => s.id === id)?.label ?? id ?? "";
  // a jump already queued: pressing that section again would only replace it with the same thing. In an arrangement a jump
  // names a block, so the queue's section is read as the block it lands on.
  const queuedJump = t.queue.find((e) => e.type === "jump");
  const queuedSection = queuedJump?.type === "jump" ? queuedJump.section_id : null;
  const queuedBlock = arr && queuedSection !== null ? blockForSection(rows, queuedSection, t.block?.index ?? -1) : null;
  const queued = (id: string) => (arr ? id === queuedBlock : id === queuedSection);
  const jump = (id: string) => { if (!queued(id)) void cmd(() => (arr ? api.jumpBlock(id, jumpAt) : api.jump(id, jumpAt))); };
  // a bpm of exactly 120 on a song with no sections is the importer's guess, not a fact
  const showBpm = !(sections.length === 0 && song?.bpm === 120);
  const nowRow = arr && t.block ? rows.find((r) => r.id === t.block!.id) : null;
  const where = click ? "Click at " + tempo + " bpm"
    : arr ? (playing && nowRow ? "Now: " + nowRow.label : song ? (playing ? "Before the first block" : "Ready to play") : "No song is loaded")
    : t.section_id ? "Now: " + label(t.section_id) : song ? (playing ? "Before the first section" : "Ready to play") : "No song is loaded";
  const at = playing && t.bar !== null ? ", bar " + t.bar + (t.beat ? ", beat " + t.beat : "") : "";
  // the click's tempo: minus or plus one, or what the last taps average (nothing else speaks for it)
  const setTempo = (next: number) => {
    const v = Math.min(300, Math.max(20, next));
    setBpm(v);
    void cmd(() => api.setClick(true, v));
  };
  const tapTempo = () => {
    const now = Date.now();
    taps.current = [...taps.current.filter((at0) => now - at0 < 3000), now];
    if (taps.current.length < 2) return;
    const spans = taps.current.slice(1).map((at0, i) => at0 - taps.current[i]!);
    setTempo(Math.round(60000 / (spans.reduce((a, b) => a + b, 0) / spans.length)));
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      if (dialogOpen() || menuOpen()) return;
      const el = (e.target as HTMLElement | null) ?? document.activeElement;
      // a level that was just dragged keeps the focus but takes no digits: 1-9 still jump
      if (el instanceof HTMLElement && el.closest("input:not([type=range]), select, textarea, [contenteditable=true]")) return;
      const digit = Number(e.key);
      if (Number.isInteger(digit) && digit >= 1 && digit <= 9 && playing && rows[digit - 1]) {
        e.preventDefault();
        jump(rows[digit - 1]!.id);
      } else if ((e.key === "r" || e.key === "R") && playing) {
        e.preventDefault();
        void cmd(() => api.repeat(t.repeat?.mode === "keep" ? "off" : "keep"));
      } else if (e.key === "n" || e.key === "N") {
        e.preventDefault();
        void cmd(() => api.nextItem());
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  // how far the playing section has come, inside its own tile: written to the element between transport pushes
  // (a transform, as the playhead), for a recording only - a block of an arrangement has no place in the song's time
  const spans = useSectionSpans(song?.id);
  const prog = useRef<HTMLElement | null>(null);
  const nowSpan = !arr && t.section_id ? spans?.get(t.section_id) : undefined;
  const from = nowSpan?.start ?? 0;
  const to = nowSpan?.end ?? 0;
  useEffect(() => {
    if (to <= from) return;
    const at0 = performance.now();
    const place = () => {
      const at = playheadPosition(t.position, performance.now() - at0);
      if (prog.current) prog.current.style.transform = "scaleX(" + Math.min(1, Math.max(0, (at - from) / (to - from))) + ")";
    };
    place();
    if (!playheadMoves(t)) return;
    let id = requestAnimationFrame(function tick() { place(); id = requestAnimationFrame(tick); });
    return () => cancelAnimationFrame(id);
  }, [t, from, to]);
  const rowCount = rowsFor(rows.length);
  const mode: RepeatMode = t.repeat?.mode ?? "off";
  // a repeat needs a song playing: the sentence that says so rides on the control, so the sections keep their room
  const repeatTip = rows.length > 0 && !playing ? "A repeat starts when a song plays." : undefined;
  return (
    <section className="pane p-sections" aria-label="Transport">
      {/* said once in words for a screen reader and for the stories; the transport row above shows the same in figures */}
      <div className={"nowhead" + (click ? " clicking" : "")}>
        <div className="nowtop">
          <p className={"tstate " + t.state} data-testid="transport-state" data-state={t.state}>
            <span className="dot" />{t.waiting ? "Loading" : STATE_WORDS[t.state]}{song ? " - " + song.title : ""}
          </p>
          {song && <p className="meta">{[song.key ? "Key " + song.key : "", showBpm ? song.bpm + " bpm" : "", arr ? arr.name : ""].filter(Boolean).join(" · ")}</p>}
        </div>
        <p className="note nowline" title={where + at}>{where}{at}{t.by && playing ? " (started by " + t.by + ")" : ""}</p>
      </div>
      <div className="lzbar">
        {queue}
        <div className="lzopts">
          {click ? (
            <div className="clickrow" role="group" aria-label="Click tempo">
              <button onClick={tapTempo}>Tap tempo</button>
              <button onClick={() => setTempo(tempo - 1)}>-1 bpm</button>
              <button onClick={() => setTempo(tempo + 1)}>+1 bpm</button>
              <button onClick={() => void cmd(() => api.setClick(false))}>Stop the click</button>
            </div>
          ) : (
          <fieldset className="repeat" title={repeatTip} aria-description={repeatTip}>
            <legend>At the end of this section</legend>
            {/* beside the legend, on its line: the three buttons never move when a repeat starts or its pass changes */}
            {t.repeat && <p className="note now">Repeating {label(t.repeat.section_id)} - pass {t.repeat.passes}</p>}
            {rows.length === 0 && <p className="note">A repeat needs sections.</p>}
            <div className="segrow">
              {REPEAT.map(([id, word]) => (
                <label key={id} className="chk">
                  <input type="radio" name="repeat" value={id} checked={mode === id} disabled={!playing || rows.length === 0}
                    onChange={() => void cmd(() => api.repeat(id))} />
                  <span>{word}</span>
                </label>
              ))}
            </div>
          </fieldset>
          )}
          <div className="row lockrow">
            <Toggle on={state.stage_locked} label="Stage lock" aria={state.stage_locked ? "Stage is locked: only this desk runs playback" : "Stage lock: stop phones and pedals from running playback"} onChange={(on) => void cmd(() => api.setStageLock(on))} />
            {t.state === "stopped" && <button className="sm" title="Start the click at the ready song's tempo" onClick={() => void cmd(() => api.setClick(true, song?.bpm ?? 120))}>Click</button>}
            <label className="fld jland" title="When a press on a section jumps">Jump at
              <select aria-label="Jump at" value={jumpAt} onChange={(e) => { const v = e.target.value as JumpAt; setJumpAt(v); localStorage.setItem(LANDING_KEY, v); }}>
                {LANDING.map(([id, word]) => <option key={id} value={id}>{word}</option>)}
              </select>
            </label>
          </div>
        </div>
      </div>
      <ul className="sections" aria-label="Sections" data-rows={rowCount} style={{ "--cols": Math.max(1, Math.ceil(rows.length / rowCount)) } as React.CSSProperties}>
        {rows.map((r) => {
          const next = queued(r.id);
          const current = arr ? t.block?.id === r.id : t.section_id === r.id;
          const repeats = !!t.repeat && t.repeat.section_id === r.section_id && (!arr || current);
          return (
            <li key={r.id} className={"sec" + (current ? " now" : "") + (next ? " next" : "")}>
              <button className={"k-" + r.kind} disabled={!playing} aria-label={"Jump to " + r.label} aria-current={current ? "true" : undefined}
                onClick={(e) => { e.currentTarget.blur(); jump(r.id); }}>
                <span className="stitle"><span className="full">{r.label}</span><span className="short" aria-hidden="true" data-word={sectionStyle(r.kind).short(r.label) || r.label.slice(0, 3)} /></span>
                {lenOf(r.id) !== undefined && <em className="slen" aria-hidden="true">{formatTime(lenOf(r.id)!)}</em>}
                {repeats && <i className="srep" aria-hidden="true"><Icon n="loop" /></i>}
                {r.n < 9 && <small aria-hidden="true">{r.n + 1}</small>}
                {next && <b className="secnext">NEXT</b>}
                {current && nowSpan && <i className="sprog" aria-hidden="true" ref={(el) => { prog.current = el; }} />}
              </button>
            </li>
          );
        })}
        {song && rows.length === 0 && (
          <li className="empty"><span>No sections yet</span><button className="sm" onClick={() => nav.go("library")}>Mark sections</button></li>
        )}
        {!song && <li className="empty"><span>No song is loaded. Choose a setlist under Plan, in the Setlist pane.</span></li>}
      </ul>
    </section>
  );
}
