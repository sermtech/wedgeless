import { createContext, useContext, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { PlayerState, PlayerStats } from "../core/api";
import type { Mix } from "../core/protocol";
import { dbToPos, posToDb } from "../core/level";
import { errorText } from "./session";
import type { NoteContext, PhoneMeters, PhoneSession, PhoneView } from "./session";

export const SessionContext = createContext<PhoneSession | null>(null);
export const useSession = (): PhoneSession => {
  const s = useContext(SessionContext);
  if (!s) throw new Error("PhoneSession missing");
  return s;
};

export function useView(): PhoneView {
  const s = useSession();
  const [v, setV] = useState(s.getView());
  useEffect(() => { setV(s.getView()); return s.onView(setV); }, [s]);
  return v;
}
export function useMix(): Mix {
  const s = useSession();
  const [m, setM] = useState(s.mix.getMix());
  useEffect(() => { setM(s.mix.getMix()); return s.mix.onMix(setM); }, [s]);
  return m;
}
export function usePlayerState(): PlayerState {
  const s = useSession();
  // the real player says its state when asked (a screen that opens later must not start from "idle")
  const [p, setP] = useState<PlayerState>(() => (s.player as { getState?: () => PlayerState }).getState?.() ?? "idle");
  useEffect(() => s.player.onState(setP), [s]);
  return p;
}
export function usePlayerStats(): PlayerStats | null {
  const s = useSession();
  const [p, setP] = useState<PlayerStats | null>(null);
  useEffect(() => s.player.onStats(setP), [s]);
  return p;
}

/** dropouts (underruns and lost packets) in the last windowMs: the counters only grow, so the first reading is the baseline */
export function useRecentGlitches(stats: PlayerStats | null, windowMs = 10000): number {
  const samples = useRef<{ t: number; n: number }[]>([]);
  const [recent, setRecent] = useState(0);
  useEffect(() => {
    if (!stats) return;
    const now = Date.now();
    const a = samples.current;
    a.push({ t: now, n: stats.underruns + stats.lost });
    while (a.length > 1 && a[1].t <= now - windowMs) a.shift();
    setRecent(Math.max(0, a[a.length - 1].n - a[0].n));
  }, [stats, windowMs]);
  return recent;
}

const IC: Record<string, string> = {
  wifi: '<path d="M2 9a15 15 0 0 1 20 0M5 12.5a10.5 10.5 0 0 1 14 0M8.5 16a5.5 5.5 0 0 1 7 0"/><circle cx="12" cy="19.5" r="1" fill="currentColor"/>',
  lock: '<rect x="5" y="11" width="14" height="10" rx="2.5"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  unlock: '<rect x="5" y="11" width="14" height="10" rx="2.5"/><path d="M8 11V8a4 4 0 0 1 7.5-1.5"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9L7 7M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1"/>',
  sliders: '<path d="M4 7h10M18 7h2M4 17h2M10 17h10"/><circle cx="16" cy="7" r="2"/><circle cx="8" cy="17" r="2"/>',
  spk: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M16.5 9a4 4 0 0 1 0 6"/>',
  mute: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M16 9l5 6M21 9l-5 6"/>',
  chev: '<path d="M6 9l6 6 6-6"/>',
  close: '<path d="M6 6l12 12M18 6L6 18"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  minus: '<path d="M5 12h14"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
  warn: '<path d="M12 3l10 18H2z"/><path d="M12 10v5M12 18h.01"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5h.01"/>',
  qr: '<rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><path d="M14 14h3v3M21 14v1M14 21h3M21 18v3"/>',
  kbd: '<rect x="2" y="6" width="20" height="12" rx="2.5"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/>',
  phones: '<path d="M4 15v-3a8 8 0 0 1 16 0v3"/><rect x="3" y="14" width="4" height="7" rx="1.5"/><rect x="17" y="14" width="4" height="7" rx="1.5"/>',
  play: '<path d="M8 5l12 7-12 7z"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
  next: '<path d="M6 5l9 7-9 7zM18 5v14"/>',
  prev: '<path d="M18 5l-9 7 9 7zM6 5v14"/>',
  loop: '<path d="M17 2l4 4-4 4M3 11V9a3 3 0 0 1 3-3h15M7 22l-4-4 4-4M21 13v2a3 3 0 0 1-3 3H3"/>',
  me: '<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>',
  click: '<path d="M8.5 3h7l3.5 18H5z"/><path d="M12 15l5-9"/>',
  drums: '<ellipse cx="12" cy="8" rx="8" ry="3.5"/><path d="M4 8v8c0 2 3.6 3.5 8 3.5s8-1.5 8-3.5V8"/>',
  bass: '<path d="M3 12c2-7 4-7 6 0s4 7 6 0 4-7 6 0"/>',
  guitar: '<circle cx="9.5" cy="14.5" r="5.5"/><path d="M13.5 10.500L20 4M18 2l4 4"/>',
  keys: '<rect x="3" y="6" width="18" height="12" rx="2"/><path d="M8 6v7M12 6v7M16 6v7"/>',
  vocals: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M6 11a6 6 0 0 0 12 0M12 17v4"/>',
  tracks: '<path d="M9 18V5l11-2v13"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="17.5" cy="16" r="2.5"/>',
  fx: '<path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.500 2.500M15.500 15.500L18 18M6 18l2.500-2.500M15.500 8.500L18 6"/>',
  back: '<path d="M15 5l-7 7 7 7"/>',
  leader: '<path d="M12 3.5l2.6 5.4 5.9.8-4.3 4.1 1 5.9-5.2-2.8-5.2 2.8 1-5.9-4.3-4.1 5.9-.8z"/>',
  shield: '<path d="M12 3l7 3v5.5c0 4.300-2.900 7.600-7 9.500-4.100-1.900-7-5.200-7-9.500V6z"/><path d="M9 12l2.200 2.200L15 10.500"/>',
  list: '<path d="M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01"/>',
  dots: '<path d="M5 12h.01M12 12h.01M19 12h.01"/>',
  fade: '<path d="M4 6v12M9 8v8M14 10v4M19 11.500v1"/>',
};
export function Icon({ n }: { n: string }) {
  return <svg className="i" viewBox="0 0 24 24" aria-hidden="true" dangerouslySetInnerHTML={{ __html: IC[n] ?? "" }} />;
}

export function SampleTag({ show }: { show: boolean }) {
  return show ? <span className="sample">sample</span> : null;
}

export const clamp = (v: number, a: number, b: number) => Math.max(a, Math.min(b, v));

/** words first, from a 0..1 position on a send fader (the shared law: 0 dB sits at 75%) */
export function words(p: number): string {
  return p < 0.03 ? "Off" : p < 0.2 ? "Very quiet" : p < 0.4 ? "Quiet" : p < 0.72 ? "Medium" : p < 0.86 ? "Loud" : "Very loud";
}
/** the fader position of a send level, 0..1 of a fader that tops out at +10 dB */
export const sendPos = (db: number | null): number => dbToPos(db);
/** words for the Volume fader (0 dB is all the way up) */
export function volumeWords(db: number | null): string {
  return db === null ? "Off" : db < -40 ? "Very quiet" : db < -20 ? "Quiet" : db < -8 ? "Medium" : db < -2 ? "Loud" : "Full";
}

const THROTTLE_MS = 60;

export interface FaderProps {
  label: string;
  /** dB; null is off */
  value: number | null;
  min: number;
  max: number;
  /** the fader cannot pass this dB (the safe-limit zone is drawn above it) */
  cap?: number;
  disabled?: boolean;
  big?: boolean;
  color?: string;
  valueText?: string;
  onChange: (db: number | null) => void;
}

/**
 * Relative fader: the level moves by how far the finger travels from where it went down, so a tap on the track
 * (no travel) never changes the level.
 */
export function Fader(p: FaderProps) {
  // the shared law, scaled so this fader's top is p.max: most of the travel is where levels are used (-30..0 dB)
  const top = dbToPos(p.max);
  const toPos = (db: number | null) => (db === null ? 0 : clamp(dbToPos(Math.max(db, p.min)) / top, 0, 1));
  const capPos = p.cap === undefined ? 1 : toPos(p.cap);
  const track = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; pos: number; width: number } | null>(null);
  const [dragPos, setDragPos] = useState<number | null>(null);
  const last = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pending = useRef<{ db: number | null } | null>(null);
  const flush = () => {
    if (timer.current) { clearTimeout(timer.current); timer.current = null; }
    const q = pending.current;
    pending.current = null;
    if (q) { last.current = Date.now(); p.onChange(q.db); }
  };
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  const toDb = (pos: number): number | null => {
    const v = posToDb(pos * top);
    return v === null ? null : clamp(Math.round(v * 2) / 2, p.min, p.max);
  };
  const shown = dragPos ?? toPos(p.value);
  const down = (e: React.PointerEvent) => {
    if (p.disabled) return;
    const w = (track.current?.getBoundingClientRect().width ?? 0) - 32;
    drag.current = { x: e.clientX, pos: toPos(p.value), width: w };
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
  };
  const move = (e: React.PointerEvent) => {
    const d = drag.current;
    if (!d || p.disabled || d.width <= 0 || e.clientX === d.x) return;
    const pos = clamp(d.pos + (e.clientX - d.x) / d.width, 0, capPos);
    setDragPos(pos);
    pending.current = { db: toDb(pos) };
    const wait = THROTTLE_MS - (Date.now() - last.current);
    if (wait <= 0) flush();
    else if (!timer.current) timer.current = setTimeout(flush, wait);
  };
  const up = () => { drag.current = null; flush(); setDragPos(null); };
  const key = (e: React.KeyboardEvent) => {
    if (p.disabled) return;
    const step = e.key === "ArrowRight" || e.key === "ArrowUp" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowDown" ? -1 : 0;
    if (!step) return;
    e.preventDefault();
    const cur = p.value === null ? p.min - 1 : p.value;
    const next = clamp(cur + step, p.min - 1, p.cap ?? p.max);
    p.onChange(next < p.min ? null : next);
  };
  const style = {
    "--p": shown, "--cap": capPos, "--c": p.color ?? "var(--accent)",
  } as React.CSSProperties;
  return (
    <div
      ref={track}
      className={"fader" + (p.big ? " big" : "") + (p.disabled ? " off" : "")}
      role="slider"
      tabIndex={p.disabled ? -1 : 0}
      aria-label={p.label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(shown * 100)}
      aria-valuetext={p.valueText ?? words(shown)}
      aria-disabled={p.disabled || undefined}
      style={style}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={up}
      onPointerCancel={up}
      onLostPointerCapture={up}
      onKeyDown={key}
    >
      <div className="ftrack"><div className="ffill" />{p.cap !== undefined && <div className="fzone" />}</div>
      <div className="fthumb" />
    </div>
  );
}

/** a thin level bar fed by the meters push; it writes the DOM directly so 10 Hz pushes do not re-render the screen */
export function Meter({ pick, color }: { pick: (m: PhoneMeters) => number | undefined; color?: string }) {
  const s = useSession();
  const bar = useRef<HTMLElement>(null);
  const pickRef = useRef(pick);
  pickRef.current = pick;
  useEffect(() => s.onMeters((m) => {
    const db = pickRef.current(m);
    const el = bar.current;
    if (!el) return;
    const f = db === undefined ? 0 : clamp((db + 60) / 60, 0, 1);
    // the level is drawn by the transform (no layout at 10 Hz); the width only records it as a number: the stylesheet
    // pins the bar's real width, and the player's E2E story reads this value
    el.style.width = f * 100 + "%";
    el.style.transform = "scaleX(" + f + ")";
    el.classList.toggle("hot", db !== undefined && db > -6);
  }), [s]);
  return <div className="meter" aria-hidden="true" style={{ "--c": color } as React.CSSProperties}><i ref={bar} /></div>;
}

/** a bottom sheet; without onClose it cannot be dismissed (a state the phone is in, not a choice) and shows no close button */
export function Sheet({ title, onClose, full, children }: { title: string; onClose?: () => void; /** the whole screen: the More sheet and what it holds */ full?: boolean; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  // a screen reader and a keyboard land in the sheet, Esc closes it, and the control that opened it gets the focus back
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    box.current?.focus({ preventScroll: true });
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.repeat) { close.current?.(); return; }
      // Tab stays inside the sheet: the page behind it is not there for a keyboard either
      const el = box.current;
      if (e.key !== "Tab" || !el) return;
      const stops = [...el.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((x) => x.getAttribute("aria-disabled") !== "true" || x.tagName === "BUTTON");
      const first = stops[0];
      const last = stops[stops.length - 1];
      const at = document.activeElement;
      if (!first || !last) { e.preventDefault(); el.focus({ preventScroll: true }); }
      else if (!el.contains(at) || (e.shiftKey ? at === first || at === el : at === last)) { e.preventDefault(); (e.shiftKey ? last : first).focus(); }
    };
    window.addEventListener("keydown", onKey);
    return () => { window.removeEventListener("keydown", onKey); if (before?.isConnected) before.focus({ preventScroll: true }); };
  }, []);
  // drag the sheet down by its top (the handle and the title) to close it: the sheet is the finger while it is held
  // (transform written straight to the element, no render), and on release it goes on down or comes back in 180 ms
  const scrim = useRef<HTMLDivElement>(null);
  const drag = useRef<{ id: number; y: number; t: number; dy: number; v: number } | null>(null);
  const place = (dy: number, moving: boolean) => {
    const el = box.current;
    if (!el) return;
    el.style.transition = moving ? "none" : "";
    el.style.transform = dy > 0 ? "translateY(" + dy + "px)" : "";
    if (scrim.current) { scrim.current.style.transition = moving ? "none" : ""; scrim.current.style.opacity = dy > 0 ? String(Math.max(0.2, 1 - dy / Math.max(1, el.offsetHeight))) : ""; }
  };
  const down = (e: React.PointerEvent<HTMLDivElement>) => {
    const el = box.current;
    if (!onClose || !el || drag.current || el.scrollTop > 0) return;
    if (e.clientY - el.getBoundingClientRect().top > SHEET_TOP || (e.target as HTMLElement).closest("button,input,select,a,[role=slider]")) return;
    drag.current = { id: e.pointerId, y: e.clientY, t: e.timeStamp, dy: 0, v: 0 };
    el.setPointerCapture?.(e.pointerId);
  };
  const move = (e: React.PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    const dy = Math.max(0, e.clientY - d.y);
    const dt = Math.max(1, e.timeStamp - d.t);
    d.v = (dy - d.dy) / dt; d.dy = dy; d.t = e.timeStamp;
    place(dy, true);
  };
  const up = (e: React.PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    drag.current = null;
    const el = box.current;
    // far enough, or a quick flick down: it closes; else it comes back
    if (el && e.type === "pointerup" && (d.dy > Math.min(140, el.offsetHeight * 0.35) || (d.dy > 24 && d.v > 0.5))) {
      el.style.transition = ""; el.style.transform = "translateY(100%)";
      if (scrim.current) { scrim.current.style.transition = ""; scrim.current.style.opacity = "0"; }
      setTimeout(() => close.current?.(), 180);
    } else place(0, false);
  };
  // a sheet rises where the button that opened it stood, or its backdrop does: the second tap of a double tap, and any tap
  // while it still slides in, must not press what has just appeared under the finger, nor close the sheet again
  const openedAt = useRef(0);
  const opener = useRef<{ x: number; y: number } | null>(null);
  useEffect(() => {
    openedAt.current = performance.now();
    opener.current = lastUp && openedAt.current - lastUp.t < 400 ? lastUp : null;
  }, []);
  const settle = (e: React.MouseEvent) => {
    if (performance.now() - openedAt.current >= SHEET_SETTLE_MS) return;
    // a double tap by the browser's count, or a second tap on the spot of the one that opened the sheet
    const o = opener.current;
    const same = !!o && Math.hypot(e.clientX - o.x, e.clientY - o.y) < SAME_SPOT_PX;
    if (e.detail > 1 || same) { e.stopPropagation(); e.preventDefault(); }
  };
  return (
    <div className="layer on" onClickCapture={settle}>
      <div className="scrim" ref={scrim} onClick={onClose} />
      <div className={"sheet" + (full ? " full" : "") + (onClose ? " drags" : "")} ref={box} tabIndex={-1} role="dialog" aria-modal="true" aria-label={title}
        onPointerDown={down} onPointerMove={move} onPointerUp={up} onPointerCancel={up}>
        <div className="grab" />
        {onClose && <button className="sx" aria-label="Close" onClick={onClose}><Icon n="close" /></button>}
        <h2>{title}</h2>
        {children}
      </div>
    </div>
  );
}

/** what a keyboard can stop on inside a sheet */
const FOCUSABLE = 'button:not([disabled]),input:not([disabled]),select:not([disabled]),a[href],[tabindex]:not([tabindex="-1"])';
/** the height of a sheet's top, where a finger takes hold of it */
const SHEET_TOP = 56;
/** the second tap of a double tap is not for the sheet that the first one opened */
const SHEET_SETTLE_MS = 600;
/** two taps this close are one double tap */
const SAME_SPOT_PX = 28;
/** where and when the last finger or mouse button went up: a sheet remembers the tap that opened it */
let lastUp: { x: number; y: number; t: number } | null = null;
if (typeof window !== "undefined") {
  window.addEventListener("pointerup", (e) => { lastUp = { x: e.clientX, y: e.clientY, t: performance.now() }; }, { capture: true, passive: true });
}
const GO_HOLD_MS = 500;
/**
 * a button that goes only when it is held for half a second, filled as the screen's unlock ring fills: for what starts
 * another song while one plays, so a finger on the way past cannot cut the band off (PLAN-PLAYER section 6)
 */
export function HoldButton({ className, disabled, onGo, children }: { className: string; disabled: boolean; onGo: () => void; children: ReactNode }) {
  const [holding, setHolding] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stop = () => { if (timer.current) clearTimeout(timer.current); timer.current = null; setHolding(false); };
  const start = () => {
    if (timer.current || disabled) return;
    setHolding(true);
    timer.current = setTimeout(() => { timer.current = null; setHolding(false); onGo(); }, GO_HOLD_MS);
  };
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  return (
    <button className={className + (holding ? " hold" : "")} aria-disabled={disabled || undefined}
      onPointerDown={start} onPointerUp={stop} onPointerLeave={stop} onPointerCancel={stop}
      onKeyDown={(e) => { if ((e.key === "Enter" || e.key === " ") && !e.repeat) start(); }} onKeyUp={stop}>
      <span className="goring" />{children}
    </button>
  );
}

/** how long a refusal stays on the screen */
const NOTE_MS = 6000;

/** runs a call whose rejection is shown to the person (for example stage_locked) instead of lost */
export function useNote(): { note: string | null; run: (p: Promise<unknown>, ctx?: NoteContext) => void; clear: () => void } {
  const [note, setNote] = useState<string | null>(null);
  useEffect(() => {
    if (note === null) return;
    const t = setTimeout(() => setNote(null), NOTE_MS);
    return () => clearTimeout(t);
  }, [note]);
  return {
    note,
    run: (p, ctx) => { setNote(null); p.catch((e: unknown) => setNote(errorText(e, ctx))); },
    clear: () => setNote(null),
  };
}
export function Note({ text }: { text: string | null }) {
  return text ? <p className="err" role="alert">{text}</p> : null;
}
