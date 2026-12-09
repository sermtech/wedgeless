// The leader's player (docs/PLAN-PLAYER.md section 6, direction B): one fixed screen, no page scroll. Top to bottom, in
// the page and on the screen: the now card with Play or the endings right under it, the waveform, a queue strip that is
// always there, where a jump lands, the sections grid (it scrolls inside itself) and the bar [Repeat] [Next: ...] [More].
// Everything the leader needs rarely (setlist, message, house levels, 5 s seeks) lives in the More sheet; on a tablet it
// sits in a pane of its own.
// A song change keeps the old grid for a second without taps, so a finger never lands on the new song's sections.

import { useEffect, useRef, useState } from "react";
import type { JumpAt, QueueEntry, RepeatMode, SetlistItem } from "../core/protocol";
import { sectionStyle } from "../core/section-style";
import { SAMPLE_RATE, blockForSection, blockSpans, formatTime, placeBlocks, sectionSpans } from "../core/waveform";
import { MessageSheet } from "./Messages";
import type { NoteContext, SongInfo } from "./session";
import { Fader, HoldButton, Icon, Note, SampleTag, Sheet, useNote, useSession, useView } from "./ui";
import { WaveStrip } from "./WaveStrip";

const STATE_WORDS: Record<string, string> = {
  stopped: "Stopped", count_in: "Counting in", playing: "Playing", looping: "Looping a section", vamping: "Vamping", click: "Click",
};
/** where a section press lands: a habit of this phone, kept across a reload (default: the next bar) */
const LANDING_KEY = "wedgeless.phoneJumpsAt";
const LANDING: [JumpAt, string][] = [["bar", "At the next bar"], ["section_end", "At the section end"]];
const REPEAT: [RepeatMode, string, string][] = [
  ["off", "Go on", "Plays through to the next section"],
  ["once", "Again once", "One more pass of this section, then on"],
  ["keep", "Keep repeating", "Stays here until you change it"],
];
/** the width and height from which the leader gets two panes (PLAN-PLAYER section 6) */
const TABLET = "(min-width:700px) and (min-height:480px)";
/** the pad's twelve keys, as their WAVs are named (CORE-API 11, 2026-11-30 player phase 4) */
const PAD_KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];
/** after Play (or Fade tracks out) is tapped here, what takes its place does not answer for this long: a double tap on Play
 * is not a fade, and a double tap on the fade does not undo it */
const SETTLE_MS = 600;
/** the seconds a transition has left, rounded up: the phone counts 4 s, 3 s, ... as the desk does */
const secsLeft = (ms: number) => Math.max(1, Math.ceil(ms / 1000));
/** what waits after a setlist item, in the desk's one chip: "Waits", "Crossfades 5 s" (CORE-API 11, player phase 3) */
const transitionWord = (it: SetlistItem): string => {
  const secs = String((it.transition_ms ?? 5000) / 1000);
  return it.transition === "auto_next" ? "Plays on"
    : it.transition === "crossfade" ? "Crossfades " + secs + " s"
    : it.transition === "overlap" ? "Overlaps " + secs + " s"
    : it.transition === "click_on" ? "Click goes on"
    : "Waits";
};

const readLanding = (): JumpAt => {
  try { return globalThis.localStorage?.getItem(LANDING_KEY) === "section_end" ? "section_end" : "bar"; } catch { return "bar"; }
};
const keepLanding = (at: JumpAt) => {
  try { globalThis.localStorage?.setItem(LANDING_KEY, at); } catch { /* private mode: the choice lives in this screen */ }
};

/** true from 700 px wide and 480 px tall, both ways: the layout with the setlist always visible */
function useTablet(): boolean {
  const ask = () => typeof globalThis.matchMedia === "function" && globalThis.matchMedia(TABLET).matches;
  const [wide, setWide] = useState(ask);
  useEffect(() => {
    if (typeof globalThis.matchMedia !== "function") return;
    const m = globalThis.matchMedia(TABLET);
    const on = () => setWide(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return wide;
}

/** a press that a double tap must not repeat: the second press inside SETTLE_MS does nothing */
function useOnce(): (f: () => void) => void {
  const at = useRef(0);
  return (f) => { const now = Date.now(); if (now - at.current < SETTLE_MS) return; at.current = now; f(); };
}

/** when a queued entry happens, in words: 1 is the next bar, 0 is inside this bar, null says nothing */
const when = (bars: number | null) =>
  bars === null ? "" : bars === 0 ? " in this bar" : bars === 1 ? " at the next bar" : " in " + bars + " bars";

export function Leader({ onMix }: { onMix?: () => void }) {
  const s = useSession();
  const v = useView();
  const { note, run } = useNote();
  const tablet = useTablet();
  const [sheet, setSheet] = useState<"none" | "next" | "stop" | "repeat" | "more" | "queue">("none");
  const [messaging, setMessaging] = useState(false);
  const [jumpAt, setJumpAt] = useState<JumpAt>(readLanding);
  const t = v.transport;
  const items = v.setlist.items;
  const playing = t.state !== "stopped";
  const click = t.state === "click";
  const running = t.state === "playing" || t.state === "looping" || t.state === "vamping";
  const tr = t.transition ?? null;
  const song = v.songs[t.song_id ?? items[v.setlist.index ?? -1]?.song_id ?? ""];
  const sections = song?.sections ?? [];
  const labelOf = (id?: string | null) => sections.find((x) => x.id === id)?.label ?? id ?? "the section";
  const songOf = (id?: string) => (id ? v.songs[id]?.title ?? id : "the song");

  // the grid a tap lands on: after a song change it stays for a moment, without taps, so a finger never hits the new song
  const liveId = song?.id ?? null;
  const [shownId, setShownId] = useState<string | null>(liveId);
  const frozen = shownId !== null && liveId !== null && shownId !== liveId;
  useEffect(() => {
    if (shownId === liveId) return;
    // nothing is on screen to protect yet: take the song at once
    if (shownId === null || liveId === null) { setShownId(liveId); return; }
    const id = setTimeout(() => setShownId(liveId), 1000);
    return () => clearTimeout(id);
  }, [shownId, liveId]);
  const shown = shownId ? v.songs[shownId] : undefined;
  const gridSections = shown?.sections ?? [];
  // an item that plays an arrangement: the grid is its blocks, in order, and the same section may appear twice
  // (CORE-API 11, 2026-11-30 player phase 5)
  // the row of the setlist the grid belongs to: the one that plays, else the one chosen, and only then the first row
  // that holds this song (the same song may stand twice in a setlist, once as an arrangement)
  const rowOf = (songId: string) => {
    const now = t.item_id ? items.find((x) => x.id === t.item_id) : undefined;
    if (now?.song_id === songId) return now;
    const chosen = items[v.setlist.index ?? -1];
    if (chosen?.song_id === songId) return chosen;
    return items.find((x) => x.song_id === songId);
  };
  const arrangementOf = (songId: string) => {
    const it = rowOf(songId);
    return it?.arrangement_id ? (v.songs[it.song_id]?.arrangements ?? []).find((a) => a.id === it.arrangement_id) ?? null : null;
  };
  const shownArr = shown ? arrangementOf(shown.id) : null;
  const secSpans = sectionSpans(gridSections);
  const spanOf = (sectionId: string) => { const sp = secSpans.find((x) => x.id === sectionId); return sp ? { start: sp.start_sample, end: sp.end_sample } : null; };
  const lenOf = (sectionId: string) => { const sp = spanOf(sectionId); return sp ? sp.end - sp.start : null; };
  const gridRows = shownArr
    ? shownArr.blocks.map((b, i) => {
      const sec = gridSections.find((x) => x.id === b.section_id);
      return { id: b.id, section_id: b.section_id, n: i, kind: sec?.kind ?? "custom" as const, label: sec?.label ?? "Section", len: lenOf(b.section_id) };
    })
    : gridSections.map((x, i) => ({ id: x.id, section_id: x.id, n: i, kind: x.kind, label: x.label, len: lenOf(x.id) }));
  const queuedJump = t.queue.find((e) => e.type === "jump");
  const queuedSection = queuedJump?.type === "jump" ? queuedJump.section_id : null;
  const queuedRow = shownArr && queuedSection !== null ? blockForSection(gridRows, queuedSection, t.block?.index ?? -1) : queuedSection;

  // the engine's news: no transport push for a second freezes the playhead and says so
  const [stale, setStale] = useState(false);
  const firstPush = useRef(true);
  useEffect(() => {
    if (firstPush.current) { firstPush.current = false; return; }
    setStale(false);
    const id = setTimeout(() => setStale(true), 1000);
    return () => clearTimeout(id);
  }, [t]);

  // while playing, setlist.select and next/prev only set the NEXT item
  const nextIdx = playing && v.setlist.index !== null && v.setlist.index !== t.index ? v.setlist.index : (t.index ?? -1) + 1;
  const nextItem = items[nextIdx];
  const nextTitle = nextItem ? songOf(nextItem.song_id) : null;
  const setlistId = v.setlist.id;
  const nextWhy = !items.length ? "No setlist is loaded." : nextIdx >= items.length ? "This is the last song in the setlist." : null;
  const prevWhy = !items.length ? "No setlist is loaded." : (v.setlist.index ?? 0) <= 0 ? "This is the first song in the setlist." : null;
  const playWhy = !setlistId && !t.song_id ? "Load a setlist first." : null;
  const noSections = !sections.length;
  const repeatWhy = noSections ? "This song has no sections yet." : !running ? "A repeat starts when a song plays." : null;
  const rep = t.repeat;
  const repeatWord = rep ? (rep.mode === "keep" ? "Repeating - pass " + rep.passes : "Again once - pass " + rep.passes) : "Repeat";
  const fading = t.queue.some((e) => e.type === "fade_out");
  // a bpm of exactly 120 on a song with no sections is the importer's guess, not a fact
  const showBpm = !(sections.length === 0 && song?.bpm === 120);
  const queued = (id: string) => id === queuedRow;
  const jump = (id: string) => { if (running && !frozen && !queued(id)) run(shownArr ? s.leader.jumpBlock(id, jumpAt) : s.leader.jump(id, jumpAt)); };
  const land = (at: JumpAt) => { setJumpAt(at); keepLanding(at); };
  const nowSong: SongInfo | undefined = shown ?? song;

  // the click's tempo: the song's until this phone taps or names another (CORE-API 11, 2026-11-30 player phase 3)
  const [bpm, setBpm] = useState<number | null>(null);
  const taps = useRef<number[]>([]);
  const tempo = bpm ?? song?.bpm ?? 120;
  useEffect(() => { if (!click) setBpm(null); }, [click]);
  const tapTempo = () => {
    const now = Date.now();
    taps.current = [...taps.current.filter((at) => now - at < 3000), now];
    if (taps.current.length < 2) return;
    const spans = taps.current.slice(1).map((at, i) => at - taps.current[i]!);
    const v = Math.min(300, Math.max(20, Math.round(60000 / (spans.reduce((a, b) => a + b, 0) / spans.length))));
    setBpm(v);
    run(s.leader.setClick(true, v));
  };

  // Play and the endings share one place: the second tap of a double tap on Play must not fade or stop the song it started
  const playedAt = useRef(0);
  const play = () => { playedAt.current = Date.now(); run(s.leader.play(), "play"); };
  const ending = (f: () => void) => () => { if (Date.now() - playedAt.current > SETTLE_MS) f(); };
  // the same for Fade tracks out, whose place "Bring tracks back" takes: a double tap fades, it does not fade and undo
  const fadeOut = () => { playedAt.current = Date.now(); run(s.leader.stop("fade")); };

  // one line for the now card: a running transition names itself, the click its tempo
  const stateLine = tr
    ? (tr.kind === "crossfade" ? "Crossfading to " : "Overlapping with ") + songOf(t.song_id ?? undefined) + " - " + secsLeft(tr.ms_left) + " s"
    : (t.waiting ? "Loading" : STATE_WORDS[t.state] ?? t.state) + (click ? " at " + tempo + " bpm" : "")
      + (playing && !click && t.bar !== null ? " - bar " + t.bar : "") + (playing && t.section_id ? " - " + labelOf(t.section_id) : "");


  // the row that plays, the one after it, and how far the playhead is inside it: the big clock, the bar in the now card
  // and the bar in the playing tile are written from the waveform's one frame loop, through refs (no render per frame)
  const curRow = playing && !frozen && shown?.id === song?.id
    ? gridRows.find((x) => (shownArr ? t.block?.id === x.id : t.section_id === x.id)) : undefined;
  const queuedLabel = queuedRow !== null ? gridRows.find((x) => x.id === queuedRow)?.label : undefined;
  const afterRow = curRow ? gridRows[curRow.n + 1] : gridRows[0];
  const thenWord = !gridRows.length ? "" : rep ? "Then " + (curRow?.label ?? "this section") + " again"
    : queuedLabel ? "Then " + queuedLabel
    : !playing ? (afterRow ? "Starts with " + afterRow.label : "")
    : afterRow ? "Then " + afterRow.label : "Then the end";
  const clockEl = useRef<HTMLElement>(null);
  const totalEl = useRef<HTMLElement>(null);
  const nowBar = useRef<HTMLElement>(null);
  const tileBar = useRef<HTMLElement>(null);
  // where the playing row starts and ends, in the samples the strip counts in (song time, or arrangement time)
  const curSpan = useRef<{ start: number; end: number } | null>(null);
  const arrLayout = shownArr && shown
    ? placeBlocks(blockSpans({ sections: secSpans }, shownArr.blocks)
      .map((sp) => ({ id: sp.id, section_id: sp.section_id, length_samples: sp.length_samples })))
    : null;
  const arrLen = arrLayout ? t.arr_length ?? arrLayout.length_samples : 0;
  const curBlock = arrLayout && curRow ? arrLayout.blocks.find((b) => b.id === curRow.id) : undefined;
  curSpan.current = !curRow ? null
    : arrLayout ? (curBlock ? { start: curBlock.start * arrLen, end: curBlock.end * arrLen } : null)
    : spanOf(curRow.section_id);
  const onFrame = (at: number, len: number) => {
    const now = formatTime(at);
    if (clockEl.current && clockEl.current.textContent !== now) clockEl.current.textContent = now;
    const total = "/ " + formatTime(len);
    if (totalEl.current && totalEl.current.textContent !== total) totalEl.current.textContent = total;
    const sp = curSpan.current;
    const f = sp ? Math.min(1, Math.max(0, (at - sp.start) / (sp.end - sp.start))) : 0;
    const tf = "scaleX(" + f.toFixed(4) + ")";
    if (nowBar.current && nowBar.current.style.transform !== tf) nowBar.current.style.transform = tf;
    if (tileBar.current && tileBar.current.style.transform !== tf) tileBar.current.style.transform = tf;
  };
  const kindCls = curRow ? sectionStyle(curRow.kind).cls : "";
  return (
    <div className={"leader2" + (playing ? " live" : "")}>
      <div className="lgrid">
        <div className="lmain">
          <div className="c-now">
            <div className={"nowcard lnow " + t.state}>
              <p className="lstate"><span className="ldot" />{stateLine}</p>
              <div className="lnowmain">
                <div className="lnowtitle">
                  <h2 className={"t" + ((song?.title.length ?? 0) > 22 ? " long" : "")}>{song?.title ?? "No song"}</h2>
                  <p className="sub">{song
                    ? [song.key ? "Key " + song.key : "", showBpm ? song.bpm + " bpm" : ""].filter(Boolean).join(" - ")
                    : playWhy ?? "No setlist is loaded."}</p>
                </div>
                {/* the big clock: the strip's own time says the same to a screen reader */}
                {song && <div className="lclock" aria-hidden="true"><b ref={clockEl}>0:00</b><span ref={totalEl}>/ 0:00</span></div>}
              </div>
              {/* the section that plays, how far it is, and what comes after it; its words are drawn from the label so the
                  state line above stays the one place that says them to a reader */}
              {/* a song with no sections keeps the line's height: the endings below never move over a song change */}
              <div className={"lnowsec " + kindCls + (curRow && !curSpan.current ? " nospan" : "") + (gridRows.length === 0 ? " none" : "")} aria-hidden="true">
                <b className="lnsname" data-label={curRow?.label ?? (playing ? "Between sections" : "Ready")} />
                <span className="lnsbar"><i ref={nowBar} /></span>
                <span className="lnsnext" data-label={thenWord} />
              </div>
            </div>
          </div>

          {/* Play and the endings share this one row, at the now card: what stops sound is never beside what is pressed often
              (PLAN-PLAYER section 6), and its place and height never change, so nothing moves at a start */}
          <div className="c-ends">
            {click ? (
              <div className="lends three">
                {/* nothing plays to stop, so Play takes the place of the endings: it starts the next song, at the
                    click's next bar line (CORE-API 11, 2026-11-30 player phase 3) */}
                <button className="go" onClick={play}><Icon n="play" />Play</button>
                <button onClick={ending(() => run(s.leader.setClick(false)))}>Stop the click</button>
                <button onClick={tapTempo}>Tap tempo</button>
              </div>
            ) : playing ? (
              <div className="lends">
                <button className={fading ? "back" : undefined} onClick={ending(() => { if (fading) run(s.leader.unfade()); else fadeOut(); })}>{fading ? "Bring tracks back" : "Fade tracks out"}</button>
                <button onClick={ending(() => setSheet("stop"))}>Stop...</button>
              </div>
            ) : (
              <button className="lplay" aria-disabled={playWhy !== null || undefined}
                onClick={() => { if (!playWhy) play(); }}><Icon n="play" />Play</button>
            )}
          </div>

          {/* a refusal is said over the waveform for as long as it stands: no button moves because of it */}
          <div className="c-strip">{song && <WaveStrip run={run} skip stale={stale} onFrame={onFrame} />}<Note text={note} /></div>

          <div className="c-queue">
            <QueueLine queue={t.queue} labelOf={labelOf} songOf={songOf} onCancel={(id) => run(s.leader.cancelQueued(id))}
              onUnfade={() => run(s.leader.unfade())} onMore={() => setSheet("queue")}
              hint={gridRows.length > 0 && !running ? "Play the song, then a tap jumps there " + (jumpAt === "bar" ? "at the next bar" : "at the section end") + "." : null} />
          </div>

        </div>

        <div className="lside-a">
          <div className="c-land">
            {onMix && <button className="lmix" onClick={onMix}>My mix</button>}
            <div className="lland" role="radiogroup" aria-label="Jumps land">
              {LANDING.map(([id, word]) => (
                <button key={id} role="radio" aria-checked={jumpAt === id} onClick={() => land(id)}>{word}</button>
              ))}
            </div>
            {/* over the landing, which says nothing while the stage is locked: the notice moves nothing */}
            {v.stage_locked && <div className="llock" role="status"><Icon n="lock" /><span>The engineer has locked stage control. Your buttons will not work until it is unlocked.</span></div>}
          </div>
          <div className="c-sections">
            {/* the freeze's one word, over the grid: it moves nothing, and it goes with the old grid */}
            {frozen && <p className="lgridlabel">Now: {nowSong?.title ?? "No song"}</p>}
            {gridRows.length === 0 ? (
              <p className="lno sec" role="status">No sections yet - the engineer adds them on the desk</p>
            ) : (
              <div className="lsecwrap">
                <div className={"lsec" + (gridRows.length >= 15 ? " many" : gridRows.length > 8 ? " three" : "")} role="group" aria-label="Sections"
                  style={{ "--rows3": Math.ceil(gridRows.length / 3) } as React.CSSProperties}>
                  {gridRows.map((x) => {
                    const cur = curRow?.id === x.id;
                    const next = queued(x.id);
                    return (
                      <button key={x.id} className={"lsecbtn " + sectionStyle(x.kind).cls + (cur ? " now" : "") + (next ? " next" : "")}
                        aria-label={"Jump to " + x.label} aria-current={cur || undefined} aria-disabled={!running || frozen || undefined}
                        onClick={() => jump(x.id)}>
                        <span className="lsb">{gridRows.length >= 15 ? sectionStyle(x.kind).short(x.label) : x.label}</span>
                        {x.len !== null && <span className="lslen">{formatTime(x.len)}</span>}
                        {next && <span className="lnext">NEXT</span>}
                        {cur && <span className="lsprog"><i ref={tileBar} /></span>}
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        </div>

        <div className="lmain lmain-b">
          <div className="c-bar lbar">
            <button className={"lbtn repeat" + (rep ? " on" : "")} onClick={() => setSheet("repeat")}>
              <b>{repeatWord}</b><small>{noSections ? "No sections" : "At the end"}</small>
            </button>
            <button className="lbtn next" aria-disabled={nextWhy !== null || !!tr || undefined} title={nextWhy ?? undefined}
              onClick={() => { if (!nextWhy && !tr) setSheet("next"); }}>
              <b>{nextTitle ? "Next: " + nextTitle : nextWhy}</b>
            </button>
            {!tablet && <button className="lbtn more" onClick={() => setSheet("more")}>More</button>}
          </div>
        </div>

        {tablet && (
          <div className="c-side">
            <Extras run={run} onMessage={() => setMessaging(true)} nextWhy={nextWhy} prevWhy={prevWhy} />
          </div>
        )}
      </div>

      {sheet === "next" && (
        <Sheet title="Next song" onClose={() => setSheet("none")}>
          <p className="goline"><b>{nextTitle ?? "No next song"}</b></p>
          <HoldButton className="gobtn" disabled={!!tr || !nextItem} onGo={() => { setSheet("none"); run(s.leader.goNext()); }}>Go now</HoldButton>
          <p className="hint">Hold for half a second.</p>
          <button className="btn alt" onClick={() => setSheet("more")}>Choose another song</button>
        </Sheet>
      )}

      {sheet === "stop" && (
        <Sheet title="Stop" onClose={() => setSheet("none")}>
          <div className="stack">
            <button className="btn alt" onClick={() => { setSheet("none"); run(s.leader.stop("bar")); }}>Stop at the bar</button>
            <button className="btn alt" onClick={() => { setSheet("none"); run(s.leader.stop("section_end")); }}>Stop at section end</button>
          </div>
          <div className="gap24" />
          <button className="btn alt danger" onClick={() => { setSheet("none"); run(s.leader.stop("now")); }}>Stop now</button>
        </Sheet>
      )}

      {sheet === "repeat" && (
        <Sheet title="At the end of this section" onClose={() => setSheet("none")}>
          <div role="radiogroup" aria-label="At the end of this section">
            {REPEAT.map(([id, word, why]) => (
              <button key={id} className="srow" role="radio" aria-checked={(rep?.mode ?? "off") === id}
                aria-disabled={repeatWhy !== null || undefined}
                onClick={() => { if (!repeatWhy) { setSheet("none"); run(s.leader.repeat(id)); } }}>
                <span><b>{word}</b><span className="d">{why}</span></span><span className="rdo" />
              </button>
            ))}
          </div>
          {repeatWhy && <p className="hint" role="status">{repeatWhy}</p>}
          {rep && <p className="hint">Repeating {labelOf(rep.section_id)} - pass {rep.passes}</p>}
        </Sheet>
      )}

      {sheet === "queue" && (
        <Sheet title="Queued" onClose={() => setSheet("none")}>
          {t.queue.length === 0 ? <p>Nothing queued</p> : (
            <ul className="lqlist">
              {t.queue.map((e) => (
                <li key={e.id}>
                  <span>{queueText(e, labelOf, songOf)}{e.by ? " - " + e.by : ""}</span>
                  {e.type === "fade_out"
                    ? <button className="btn alt" onClick={() => run(s.leader.unfade())}>Bring tracks back</button>
                    : <button className="btn alt" onClick={() => run(s.leader.cancelQueued(e.id))}>Cancel</button>}
                </li>
              ))}
            </ul>
          )}
        </Sheet>
      )}

      {sheet === "more" && (
        <Sheet title="More" full onClose={() => setSheet("none")}>
          <Extras run={run} onMessage={() => { setSheet("none"); setMessaging(true); }} nextWhy={nextWhy} prevWhy={prevWhy} />
        </Sheet>
      )}
      {messaging && <MessageSheet onClose={() => setMessaging(false)} />}
    </div>
  );
}

/** a queued action in words */
const queueText = (e: QueueEntry, labelOf: (id?: string | null) => string, songOf: (id?: string) => string): string =>
  e.type === "jump" ? "Jump to " + labelOf(e.section_id) + when(e.bars_left)
    : e.type === "stop" ? "Stop" + when(e.bars_left)
    : e.type === "next_item" ? "Next: " + songOf(e.song_id) + " when this song ends"
    : e.type === "go_next" ? "Crossfade to " + songOf(e.song_id)
    : "Fading out the tracks";

/** the queue strip: 48 px, always there; the latest press, and +N that opens all of them, each with its Cancel */
function QueueLine({ queue, labelOf, songOf, onCancel, onUnfade, onMore, hint }: {
  queue: QueueEntry[];
  labelOf: (id?: string | null) => string;
  songOf: (id?: string) => string;
  onCancel: (id: number) => void;
  onUnfade: () => void;
  onMore: () => void;
  /** what a tap on a section needs first, while nothing plays */
  hint: string | null;
}) {
  const words = (e: QueueEntry) => queueText(e, labelOf, songOf);
  // the latest press first (the queue is in the order things happen; the last one is the news)
  const sorted = [...queue].sort((a, b) => b.id - a.id);
  const top = sorted[0];
  const more = sorted.length - 1;
  return (
    <div className={"lqueue" + (top ? " some" : "")} role="group" aria-label="Queue">
      {!top ? <p className="qidle"><span className="qempty">Nothing queued</span>{hint && <> <span className="qhint">{hint}</span></>}</p> : (
        <>
          <span className="qtext">{words(top)}{top.by ? " - " + top.by : ""}</span>
          {more > 0 && <button className="qmore" aria-label={more + " more queued"} onClick={onMore}>+{more}</button>}
          {top.type === "fade_out"
            ? <button className="qbtn" onClick={onUnfade}>Bring tracks back</button>
            : <button className="qbtn" onClick={() => onCancel(top.id)}>Cancel</button>}
        </>
      )}
    </div>
  );
}

/** what the leader needs less often: the setlist, the message to the band, the house levels, the 5 s seeks (More sheet,
 * or the right pane on a tablet) */
function Extras({ run, onMessage, nextWhy, prevWhy }: {
  run: (p: Promise<unknown>, ctx?: NoteContext) => void;
  onMessage: () => void;
  nextWhy: string | null;
  prevWhy: string | null;
}) {
  const s = useSession();
  const v = useView();
  const t = v.transport;
  // a double tap on Next song or Previous moves one song, not two
  const onceNext = useOnce();
  const oncePrev = useOnce();
  const playingNow = t.state !== "stopped";
  const items = v.setlist.items;
  const setlistId = v.setlist.id;
  const nextIdx = playingNow && v.setlist.index !== null && v.setlist.index !== t.index ? v.setlist.index : (t.index ?? -1) + 1;
  // a crossfade to another song runs now: nothing else may start one (CORE-API 11, 2026-11-30 player phase 3)
  const tr = t.transition ?? null;
  const canGo = (t.state === "playing" || t.state === "looping" || t.state === "vamping") && !tr;
  const pad = v.pad;
  const song = v.songs[t.song_id ?? items[v.setlist.index ?? -1]?.song_id ?? ""];
  const len = song?.length_samples ?? song?.sections.at(-1)?.end_sample ?? 0;
  // an item that plays an arrangement seeks in arrangement time (CORE-API 11, 2026-11-30 player phase 5)
  const item = items[t.index ?? v.setlist.index ?? -1];
  const arr = item?.arrangement_id ? (v.songs[item.song_id]?.arrangements ?? []).find((a) => a.id === item.arrangement_id) : undefined;
  const seek = (by: number) => {
    if (!playingNow) return;
    if (arr) { run(s.leader.seekArr(Math.max(0, (t.arr_position ?? 0) + by * SAMPLE_RATE))); return; }
    const at = Math.max(0, t.position + by * SAMPLE_RATE);
    run(s.leader.seek(len > 0 ? Math.min(len, at) : at));
  };
  return (
    <div className="lx">
      <h3 className="sec">Setlist</h3>
      <div className="two">
        <button className="btn alt" aria-disabled={prevWhy !== null || undefined}
          onClick={() => { if (!prevWhy) oncePrev(() => run(s.leader.prevItem())); }}><Icon n="prev" />Previous</button>
        <button className="btn alt" aria-disabled={nextWhy !== null || undefined}
          onClick={() => { if (!nextWhy) onceNext(() => run(s.leader.nextItem())); }}><Icon n="next" />Next song</button>
      </div>
      {(prevWhy || nextWhy) && <p className="hint" role="status">{nextWhy ?? prevWhy}</p>}
      {!setlistId && v.setlists.map((l) => (
        <button key={l.id} className="btn alt load" onClick={() => run(s.leader.selectSetlistItem(l.id, 0))}>Load {l.name}</button>
      ))}
      <ol className="setlist">
        {items.map((it, i) => {
          const sg = v.songs[it.song_id];
          const title = sg?.title ?? it.song_id;
          const isNow = i === t.index;
          const isNext = i === nextIdx && !isNow;
          // a guessed 120 bpm on a song with no sections is not shown (PLAN-PLAYER section 6)
          const bpm = sg?.bpm && !(sg.sections.length === 0 && sg.bpm === 120) ? String(sg.bpm) : "";
          return (
            <li key={it.id ?? i}>
              {/* the row is chosen by its own id: the list may have changed since it was drawn */}
              <button className={"name" + (isNext ? " isnext" : "")} aria-current={isNow || undefined} disabled={!setlistId}
                onClick={() => { if (setlistId) run(it.id ? s.leader.selectSetlistItemById(setlistId, it.id) : s.leader.selectSetlistItem(setlistId, i)); }}>
                <span className="num">{i + 1}</span>
                <span className="ttl"><span className="n">{title}</span>{it.notes && <span className="r">{it.notes}</span>}</span>
                <span className="kb">{sg?.key && <span className="key">{sg.key}</span>}{bpm && <span className="bpm">{bpm}</span>}</span>
                <span className="ist"><span className={"st" + (isNow ? " now" : "")}>{isNow ? "Now" : isNext ? "Next" : ""}</span><span className="trchip">{transitionWord(it)}</span></span>
              </button>
              {isNext && playingNow && (
                <HoldButton className="gobtn gonext" disabled={!canGo} onGo={() => run(s.leader.goNext())}>Go to {title} now</HoldButton>
              )}
            </li>
          );
        })}
      </ol>
      <button className="btn alt msg" onClick={onMessage}><Icon n="phones" />Message the band</button>

      <h3 className="sec">Track house levels<SampleTag show={v.sample} /></h3>
      <div className="group"><div className="gbody">
        {v.groups.map((g) => {
          const muted = !!v.group_mutes[g.id];
          return (
            <div className="crow" key={g.id}>
              <div className="c1">
                <div className="nm"><b>{g.name}</b><span>{g.db === null ? "off" : g.db.toFixed(1) + " dB"}</span></div>
                <button className="mute word" aria-pressed={muted} aria-label={"House mute " + g.name}
                  onClick={() => run(s.leader.setGroupMute(g.id, !muted))}><Icon n="mute" /><span>House mute</span></button>
              </div>
              <Fader label={g.name + " house level"} value={g.db} min={-60} max={6} onChange={(db) => run(s.leader.setGroupLevel(g.id, db))} />
            </div>
          );
        })}
      </div></div>

      {pad && (
        <>
          <h3 className="sec">Pad</h3>
          <div className="padx" role="group" aria-label="Pad">
            <button className="srow" role="switch" aria-checked={pad.on} aria-label="Pad on or off"
              onClick={() => run(s.leader.setPad({ on: !pad.on }))}>
              <span><b>Pad</b><span className="d">{pad.on ? "On" : "Off"}</span></span><span className="sw" />
            </button>
            {(v.pads ?? []).length === 0
              ? <p className="hint">No pad sounds yet. Put folders of WAV files in the library's pads folder.</p>
              : <>
                <label className="f" htmlFor="pad-sound">Pad sound</label>
                <select id="pad-sound" className="txt" value={pad.pad_id ?? ""} onChange={(e) => run(s.leader.setPad({ padId: e.target.value }))}>
                  {(v.pads ?? []).map((p) => <option key={p.id} value={p.id}>{p.id}</option>)}
                </select>
                <label className="f" htmlFor="pad-key">Pad key</label>
                <select id="pad-key" className="txt" value={pad.key} onChange={(e) => run(s.leader.setPad({ key: e.target.value }))}>
                  <option value="follow">Follows the song</option>
                  {PAD_KEYS.map((k) => <option key={k} value={k}>{k}</option>)}
                </select>
                <p className="hint">{pad.now_key ? "Sounds in " + pad.now_key : "The song has no key yet"}</p>
                <div className="padlv"><b>Level</b><span>{pad.db === null ? "off" : (pad.db > 0 ? "+" : "") + pad.db + " dB"}</span></div>
                <Fader label="Pad level" value={pad.db} min={-40} max={0} onChange={(db) => run(s.leader.setPad({ db }))} />
              </>}
            {pad.problem && <p className="hint" role="status">{pad.problem}</p>}
          </div>
        </>
      )}

      <h3 className="sec">The song</h3>
      <div className="two">
        <button className="btn alt" aria-label="-5 s" aria-disabled={!playingNow || undefined} onClick={() => seek(-5)}>-5 s</button>
        <button className="btn alt" aria-label="+5 s" aria-disabled={!playingNow || undefined} onClick={() => seek(5)}>+5 s</button>
      </div>
      {!playingNow && <p className="hint">Seek works while a song plays</p>}
    </div>
  );
}
