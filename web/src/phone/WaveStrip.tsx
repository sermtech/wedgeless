// The song's waveform (CORE-API section 11, 2026-11-27): the bars of waveform(songId), the sections as tinted areas with
// their labels in a row of their own above the bars and the one playing highlighted, the playhead between transport
// pushes, and the time. On the Leader tab a tap inside a section while playing queues the same jump as the desk's strip,
// and one outside every section does nothing (PLAN-PLAYER D5); the leader's 5 s buttons live in the More sheet ("skip"),
// and no transport push for a second freezes the playhead ("stale").
// Every jump is stage control, so a refusal (stage_locked) is shown like any other leader call. On a musician's phone the
// same strip is read-only (the strip on every phone): no buttons, a tap does nothing, no line about seeking.

import { useEffect, useMemo, useRef, useState } from "react";
import type { MouseEvent } from "react";
import type { Waveform } from "../core/protocol";
import { longLabel, sectionStyle } from "../core/section-style";
import { SAMPLE_RATE, arrangementPeaks, barSpan, blockSpans, formatTime, placeBlocks, playheadMoves, playheadPosition, regionAt, regions, sectionSpans } from "../core/waveform";
import { useSession, useView } from "./ui";
import type { PhoneSession } from "./session";

/** samples in 5 s: what the two buttons move the playhead by */
const SKIP = 5 * SAMPLE_RATE;
/** a failed waveform is asked for again after this long (the engine works it out on the first ask) */
const RETRY_MS = 15_000;

/** what a page has asked of one song: the waveform once it came, the ask still running, or when it failed */
interface Asked { waveform?: Waveform; pending?: Promise<Waveform>; failedAt?: number }
// one page can show two strips of the same song (the mix card and the Leader tab), so they share what was asked
const askedBy = new WeakMap<object, Map<string, Asked>>();
const askedFor = (s: PhoneSession): Map<string, Asked> => {
  let m = askedBy.get(s.leader);
  if (!m) askedBy.set(s.leader, m = new Map());
  return m;
};

/** the bars' drawing area: the path's viewBox is one unit per bar and this many units tall */
const BAR_H = 255;

/** the peaks as one path of bars, each mirrored around the middle of the strip: the played ones drawn again brighter */
const barsPath = (peaks: number[], from = 0, to = peaks.length): string => {
  let d = "";
  for (let i = from; i < to; i++) {
    const b = barSpan(peaks[i]!, BAR_H);
    d += "M" + i + " " + b.top + "h1v" + b.height + "h-1z";
  }
  return d;
};

/** `run` is the Leader tab's: a rejected call (stage_locked) shows its words in the one place the tab shows refusals;
 * `readOnly` is a musician's: the same waveform, the time and the playhead, and nothing to press */
export function WaveStrip({ run, readOnly = false, skip = false, stale = false, onFrame }: {
  run?: (p: Promise<unknown>) => void; readOnly?: boolean;
  /** the 5 s buttons are elsewhere (the leader's More sheet): the clock sits on the strip instead */ skip?: boolean;
  /** no transport push for a second: the playhead stays where it was and the strip says so */ stale?: boolean;
  /** called with the playhead and the length, in samples, each time the playhead is placed: the leader's big clock and
   * the progress of the section that plays are written from the strip's one frame loop (then the strip's own time is
   * kept for screen readers only) */
  onFrame?: (at: number, len: number) => void;
}) {
  const frame = useRef(onFrame);
  frame.current = onFrame;
  const s = useSession();
  const v = useView();
  const t = v.transport;
  const playing = t.state !== "stopped";
  const songId = t.song_id ?? v.setlist.items[v.setlist.index ?? -1]?.song_id ?? null;
  const song = songId ? v.songs[songId] : undefined;
  const spans = sectionSpans(song?.sections ?? []);
  // an item that plays an arrangement draws its blocks instead of the recording (CORE-API 11, 2026-11-30 phase 5)
  const item = v.setlist.items[(playing ? t.index : v.setlist.index) ?? -1];
  const arr = item?.arrangement_id ? (song?.arrangements ?? []).find((a) => a.id === item.arrangement_id) : undefined;
  const arrSpans = arr ? blockSpans({ sections: spans }, arr.blocks) : [];
  const layout = arrSpans.length > 0 ? placeBlocks(arrSpans.map((sp) => ({ id: sp.id, section_id: sp.section_id, length_samples: sp.length_samples }))) : null;
  const areaRows = layout
    ? layout.blocks.map((b) => {
      const sec = spans.find((x) => x.id === b.section_id);
      return { id: b.id, link: b.section_id, kind: sec?.kind ?? "custom" as const, label: sec?.label ?? "Section", start: b.start, end: b.end, current: false, looped: false };
    })
    : [];
  const asked = askedFor(s);
  const [loaded, setLoaded] = useState<Waveform | null>(null);
  const [phase, setPhase] = useState<"idle" | "loading" | "failed">("idle");
  const [attempt, setAttempt] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const head = useRef<HTMLDivElement>(null);
  const played = useRef<SVGSVGElement>(null);
  const clock = useRef<HTMLSpanElement>(null);
  // the catalog knows the song's length before the waveform has come: the clock's total is right from the first frame
  const len = layout ? t.arr_length ?? layout.length_samples : loaded?.length_samples ?? song?.length_samples ?? 0;
  const arrKey = arrSpans.map((sp) => sp.id + ":" + sp.length_samples).join("|");
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const peaks = useMemo(() => (layout && loaded ? arrangementPeaks(loaded, arrSpans) : loaded?.peaks ?? []), [loaded, arrKey]);
  // the bars, one path for each section in its kind's hue (grey outside every section), as on the desk: drawn twice,
  // dim for what is to come and full up to the playhead; worked out once per song, not on every push
  const tintAreas = layout ? areaRows : regions(spans, len, null, null);
  const areaKey = tintAreas.map((a) => a.start + ":" + a.end + ":" + a.kind).join("|");
  const segs = useMemo(() => {
    const n = peaks.length;
    const out: { d: string; cls: string }[] = [];
    if (n === 0) return out;
    let done = 0;
    for (const a of [...tintAreas].sort((x, y) => x.start - y.start)) {
      const from = Math.max(done, Math.round(a.start * n));
      const to = Math.min(n, Math.round(a.end * n));
      if (from > done) out.push({ d: barsPath(peaks, done, from), cls: "" });
      if (to > from) { out.push({ d: barsPath(peaks, from, to), cls: sectionStyle(a.kind).cls }); done = to; }
    }
    if (done < n) out.push({ d: barsPath(peaks, done, n), cls: "" });
    return out;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [peaks, areaKey]);
  const at = layout ? t.arr_position ?? 0 : t.position;

  useEffect(() => {
    if (!songId) { setLoaded(null); setPhase("idle"); return; }
    const rec = asked.get(songId) ?? {};
    if (rec.waveform) { setLoaded(rec.waveform); setPhase("idle"); return; }
    // a failure is not kept: wait for the rest of RETRY_MS (a timer, or the song shown again), then ask once more
    const wait = RETRY_MS - (Date.now() - (rec.failedAt ?? -RETRY_MS));
    if (wait > 0 && !rec.pending) {
      const id = setTimeout(() => setAttempt((n) => n + 1), wait);
      return () => clearTimeout(id);
    }
    let live = true;
    setLoaded(null);
    setPhase("loading");
    // a strip that mounts while the page already asks for this song waits for that ask instead of asking again
    const p = rec.pending ?? s.leader.waveform(songId);
    asked.set(songId, { pending: p });
    p.then((w) => {
      asked.set(songId, { waveform: w });
      if (!live) return;
      setPhase("idle");
      setLoaded(w);
    }, () => {
      asked.set(songId, { failedAt: Date.now() });
      if (!live) return;
      setPhase("failed");
      setAttempt((n) => n + 1);
    });
    return () => { live = false; };
  }, [songId, attempt, s, asked]);

  // the playhead and the time run between transport pushes: the pushed position plus the wall clock since it, and from the
  // pushed position again at every push (a new `t`), also one that repeats the position
  const pushed = useRef({ position: at, at: 0 });
  useEffect(() => {
    pushed.current = { position: at, at: performance.now() };
    const place = () => {
      const at = playheadPosition(pushed.current.position, performance.now() - pushed.current.at);
      const f = len > 0 ? Math.min(1, at / len) : 0;
      if (head.current) head.current.style.transform = "translateX(" + f * 100 + "%)"; // moves the layer, lays out nothing
      if (played.current) played.current.style.clipPath = "inset(0 " + (100 - f * 100) + "% 0 0)";
      const time = formatTime(at) + " / " + formatTime(len);
      if (clock.current && clock.current.textContent !== time) clock.current.textContent = time;
      frame.current?.(at, len);
    };
    place();
    if (!playheadMoves(t) || stale) return;
    let id = requestAnimationFrame(function tick() { place(); id = requestAnimationFrame(tick); });
    return () => cancelAnimationFrame(id);
  }, [t, stale, at, len]);

  const jump = (by: number) => {
    if (readOnly || !run || !playing || len <= 0) return;
    if (layout) { run(s.leader.seekArr(Math.min(len, Math.max(0, (t.arr_position ?? 0) + by)))); return; }
    run(s.leader.seek(Math.min(len, Math.max(0, t.position + by))));
  };
  const tap = (e: MouseEvent<HTMLDivElement>) => {
    const boxNow = box.current?.getBoundingClientRect();
    if (readOnly || !run || !playing || !boxNow || boxNow.width <= 0 || len <= 0) return;
    const x = e.clientX - boxNow.left;
    // inside a section: the desk's jump to it at the next bar; between sections: nothing, as on the desk
    const frac = Math.min(1, Math.max(0, x / boxNow.width));
    const area = regionAt(layout ? areaRows : regions(spans, len, null, null), frac);
    if (area) run(layout ? s.leader.jumpBlock(area.id, "bar") : s.leader.jump(area.id, "bar"));
  };

  return (
    <div className={"lwave" + (readOnly ? " ro" : "")}>
      <div className="lwbox" data-testid="leader-wave" role="group" aria-label={"Waveform of " + (song?.title ?? songId ?? "the song")}
        ref={box} onClick={readOnly ? undefined : tap}>
        {loaded && (layout
          ? areaRows.map((b) => ({ ...b, current: t.block?.id === b.id, looped: t.state === "looping" && t.section_id === b.link }))
          : regions(spans, len, t.section_id, t.state === "looping" ? t.section_id : null)
        ).map((a) => {
          const look = sectionStyle(a.kind);
          return (
            <div key={a.id} className={"lwsec " + look.cls + (longLabel(a.label) ? " long" : "") + (a.current ? " now" : "")} aria-current={a.current ? "true" : undefined}
              style={{ left: a.start * 100 + "%", width: Math.max(0, a.end - a.start) * 100 + "%" }}>
              <span className="lwslabel"><span className="full">{a.label}</span><span className="short">{look.short(a.label)}</span></span>
            </div>
          );
        })}
        <div className="lwbarsarea">
          <div className="lwmid" aria-hidden="true" />
          {peaks.length > 0 && (
            <>
              <svg viewBox={"0 0 " + peaks.length + " " + BAR_H} preserveAspectRatio="none" aria-hidden="true">
                {segs.map((g, i) => <path key={i} className={"lwbarspath " + g.cls} d={g.d} />)}
              </svg>
              <svg className="lwplay" ref={played} viewBox={"0 0 " + peaks.length + " " + BAR_H} preserveAspectRatio="none" aria-hidden="true">
                {segs.map((g, i) => <path key={i} className={"lwbarspath played " + g.cls} d={g.d} />)}
              </svg>
            </>
          )}
          {!loaded && phase !== "idle" && (
            <span className="lwnone">{phase === "failed" ? "No waveform yet" : "Loading the waveform..."}</span>
          )}
          <div className="lwhead" ref={head} />
        </div>
        {(readOnly || skip) && (
          <span className={onFrame ? "sr" : "lwtime lwover"} ref={clock} data-testid="leader-wave-time">{formatTime(at)} / {formatTime(len)}</span>
        )}
        {stale && <span className="lwstale" role="status">No news from the engine</span>}
      </div>
      {!readOnly && !skip && (
        <div className="lwrow">
          <button className="wskip" aria-label="-5 s" aria-disabled={!playing || undefined} onClick={() => jump(-SKIP)}>-5 s</button>
          <span className="lwtime" ref={clock} data-testid="leader-wave-time">{formatTime(at)} / {formatTime(len)}</span>
          <button className="wskip" aria-label="+5 s" aria-disabled={!playing || undefined} onClick={() => jump(SKIP)}>+5 s</button>
        </div>
      )}
      {!readOnly && !skip && !playing && <p className="hint">Seek works while a song plays</p>}
    </div>
  );
}
