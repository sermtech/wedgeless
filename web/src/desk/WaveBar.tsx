// The waveform transport: a full-width strip under the top bar on every page (CORE-API section 11, 2026-11-27).
// Play and stop from anywhere, skip 5 s, play the next song, the time, and the current song's waveform with its sections:
// each section's own row of labels sits above the bars, and each label jumps there (as the Playback page does), so the
// engineer never leaves the strip. While a song plays, a click on a section's area or label queues a jump to it at the
// next bar and a click outside every section does nothing: seeking is the -5 s and +5 s buttons only (PLAN-PLAYER D5).
// While stopped a click cues the song from that section. Stop stops at the end of the bar, so a wrong press costs a bar;
// the other two endings wait in Other stops, never beside Play. The first thing the queue will do (transport.queue) is
// shown in the leader's phone's own words. Every control keeps its place whatever the transport does: Play and Play next
// song at the left, the three endings in a place of their own (drawn faint while nothing plays), the time at the right.
// So a double-click on Play can never land on an ending, and nothing moves under a pointer when the leader presses Play.
// On Playback the strip takes two rows (PLAN-PLAYER section 6): the transport, then the waveform across the page.

import { useContext, useEffect, useMemo, useRef, useState } from "react";
import type { MouseEvent, PointerEvent as ReactPointerEvent } from "react";
import type { Region } from "../core/waveform";
import type { Song, Waveform } from "../core/protocol";
import { longLabel, sectionStyle } from "../core/section-style";
import { SAMPLE_RATE, arrangementPeaks, barSpan, blockSpans, formatTime, placeBlocks, playheadMoves, playheadPosition, regionAt, regions } from "../core/waveform";
import type { SectionSpan } from "../core/waveform";
import { STATE_WORDS } from "./Playback";
import { queueWords } from "./queue-words";
import { publishLengths } from "./section-lengths";
import { Icon, Menu, NavCtx, useCmd, useDesk } from "./ui";

/** what one song id costs once: its peaks, the sample spans of its sections and the song itself (its bar grid) */
interface Loaded { wave: Waveform; sections: SectionSpan[]; song: Song }
/** a section or, while an arrangement plays, a block of it: `link` is the section its loop names */
type Area = Region & { link: string };

/** a failed waveform is tried again after this long, and at most that often (the engine works it out on the first ask) */
const RETRY_MS = 15_000;

const SKIP_SAMPLES = 5 * SAMPLE_RATE;

/** the bars' drawing area: the path's viewBox is one unit per bar and this many units tall */
const BAR_H = 255;

/** the ruler under the bars: a mark every 15 s, 30 s or 1 min, so a song of any length carries at most about ten */
function rulerMarks(lenSamples: number): { at: number; word: string }[] {
  const secs = lenSamples / SAMPLE_RATE;
  if (!(secs > 0)) return [];
  const step = secs <= 150 ? 15 : secs <= 330 ? 30 : secs <= 660 ? 60 : 120;
  const marks: { at: number; word: string }[] = [];
  for (let s = step; s < secs - step / 3; s += step) marks.push({ at: s / secs, word: formatTime(s * SAMPLE_RATE) });
  return marks;
}

/** the three endings, in the order they sit in the strip: the gentle one first, the menu with "Stop now" last */
const ENDINGS = ["Fade tracks out", "Stop at the bar", "Other stops"] as const;

/** the peaks as one path of bars, each mirrored around the middle of the strip: the played ones drawn again brighter */
function barsPath(peaks: number[], from = 0, to = peaks.length): string {
  let d = "";
  for (let i = from; i < to; i++) {
    const b = barSpan(peaks[i]!, BAR_H);
    d += "M" + i + " " + b.top + "h1v" + b.height + "h-1z";
  }
  return d;
}

/** how far the timeline is stretched while it follows the playhead */
const ZOOM = 3;
const ZOOM_KEY = "wedgeless.timelineZoom"; // fit or follow survives a reload: a habit of the desk, not of a song

export function WaveBar() {
  const { api, state, snap } = useDesk();
  const nav = useContext(NavCtx);
  const cmd = useCmd();
  const t = state.transport;
  const playing = t.state !== "stopped";
  // only the click runs: nothing plays to stop or fade, and Play starts the next song at the click's next bar line
  // (CORE-API 11, 2026-11-30 player phase 3), so it takes the place Stop has while a song runs
  const running = playing && t.state !== "click";
  const songId = t.song_id ?? state.setlist.items[state.setlist.index ?? -1]?.song_id ?? null;
  const catalogSong = snap.catalog.songs.find((s) => s.id === songId);
  const cache = useRef(new Map<string, Loaded>());
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [phase, setPhase] = useState<"idle" | "loading" | "failed">("idle");
  const [stopping, setStopping] = useState(false); // the stop choices are open
  const [attempt, setAttempt] = useState(0);
  // when the waveform of a song was last asked for, so a failure is not asked again sooner than RETRY_MS
  const askedAt = useRef(new Map<string, number>());
  const track = useRef<HTMLDivElement>(null);
  const head = useRef<HTMLDivElement>(null);
  const stops = useRef<HTMLDivElement>(null);
  // the Other stops menu closes on a press anywhere else, as any menu does
  useEffect(() => {
    if (!stopping) return;
    const away = (e: PointerEvent) => { if (!stops.current?.contains(e.target as Node)) setStopping(false); };
    window.addEventListener("pointerdown", away);
    return () => window.removeEventListener("pointerdown", away);
  }, [stopping]);
  useEffect(() => { if (!running) setStopping(false); }, [running]); // a menu left open does not come back with the next song
  const played = useRef<SVGSVGElement>(null);
  const clock = useRef<HTMLElement>(null);
  // the time left, the time on the playhead and the layer that moves while the timeline follows the playhead
  const remain = useRef<HTMLElement>(null);
  const flag = useRef<HTMLElement>(null);
  const inner = useRef<HTMLDivElement>(null);
  const hover = useRef<HTMLDivElement>(null);
  const shift = useRef(0); // how far the stretched layer is moved, as a part of its own width
  const [zoom, setZoom] = useState<"fit" | "follow">(() => (localStorage.getItem(ZOOM_KEY) === "follow" ? "follow" : "fit"));
  const pickZoom = (z: "fit" | "follow") => { setZoom(z); localStorage.setItem(ZOOM_KEY, z); };
  const follows = zoom === "follow" && nav.page === "playback";
  // seek and waveform are new on LeaderApi; the desk's core always carries both (api-impl.ts, mock.ts)
  const seek = api.seek!;
  const seekArr = api.seekArr!;
  const waveform = api.waveform!;
  const getSong = api.getSong;
  // the setlist's next song: the playing one's next while a song runs, else the ready one's
  const items = state.setlist.items;
  const itemIndex = playing ? t.index : state.setlist.index;
  const hasNext = items.length > 0 && (itemIndex ?? -1) + 1 < items.length;
  // its title rides on the button that goes there: while a song plays, a song chosen in the setlist is the next one
  const nextIndex = playing && state.setlist.index !== null && state.setlist.index !== t.index ? state.setlist.index : (itemIndex ?? -1) + 1;
  const nextSong = snap.catalog.songs.find((s) => s.id === items[nextIndex]?.song_id);
  // an item that plays an arrangement shows the arrangement instead of the recording (CORE-API 11, 2026-11-30 phase 5)
  const arrId = items[itemIndex ?? -1]?.arrangement_id ?? null;
  const arr = arrId ? catalogSong?.arrangements?.find((a) => a.id === arrId) ?? null : null;
  const arrSpans = useMemo(() => (arr && loaded ? blockSpans(loaded.song, arr.blocks) : []), [arr, loaded]);
  const arrLayout = arrSpans.length > 0 ? placeBlocks(arrSpans.map((sp) => ({ id: sp.id, section_id: sp.section_id, length_samples: sp.length_samples }))) : null;
  const peaks = useMemo(() => (arrSpans.length > 0 && loaded ? arrangementPeaks(loaded.wave, arrSpans) : loaded?.wave.peaks ?? []), [arrSpans, loaded]);
  const len = arrLayout ? t.arr_length ?? arrLayout.length_samples : loaded?.wave.length_samples ?? catalogSong?.length_samples ?? 0;
  const headAt = arrLayout ? t.arr_position ?? 0 : t.position;
  // the first thing the queue will do (the old `pending` is unread), and the section on repeat: the loop's, which may
  // be a later one, else the playing one (CORE-API 11, 2026-11-30: transport.queue and repeat)
  const q = t.queue[0] ?? null;
  const loopedId = t.state !== "looping" ? null : t.repeat?.section_id ?? t.section_id;
  // the song's bars, drawn twice: once plain, once in the played colour and shown up to the playhead only

  const areas: Area[] = arrLayout && catalogSong
    ? arrLayout.blocks.map((b) => {
      const sec = catalogSong.sections.find((s) => s.id === b.section_id);
      return { id: b.id, link: b.section_id, kind: sec?.kind ?? "custom", label: sec?.label ?? "Section", start: b.start, end: b.end,
        current: t.block?.id === b.id, looped: loopedId !== null && loopedId === b.section_id };
    })
    : loaded ? regions(loaded.sections, len, t.section_id, loopedId).map((r) => ({ ...r, link: r.id })) : [];
  // the section labels for a queued jump, as the leader's phone names them, and the songs of a queued next
  const sectionLabel = (id: string) => catalogSong?.sections.find((s) => s.id === id)?.label ?? id;
  const songLabel = (id: string) => snap.catalog.songs.find((s) => s.id === id)?.title ?? id;

  useEffect(() => {
    if (!songId) { setLoaded(null); setPhase("idle"); return; }
    const hit = cache.current.get(songId);
    if (hit) { setLoaded(hit); setPhase("idle"); return; }
    // a failure is not kept: wait for the rest of RETRY_MS (a timer, or the song shown again), then ask once more
    const wait = RETRY_MS - (Date.now() - (askedAt.current.get(songId) ?? -RETRY_MS));
    if (wait > 0) {
      const id = setTimeout(() => setAttempt((n) => n + 1), wait);
      return () => clearTimeout(id);
    }
    askedAt.current.set(songId, Date.now());
    let live = true;
    setLoaded(null);
    setPhase("loading");
    void cmd(async () => {
      const [wave, song] = await Promise.all([waveform(songId), getSong(songId)]);
      return { wave, song, sections: song.sections.map((s) => ({ id: s.id, kind: s.kind, label: s.label, start_sample: s.start_sample, end_sample: s.end_sample })) };
    }).then((l) => {
      if (!live) return;
      if (!l) { setPhase("failed"); setAttempt((n) => n + 1); return; }
      cache.current.set(songId, l);
      publishLengths(songId, l.sections);
      setPhase("idle");
      setLoaded(l);
    });
    return () => { live = false; };
  }, [songId, attempt, waveform, getSong, cmd]);

  // the playhead and the time run between transport pushes: the pushed position plus the wall clock since it, and from the
  // pushed position again at every push (a new `t`), also one that repeats the position
  const pushed = useRef({ position: headAt, at: 0 });
  useEffect(() => {
    pushed.current = { position: headAt, at: performance.now() };
    const place = () => {
      const at = playheadPosition(pushed.current.position, performance.now() - pushed.current.at);
      const f = len > 0 ? Math.min(1, at / len) : 0;
      if (head.current) head.current.style.transform = "translateX(" + f * 100 + "%)"; // moves the layer, lays out nothing
      if (played.current) played.current.style.clipPath = "inset(0 " + (100 - f * 100) + "% 0 0)";
      const time = formatTime(at);
      if (clock.current && clock.current.textContent !== time) clock.current.textContent = time;
      if (flag.current && flag.current.textContent !== time) flag.current.textContent = time;
      const left = "-" + formatTime(Math.max(0, len - at));
      if (remain.current && remain.current.textContent !== left) remain.current.textContent = left;
      // following: the playhead stays in the middle and the song moves under it (a transform, nothing is laid out)
      shift.current = follows ? Math.min(1 - 1 / ZOOM, Math.max(0, f - 0.5 / ZOOM)) : 0;
      if (inner.current) inner.current.style.transform = follows ? "translateX(" + -shift.current * 100 + "%)" : "";
      if (head.current) head.current.classList.toggle("flip", f > 0.9);
    };
    place();
    if (!playheadMoves(t)) return;
    let id = requestAnimationFrame(function tick() { place(); id = requestAnimationFrame(tick); });
    return () => cancelAnimationFrame(id);
  }, [t, headAt, len, follows]);

  /** 5 s back or on: through the arrangement while one plays (transport.seek takes one of the two) */
  const jump = (by: number) => void cmd(() => {
    if (arrLayout) return seekArr(Math.min(len, Math.max(0, (t.arr_position ?? 0) + by)));
    return seek(Math.min(len, Math.max(0, t.position + by)));
  });
  // one press: the next song is chosen and, if nothing runs, played (its own count-in plays); while a song runs,
  // the press only queues it, as the Playback page's "Next song" does
  const playNext = () => void cmd(async () => { await api.nextItem(); if (!playing) await api.play(); });
  /** where in the song a pointer is: the part of the strip, read through the stretch and the shift while it follows */
  const fractionAt = (clientX: number, box: DOMRect) => {
    const part = Math.min(1, Math.max(0, (clientX - box.left) / box.width));
    return follows ? shift.current + part / ZOOM : part;
  };
  /** the hover line: where a click would go, and what it would do there, before the press */
  const hoverAt = (e: ReactPointerEvent<HTMLDivElement>) => {
    const el = hover.current;
    const box = track.current?.getBoundingClientRect();
    if (!el || !box || box.width <= 0 || len <= 0 || e.pointerType === "touch") return;
    const f = fractionAt(e.clientX, box);
    const area = regionAt(areas, f);
    const word = playing ? (area ? "Jump to " + area.label + " at the next bar" : "") : area ? "Start from " + area.label : "Start from the beginning";
    el.style.transform = "translateX(" + f * 100 + "%)";
    el.dataset.word = word + (word ? "  " : "") + formatTime(f * len);
    el.classList.toggle("flip", f - shift.current > (follows ? 0.7 / ZOOM : 0.7));
    el.classList.add("on");
  };
  const hoverOff = () => hover.current?.classList.remove("on");
  const click = (e: MouseEvent<HTMLDivElement>) => {
    const box = track.current?.getBoundingClientRect();
    if (!songId || !box || box.width <= 0 || len <= 0) return;
    const area = regionAt(areas, fractionAt(e.clientX, box));
    // while a song plays a section's area queues a jump to it, as its label does; outside every section nothing happens
    if (playing) { if (area) void cmd(() => (arrLayout ? api.jumpBlock(area.id, "bar") : api.jump(area.id, "bar"))); return; }
    void cmd(() => (area ? api.cue(songId, (area as Area).link) : api.cue(songId)));
  };

  /** a press on the strip does not keep the focus: Space must not press the button that took the other one's place. The
   * second half of a double-click is not a second press */
  const press = (f: () => void) => (e: MouseEvent<HTMLButtonElement>) => { e.currentTarget.blur(); if (e.detail < 2) f(); };
  // with nothing loaded Play is drawn quiet and still answers: the refusal says what to do first
  const canPlay = !!songId || items.length > 0 || t.state === "click";
  // the section that plays, with its kind's colour, beside the state: the one line read from across the room
  const nowArea = playing ? areas.find((a) => a.current) ?? null : null;
  const marks = useMemo(() => rulerMarks(len), [len]);
  // the section a queued jump lands on wears the queue's ring here too (a recording only: a block's id is not a section's)
  const queuedId = !arrLayout && q?.type === "jump" ? q.section_id : null;
  const lenOf = (a: Area) => formatTime(Math.max(0, a.end - a.start) * len);
  // the bars, one path for each section in its kind's hue (grey outside every section): drawn twice, dim for what is
  // to come and bright up to the playhead
  const areaKey = areas.map((a) => a.start + ":" + a.end + ":" + a.kind).join("|");
  const segs = useMemo(() => {
    const n = peaks.length;
    const out: { d: string; cls: string }[] = [];
    if (n === 0) return out;
    let at = 0;
    for (const a of [...areas].sort((x, y) => x.start - y.start)) {
      const from = Math.max(at, Math.round(a.start * n));
      const to = Math.min(n, Math.round(a.end * n));
      if (from > at) out.push({ d: barsPath(peaks, at, from), cls: "" });
      if (to > from) { out.push({ d: barsPath(peaks, from, to), cls: sectionStyle(a.kind).cls }); at = to; }
    }
    if (at < n) out.push({ d: barsPath(peaks, at, n), cls: "" });
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [peaks, areaKey]);
  // the figures of the transport row: the key and the tempo the song really has (never a guessed 120), the bar and beat
  const showBpm = !!catalogSong && !(catalogSong.sections.length === 0 && catalogSong.bpm === 120);
  const tempoWord = t.state === "click" ? String(t.click?.bpm ?? "") : showBpm ? String(catalogSong!.bpm) : "";
  const barWord = playing && t.bar !== null ? t.bar + (t.beat ? "." + t.beat : "") : "";
  const repeatWord = t.repeat ? (t.repeat.mode === "once" ? "Once" : "On") + " x" + t.repeat.passes : "Off";

  return (
    <div className={"wavebar" + (nav.page === "playback" ? " tall" : "")} role="group" aria-label="Playback now">
      <div className="wgo">
        {running
          ? <span className={"mbtn wlive " + t.state} aria-hidden="true"><Icon n="live" /><i data-word={t.waiting ? "Loading" : STATE_WORDS[t.state]} /></span>
          : <button className={"mbtn go" + (canPlay ? "" : " idle")} aria-label="Play the song" title={canPlay ? undefined : "Load a setlist first"} onClick={press(() => void cmd(() => api.play()))}><Icon n="play" />Play</button>}
        {hasNext && <button className="mbtn wnext" aria-label="Play next song" title={running ? "Queues the next song: it starts when this one ends" : "Starts the next song of the setlist"} onClick={press(playNext)}>
          <span className="wnl"><Icon n="next" />{running ? "Next song" : "Play next song"}</span>
          {/* drawn from the attribute: the title stays one text on the page (the setlist's), for a reader and for a search */}
          {nextSong && <span className="wnt" aria-hidden="true" data-word={nextSong.title} />}
        </button>}
      </div>
      <div className="wmain">
        <div className="wline">
          {songId
            ? <><b className={(catalogSong?.title ?? songId).length > 24 ? "long" : undefined} title={catalogSong?.title ?? songId}>{catalogSong?.title ?? songId}</b><small>{t.waiting ? "Loading" : STATE_WORDS[t.state]}{arr ? " - " + arr.name : ""}{playing && t.bar !== null ? ", bar " + t.bar : ""}</small>
              {nowArea && <span className={"wnowsec " + sectionStyle(nowArea.kind).cls} aria-hidden="true" data-word={nowArea.label} />}</>
            : <><span className="wnosong">No song loaded</span>{nav.page !== "playback" && <button className="sm" onClick={() => nav.go("playback")}>Load a setlist</button>}</>}
          {q && <span className="wpend" role="status" data-testid="wavebar-pending">{queueWords(q, sectionLabel, songLabel)}{q.by ? ", pressed by " + q.by : ""}</span>}
        </div>
        {songId ? (
          <div className={"wtrack" + (follows ? " zoomed" : "")} role="group" aria-label={"Waveform of " + (catalogSong?.title ?? songId)} data-testid="wavebar-wave" ref={track}
            onClick={click} onPointerMove={hoverAt} onPointerLeave={hoverOff}>
            <div className="wzoom" ref={inner}>
              {areas.map((a) => {
                const look = sectionStyle(a.kind);
                return (
                  <div key={a.id} className={"wsec " + look.cls + (longLabel(a.label) ? " long" : "") + (a.current ? " now" : "") + (queuedId === a.id ? " queued" : "")} aria-current={a.current ? "true" : undefined}
                    style={{ left: a.start * 100 + "%", width: Math.max(0, a.end - a.start) * 100 + "%" }}>
                    <button className="wjump" aria-label={"Jump to " + a.label} title={"Jump to " + a.label} disabled={!playing}
                      onClick={(e) => { e.stopPropagation(); void cmd(() => (arrLayout ? api.jumpBlock(a.id, "bar") : api.jump(a.id, "bar"))); }}>
                      <span className="wslabel"><span className="full">{a.label}</span><span className="short">{look.short(a.label)}</span></span>
                      <span className="wslen" aria-hidden="true">{lenOf(a)}</span>
                    </button>
                    {/* what repeats is shown here and chosen in one place, the sections' repeat control (PLAN-PLAYER D3) */}
                    {a.looped && <span className="wloop" role="img" aria-label={"Repeating " + a.label}><Icon n="loop" /></span>}
                    {queuedId === a.id && <i className="wqflag" aria-hidden="true" data-word="NEXT" />}
                  </div>
                );
              })}
              <div className="wbars">
                <div className="wmid" aria-hidden="true" />
                {peaks.length > 0 && (
                  <>
                    <svg viewBox={"0 0 " + peaks.length + " " + BAR_H} preserveAspectRatio="none" aria-hidden="true">
                      {segs.map((s, i) => <path key={i} className={"wbarspath " + s.cls} d={s.d} />)}
                    </svg>
                    <svg className="wplay" ref={played} viewBox={"0 0 " + peaks.length + " " + BAR_H} preserveAspectRatio="none" aria-hidden="true">
                      {segs.map((s, i) => <path key={i} className={"wbarspath played " + s.cls} d={s.d} />)}
                    </svg>
                  </>
                )}
                {!loaded && phase !== "idle" && (
                  <span className="wnosong wnone">{phase === "failed" ? "No waveform yet" : "Loading the waveform..."}</span>
                )}
              </div>
              <div className="wruler" aria-hidden="true">
                {marks.map((m) => <span key={m.word} style={{ left: m.at * 100 + "%" }}>{m.word}</span>)}
              </div>
              <div className="whead" ref={head}><i className="wflag" aria-hidden="true" ref={flag} /></div>
              <div className="whover" ref={hover} aria-hidden="true" />
            </div>
          </div>
        ) : null}
      </div>
      {/* the figures a musician asks for across the room: key, tempo, bar and beat, the repeat. The same facts are said
          in words in the sections' header; here they are drawn from attributes, so the page holds each text once */}
      <div className="wfigs" aria-hidden="true">
        <span className="wfig"><i>Key</i><b data-word={catalogSong?.key || "-"} /></span>
        <span className="wfig"><i>BPM</i><b data-word={tempoWord || "-"} /></span>
        <span className="wfig wide"><i>Bar</i><b data-word={barWord || "-"} /></span>
        <span className={"wfig wide" + (t.repeat ? " on" : "")}><i>Repeat</i><b data-word={repeatWord} /></span>
      </div>
      <div className="wclock">
        {songId && <span className="wtime" data-testid="wavebar-time"><b ref={clock}>{formatTime(headAt)}</b><i> / {formatTime(len)}</i></span>}
        {songId && <span className="wrem" aria-hidden="true" title="Time left in the song" ref={remain} />}
        <span className="wskips">
          <button className="wskip" aria-label="-5 s" title="Back 5 seconds" disabled={!playing} onClick={() => jump(-SKIP_SAMPLES)}>-5 s</button>
          <button className="wskip" aria-label="+5 s" title="On 5 seconds" disabled={!playing} onClick={() => jump(SKIP_SAMPLES)}>+5 s</button>
        </span>
      </div>
      <div className="wends" ref={stops}>
        {!running ? ENDINGS.map((word) => <span key={word} className="mbtn ghost" aria-hidden="true">{word}</span>) : (
          <>
            <button className="mbtn" title={"Fade the tracks out over " + (state.player?.fade_ms ?? 3000) / 1000 + " s"} onClick={press(() => void cmd(() => api.stop("fade")))}>Fade tracks out</button>
            <button className="mbtn" title="Stop at the end of the bar" onClick={press(() => void cmd(() => api.stop("bar")))}>Stop at the bar</button>
            <div className="wstop">
              <button className="mbtn" aria-haspopup="menu" aria-expanded={stopping} onClick={() => setStopping(!stopping)}>Other stops</button>
              {stopping && (
                <Menu label="Stop choices" onClose={() => setStopping(false)}>
                  <button role="menuitem" onClick={() => { setStopping(false); void cmd(() => api.stop("section_end")); }}>Stop at section end</button>
                  <hr />
                  <button role="menuitem" onClick={() => { setStopping(false); void cmd(() => api.stop("now")); }}>Stop now</button>
                </Menu>
              )}
            </div>
          </>
        )}
      </div>
      {nav.page === "playback" && songId && (
        <div className="wtools" role="group" aria-label="Timeline view">
          <button aria-pressed={zoom === "fit"} title="The whole song in view" onClick={() => pickZoom("fit")}><Icon n="fit" />Fit</button>
          <button aria-pressed={zoom === "follow"} title="Closer: the timeline follows the playhead" onClick={() => pickZoom("follow")}><Icon n="follow" />Follow</button>
        </div>
      )}
    </div>
  );
}
