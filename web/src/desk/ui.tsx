// Shared pieces of the desk: backend context, command helper, solo state, fader law, Fader, Meter, number field, icons.

import { createContext, useCallback, useContext, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { KeyboardEvent, PointerEvent, ReactNode } from "react";
import type { DeskBackend, DeskSnapshot, EngineerMeters } from "./backend";
import { errorInfo } from "./backend";
import { dbToPos, posToDb } from "../core/level";
import type { ImportProgress } from "../core/protocol";

export const BackendCtx = createContext<DeskBackend | null>(null);

export function useDesk() {
  const b = useContext(BackendCtx);
  if (!b) throw new Error("no DeskBackend provided");
  const snap: DeskSnapshot = useSyncExternalStore(b.subscribe, b.getSnapshot);
  return { api: b.api, snap, state: snap.state };
}

/** the meters store (15 Hz), outside the snapshot: a meters push re-renders only the components that read it */
export function useMeters() {
  const b = useContext(BackendCtx);
  if (!b) throw new Error("no DeskBackend provided");
  return useSyncExternalStore(b.subscribeMeters, b.getMeters);
}

/** which level a meter shows, read from the meters store */
export type MeterPick = (m: EngineerMeters) => number | null | undefined;

export interface Notice { code: string; message: string }
export const NoticeCtx = createContext<(n: Notice | null) => void>(() => {});

/** Runs a command; a refusal becomes the banner at the top (never swallowed). Resolves to undefined on refusal. */
export function useCmd() {
  const post = useContext(NoticeCtx);
  return useCallback(async <T,>(f: () => Promise<T>): Promise<T | undefined> => {
    try {
      const r = await f();
      post(null);
      return r;
    } catch (e) {
      const { code, message } = errorInfo(e);
      post({ code, message });
      return undefined;
    }
  }, [post]);
}

export interface Solo { source: string; musicianId: string | null }
export interface SoloApi { solos: Solo[]; isSolo(source: string, musicianId: string | null): boolean; toggle(source: string, musicianId: string | null): void; clear(): void }
export const SoloCtx = createContext<SoloApi>({ solos: [], isSolo: () => false, toggle: () => {}, clear: () => {} });

/** a song import outlives the Library page (it can take minutes): the shell holds it */
export interface ImportJob {
  busy: boolean;
  /** the folder or ZIP being imported, and the engine's last progress push for it */
  path: string | null; progress: ImportProgress | null;
  done: { song: unknown; warnings: string[]; updates?: boolean } | null; start(path: string): void; take(): void;
}
export const ImportCtx = createContext<ImportJob>({ busy: false, path: null, progress: null, done: null, start: () => {}, take: () => {} });

export interface Nav { page: string; go(page: string): void; musician: string | null; pick(id: string): void; numbers: boolean }
export const NavCtx = createContext<Nav>({ page: "musicians", go: () => {}, musician: null, pick: () => {}, numbers: false });

// ---- icons (one stroke weight, drawn; never emoji) ----

const IC: Record<string, string> = {
  start: '<path d="M5 12.5l4.5 4.5L19 7.5"/><circle cx="12" cy="12" r="10"/>',
  musicians: '<circle cx="9" cy="8" r="3.5"/><path d="M2.5 20a6.5 6.5 0 0 1 13 0M16 4.6a3.5 3.5 0 0 1 0 6.8M18 14.2a6.5 6.5 0 0 1 3.5 5.8"/>',
  mix: '<path d="M6 3v7M6 14v7M12 3v3M12 10v11M18 3v10M18 17v4"/><rect x="4" y="10" width="4" height="4" rx="1"/><rect x="10" y="6" width="4" height="4" rx="1"/><rect x="16" y="13" width="4" height="4" rx="1"/>',
  inputs: '<path d="M9 2v6M15 2v6M6 8h12v4a6 6 0 0 1-12 0zM12 18v4"/>',
  routing: '<circle cx="5" cy="6" r="2.5"/><circle cx="5" cy="18" r="2.5"/><circle cx="19" cy="12" r="2.5"/><path d="M7.5 6h3a4 4 0 0 1 4 4v0a2 2 0 0 0 2 2M7.5 18h3a4 4 0 0 0 4-4"/>',
  playback: '<circle cx="12" cy="12" r="9.5"/><path d="M10 8.2l6 3.8-6 3.8z"/>',
  library: '<path d="M4 4v16M9 4v16M14 5l5 14.5"/><path d="M14 5l-.1 15"/>',
  network: '<path d="M2 9a15 15 0 0 1 20 0M5 12.5a10.5 10.5 0 0 1 14 0M8.5 16a5.5 5.5 0 0 1 7 0"/><circle cx="12" cy="19.5" r="1" fill="currentColor"/>',
  latency: '<circle cx="12" cy="13.5" r="8"/><path d="M12 9v4.5l3 2M9.5 2.5h5"/>',
  safety: '<path d="M12 2.5l8 3v6c0 5-3.4 8.6-8 10-4.6-1.400-8-5-8-10v-6z"/><path d="M8.5 12l2.500 2.500 4.500-5"/>',
  play: '<path d="M8 5l12 7-12 7z"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
  prev: '<path d="M18 5l-9 7 9 7zM6 5v14"/>',
  next: '<path d="M6 5l9 7-9 7zM18 5v14"/>',
  loop: '<path d="M17 2l4 4-4 4M3 11V9a3 3 0 0 1 3-3h15M7 22l-4-4 4-4M21 13v2a3 3 0 0 1-3 3H3"/>',
  ear: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M16.500 9a4 4 0 0 1 0 6M19 6.500a8 8 0 0 1 0 11"/>',
  quiet: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M16 9l5 6M21 9l-5 6"/>',
  edit: '<path d="M4 20h4L19 9l-4-4L4 16zM13.500 6.500l4 4"/>',
  close: '<path d="M6 6l12 12M18 6L6 18"/>',
  lock: '<rect x="5" y="11" width="14" height="10" rx="2.500"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  up: '<path d="M6 15l6-6 6 6"/>',
  down: '<path d="M6 9l6 6 6-6"/>',
  trash: '<path d="M4 7h16M9 7V4h6v3M6.500 7l1 13h9l1-13M10 11v6M14 11v6"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  phone: '<rect x="7" y="2.500" width="10" height="19" rx="2.500"/><path d="M11 18.500h2"/>',
  tap: '<path d="M9 11V5.500a1.500 1.500 0 0 1 3 0V11M12 10.500V9a1.500 1.500 0 0 1 3 0v2M15 11a1.500 1.500 0 0 1 3 0v3.500c0 3.500-2 6-5.500 6S7.300 18.500 5.500 15l-1-2a1.400 1.400 0 0 1 2.300-1.500L9 13.500"/>',
  wire: '<path d="M4 15v-3a8 8 0 0 1 16 0v3"/><rect x="3" y="14" width="4" height="7" rx="1.500"/><rect x="17" y="14" width="4" height="7" rx="1.500"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.500h.01"/>',
  warn: '<path d="M12 3l10 18H2z"/><path d="M12 10v5M12 18h.01"/>',
  check: '<path d="M5 12.500l4.500 4.500L19 7.500"/>',
  folder: '<path d="M3 6.500A1.500 1.500 0 0 1 4.500 5h4l2 2.500h9A1.500 1.500 0 0 1 21 9v9.500a1.500 1.500 0 0 1-1.500 1.500h-15A1.500 1.500 0 0 1 3 18.500z"/>',
  note: '<path d="M9 18V5l11-2v13"/><circle cx="6.500" cy="18" r="2.500"/><circle cx="17.500" cy="16" r="2.500"/>',
  zip: '<path d="M6 3h9l4 4v13a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z"/><path d="M11 3v2M11 7v2M11 11v2M10 15h2v3h-2z"/>',
  drag: '<path d="M9 6h.01M15 6h.01M9 12h.01M15 12h.01M9 18h.01M15 18h.01"/>',
  back: '<path d="M15 5l-7 7 7 7"/>',
  right: '<path d="M9 5l7 7-7 7"/>',
  live: '<path d="M5 10v4M10 6v12M15 9v6M20 11v2"/>',
  menu: '<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M9 4v16"/>',
  fit: '<path d="M4 9V5h4M20 9V5h-4M4 15v4h4M20 15v4h-4"/>',
  follow: '<path d="M12 4v16M5 9l-3 3 3 3M19 9l3 3-3 3"/>',
  "tr-stop": '<rect x="6.500" y="6.500" width="11" height="11" rx="2"/>',
  "tr-auto_next": '<path d="M4 12h11M11 7l5 5-5 5M20 5v14"/>',
  "tr-crossfade": '<path d="M4 7c8 0 8 10 16 10M4 17c8 0 8-10 16-10"/>',
  "tr-overlap": '<path d="M4 9h11M9 15h11"/>',
  "tr-click_on": '<path d="M8 21h8l-2.500-17h-3zM12 15l6-8"/>',
  search: '<circle cx="11" cy="11" r="6.500"/><path d="M16 16l4.500 4.500"/>',
};
export function Icon({ n }: { n: string }) {
  return <svg className="i" viewBox="0 0 24 24" aria-hidden="true" dangerouslySetInnerHTML={{ __html: IC[n] ?? "" }} />;
}

// ---- fader law (desktop-NOTES: X32-like, four straight-dB segments; top +10, 0 dB at 75%, off at the bottom) ----

export { dbToPos, posToDb };
/** words first: what a level means to a volunteer (0 dB is the normal mark) */
export const dbWord = (db: number | null): string =>
  db === null ? "Off" : db < -40 ? "Barely there" : db < -20 ? "Quiet" : db < -8 ? "Soft" : db < 3 ? "Normal" : db < 7 ? "Loud" : "Very loud";
export const fmtDb = (db: number | null | undefined) => (db === null || db === undefined ? "off" : (db > 0 ? "+" : "") + db.toFixed(1) + " dB");

const TRAVEL = 200; // px of fader travel when the layout cannot be measured
const clamp = (x: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, x));
const SCALE = [10, 5, 0, -5, -10, -20, -30, -40, -60];

/** meter height: 0..1 of a -60..0 dB scale */
export const meterPos = (db: number | null | undefined) => (db === null || db === undefined ? 0 : clamp((db + 60) / 60, 0, 1));

export function Fader(props: {
  label: string; db: number | null; onChange: (db: number | null) => void; maxDb?: number; numbers?: boolean; meter?: MeterPick;
  /** a second meter bar (the right channel of a stereo level) */
  meter2?: MeterPick;
  /** a red line on the meter: the level the limiter holds */
  ceilingDb?: number; disabled?: boolean; color?: string; muted?: boolean;
  /** a half-width strip: no word under the level, and a number without its unit */
  thin?: boolean;
}) {
  const { label, db, onChange, maxDb = 10, numbers, ceilingDb } = props;
  const [drag, setDrag] = useState<number | null>(null);
  const start = useRef<{ y: number; pos: number; travel: number } | null>(null);
  // quick key presses outrun the engine's echo: each press builds on the last value sent, not on a stale prop
  const sent = useRef<{ v: number | null; t: number } | null>(null);
  const track = useRef<HTMLDivElement>(null);
  const top = dbToPos(maxDb);
  const pos = drag ?? dbToPos(db);
  const emit = (p: number) => {
    const v = posToDb(clamp(p, 0, top));
    onChange(v !== null && v > maxDb ? maxDb : v);
  };
  const down = (e: PointerEvent<HTMLDivElement>) => {
    if (props.disabled) return;
    const h = track.current?.getBoundingClientRect().height ?? 0;
    start.current = { y: e.clientY, pos: dbToPos(db), travel: h > 40 ? h : TRAVEL }; // relative drag: a tap never moves the level
    e.currentTarget.setPointerCapture?.(e.pointerId);
  };
  const move = (e: PointerEvent<HTMLDivElement>) => {
    const s = start.current;
    if (!s || e.clientY === s.y && drag === null) return;
    const fine = e.shiftKey ? 0.25 : 1;
    const p = clamp(s.pos + ((s.y - e.clientY) / s.travel) * fine, 0, top);
    setDrag(p);
    emit(p);
  };
  const up = () => { start.current = null; setDrag(null); };
  const key = (e: KeyboardEvent<HTMLDivElement>) => {
    if (props.disabled) return;
    const step = e.shiftKey ? 0.2 : 1;
    const dir = e.key === "ArrowUp" || e.key === "ArrowRight" ? 1 : e.key === "ArrowDown" || e.key === "ArrowLeft" ? -1 : 0;
    if (!dir) return;
    e.preventDefault();
    const base = sent.current && Date.now() - sent.current.t < 500 ? sent.current.v : db;
    const cur = base === null ? -61 : base;
    const next = Math.round((cur + dir * step) * 10) / 10;
    const out = next < -60 ? null : Math.min(maxDb, next);
    sent.current = { v: out, t: Date.now() };
    onChange(out);
  };
  const shown = drag === null ? db : posToDb(drag);
  return (
    <div className={"fader-wrap" + (props.muted ? " mutd" : "")} style={props.color ? ({ "--c": props.color } as React.CSSProperties) : undefined}>
      <div className="fad">
        <div className="sc" aria-hidden="true">
          {SCALE.filter((d) => d <= maxDb).map((d) => (
            <i key={d} className={d === 0 ? "z" : ""} style={{ bottom: dbToPos(d) * 100 + "%" }}>{numbers && <b>{d > 0 ? "+" + d : d}</b>}</i>
          ))}
        </div>
        <div className={"fader" + (drag !== null ? " drag" : "")} role="slider" tabIndex={0} aria-label={label} aria-orientation="vertical" aria-valuemin={-60} aria-valuemax={maxDb}
          aria-valuenow={db === null ? -61 : db} aria-valuetext={db === null ? "Off" : fmtDb(db)} aria-disabled={props.disabled || undefined}
          title={fmtDb(shown)} data-testid={"fader:" + label}
          onPointerDown={down} onPointerMove={move} onPointerUp={up} onPointerCancel={up} onLostPointerCapture={up} onKeyDown={key} onDoubleClick={() => !props.disabled && onChange(0)}>
          <div className="track" ref={track}>
            <i className="vfl" style={{ height: pos * 100 + "%" }} />
            <i className="zero" style={{ bottom: dbToPos(0) * 100 + "%" }} />
            <b className="thumb" style={{ bottom: `calc(${pos * 100}% - 13px)` }} />
          </div>
        </div>
        {props.meter !== undefined && (
          <div className="mts">
            <LiveMeter pick={props.meter} />
            {props.meter2 !== undefined && <LiveMeter pick={props.meter2} />}
            {ceilingDb !== undefined && <i className="ceil" style={{ bottom: meterPos(ceilingDb) * 100 + "%" }} />}
          </div>
        )}
      </div>
      {(numbers || !props.thin) && <small className="word">{!numbers ? dbWord(shown) : props.thin ? fmtDb(shown).replace(" dB", "") : fmtDb(shown)}</small>}
    </div>
  );
}

/**
 * A level that lies on its side (a house level, a stem, a pan): the same rule as the fader, so a press on the track never
 * moves the level, it only moves with the pointer from where it went down (Shift: fine). A finger that scrolls the page over
 * it changes nothing (touch-action pan-y). Keys and a screen reader use the real range input under it.
 */
export function Slider(props: {
  label: string; value: number; min: number; max: number; step: number; disabled?: boolean; className?: string;
  /** a level that stands up (a console strip): the same relative drag, read from the pointer's height */
  vertical?: boolean;
  /** a level bar drawn in the track's own line */
  meter?: MeterPick;
  /** where the normal level sits on the track (0 dB) */
  mark?: number;
  /** the value in words, for a screen reader ("-12 dB") */
  text?: string; onChange: (v: number) => void; onReset?: () => void;
}) {
  const { label, value, min, max, step } = props;
  const [drag, setDrag] = useState<number | null>(null);
  const start = useRef<{ x: number; value: number; travel: number; sent: number } | null>(null); // x: the pointer's place along the level's own axis
  const box = useRef<HTMLSpanElement>(null);
  const shown = drag ?? value;
  const snap = (v: number) => { const n = clamp(Math.round((v - min) / step) * step + min, min, max); return Math.round(n * 1000) / 1000; };
  const down = (e: PointerEvent<HTMLSpanElement>) => {
    if (props.disabled || e.button !== 0) return;
    const r = box.current?.getBoundingClientRect();
    const w = ((props.vertical ? r?.height : r?.width) ?? 0) - 20;
    start.current = { x: props.vertical ? -e.clientY : e.clientX, value, travel: w > 20 ? w : TRAVEL, sent: value };
    e.currentTarget.setPointerCapture?.(e.pointerId);
    box.current?.querySelector("input")?.focus({ preventScroll: true });
  };
  const move = (e: PointerEvent<HTMLSpanElement>) => {
    const s = start.current;
    const at = props.vertical ? -e.clientY : e.clientX;
    if (!s || (at === s.x && drag === null)) return;
    const raw = clamp(s.value + ((at - s.x) / s.travel) * (max - min) * (e.shiftKey ? 0.25 : 1), min, max);
    setDrag(raw);
    const v = snap(raw);
    if (v !== s.sent) { s.sent = v; props.onChange(v); }
  };
  const up = () => { start.current = null; setDrag(null); };
  return (
    <span className={"hs" + (props.vertical ? " v" : "") + (props.className ? " " + props.className : "") + (props.disabled ? " off" : "") + (drag !== null ? " drag" : "")} ref={box}
      style={{ "--p": (shown - min) / (max - min) } as React.CSSProperties}
      onPointerDown={down} onPointerMove={move} onPointerUp={up} onPointerCancel={up} onLostPointerCapture={up}
      onDoubleClick={() => !props.disabled && props.onReset?.()}>
      <input type="range" min={min} max={max} step={step} value={value} aria-label={label} aria-valuetext={props.text} disabled={props.disabled} onChange={(e) => props.onChange(Number(e.target.value))} />
      <i className="hst" aria-hidden="true"><i className="hsf" /></i>
      {props.mark !== undefined && <i className="hsz" aria-hidden="true" style={{ "--z": (props.mark - min) / (max - min) } as React.CSSProperties} />}
      {props.meter && <LiveMeter pick={props.meter} flat={!props.vertical} />}
      <i className="hsk" aria-hidden="true"><i /></i>
    </span>
  );
}

/** a level bar; the fill is clipped, never resized, so green, amber and red stay at fixed heights */
export function Meter({ db, className = "", flat = false }: { db?: number | null; className?: string; flat?: boolean }) {
  const p = meterPos(db);
  return (
    <span className={"meter " + (flat ? "flat " : "") + className} aria-hidden="true">
      <i style={{ clipPath: flat ? `inset(0 ${(1 - p) * 100}% 0 0)` : `inset(${(1 - p) * 100}% 0 0 0)` }} />
    </span>
  );
}

/** a level bar fed by the meters store: only this element re-renders when a meters push arrives */
export function LiveMeter({ pick, className = "", flat = false }: { pick: MeterPick; className?: string; flat?: boolean }) {
  const meters = useMeters();
  return <Meter db={pick(meters)} className={className} flat={flat} />;
}

/** A number box that sends only on Enter or blur, and only inside [min, max]. `bare` keeps the label for screen readers only. */
export function NumField(props: { label: string; /** null (a level that is off) is an empty field */ value: number | null; min: number; max: number; step?: number; unit?: string; bare?: boolean; onCommit: (v: number) => void }) {
  const { label, value, min, max, step = 1, unit } = props;
  const [draft, setDraft] = useState<string | null>(null);
  const n = Number(draft);
  const bad = draft !== null && (draft.trim() === "" || !Number.isFinite(n) || n < min || n > max);
  const commit = () => {
    if (draft === null) return;
    if (!bad && n !== value) props.onCommit(n);
    setDraft(null);
  };
  return (
    <label className="num">
      {!props.bare && <span>{label}</span>}
      <input type="number" aria-label={label} aria-invalid={bad || undefined} min={min} max={max} step={step} value={draft ?? (value === null ? "" : String(value))}
        onChange={(e) => setDraft(e.target.value)} onBlur={commit} onKeyDown={(e) => e.key === "Enter" && commit()} />
      {unit && <em>{unit}</em>}
      {bad && <small className="err">{min} to {max}</small>}
    </label>
  );
}

export function Page({ title, sub, children, wide }: { title: string; sub?: string; children: ReactNode; wide?: boolean }) {
  return <section className={"page" + (wide ? " wide" : "")} aria-label={title}><header className="head"><h2>{title}</h2>{sub && <p className="sub">{sub}</p>}</header>{children}</section>;
}

/** how many dialogs are open: Esc closes a dialog, and only fades the ears when none is open */
let openDialogs = 0;
export const dialogOpen = () => openDialogs > 0;

/** an open menu (the stop choices) counts like a dialog: Esc closes it and does not fade the ears */
let openMenus = 0;
export const menuOpen = () => openMenus > 0;

const FOCUSABLE = "button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), a[href], summary, [tabindex='0']";

/** a small menu over the page: Esc closes it and marks the key handled, so Esc never fades the ears while it is open */
export function Menu({ label, onClose, children }: { label: string; onClose: () => void; children: ReactNode }) {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    openMenus++;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || e.repeat) return;
      e.preventDefault();
      close.current();
    };
    window.addEventListener("keydown", onKey);
    return () => { openMenus--; window.removeEventListener("keydown", onKey); };
  }, []);
  return (
    <div className="menu" role="menu" aria-label={label}>{children}</div>
  );
}

/** a small dialog over the page for a step that must be confirmed. Esc runs `onCancel` (what its Cancel button does)
 * and marks the key handled (defaultPrevented), so the desk's Esc = Fade all ears skips it whatever order the
 * listeners run in. */
export function Dialog({ label, title, danger, onCancel, children }: { label: string; title: string; danger?: boolean; onCancel: () => void; children: ReactNode }) {
  const cancel = useRef(onCancel);
  cancel.current = onCancel;
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    openDialogs++;
    // the keyboard works in the dialog while it is open, and goes back to the control that opened it
    const before = document.activeElement as HTMLElement | null;
    if (!box.current?.contains(before)) box.current?.focus();
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Tab") {
        const all = [...(box.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? [])];
        const edge = e.shiftKey ? all[0] : all[all.length - 1];
        const at = document.activeElement;
        if (all.length > 0 && (at === edge || !box.current!.contains(at) || (e.shiftKey && at === box.current))) {
          e.preventDefault();
          (e.shiftKey ? all[all.length - 1] : all[0])!.focus();
        }
        return;
      }
      if (e.key !== "Escape" || e.repeat) return;
      e.preventDefault();
      cancel.current();
    };
    window.addEventListener("keydown", onKey);
    return () => { openDialogs--; window.removeEventListener("keydown", onKey); if (before?.isConnected) before.focus(); };
  }, []);
  return (
    <div className="overlay">
      <div className={"dialog" + (danger ? " danger" : "")} ref={box} tabIndex={-1} role="dialog" aria-modal="true" aria-label={label}><h3>{title}</h3>{children}</div>
    </div>
  );
}

/** a labelled field: the label sits above its control, so rows of fields line up */
export function Field({ label, children, className = "" }: { label: string; children: ReactNode; className?: string }) {
  return <label className={"field " + className}><span>{label}</span>{children}</label>;
}

/** an on/off switch that reads as a button with a pressed state; "aria" names it for a screen reader when the words on it are short */
export function Toggle({ on, label, aria, onChange, disabled }: { on: boolean; label: string; aria?: string; onChange: (on: boolean) => void; disabled?: boolean }) {
  return <button type="button" className="tg" aria-pressed={on} aria-label={aria} title={aria} disabled={disabled} onClick={() => onChange(!on)}><i aria-hidden="true" />{label}</button>;
}

export const PALETTE: { id: string; name: string; css: string }[] = [
  { id: "red", name: "Red", css: "oklch(0.74 0.14 25)" }, { id: "orange", name: "Orange", css: "oklch(0.8 0.125 62)" },
  { id: "yellow", name: "Yellow", css: "oklch(0.86 0.12 98)" }, { id: "green", name: "Green", css: "oklch(0.8 0.13 150)" },
  { id: "teal", name: "Teal", css: "oklch(0.8 0.09 195)" }, { id: "blue", name: "Blue", css: "oklch(0.76 0.11 245)" },
  { id: "violet", name: "Violet", css: "oklch(0.76 0.12 295)" }, { id: "pink", name: "Pink", css: "oklch(0.8 0.12 345)" },
];
export const ROLE_COLOR: Record<string, string> = {
  drums: "red", percussion: "orange", bass: "blue", keys: "violet", guitar: "yellow", vocals: "pink", other: "teal",
};
export const ROLE_NAME: Record<string, string> = {
  drums: "Drums", percussion: "Percussion", bass: "Bass", keys: "Keys", guitar: "Guitars", vocals: "Vocals", other: "Other",
};
export const colorCss = (color: string | null, role: string) => PALETTE.find((p) => p.id === (color ?? ROLE_COLOR[role] ?? "teal"))?.css ?? PALETTE[4]!.css;
/** a steady colour for a musician's avatar, from the id */
export const avatarCss = (id: string) => PALETTE[[...id].reduce((a, c) => a + c.charCodeAt(0), 0) % PALETTE.length]!.css;

/** samples at 48 kHz as m:ss */
export const fmtLen = (samples: number) => {
  const s = Math.round(samples / 48000);
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
};
