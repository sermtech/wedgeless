// The Mix page's inspector: one channel's processing (every wl-dsp parameter, in plain words), the shared effects,
// and a musician's limiter. The EQ shows its six bands and draws the response curve.

import { useContext, useState } from "react";
import type { FxName, Mix } from "../core/protocol";
import { compStaticDb, gateStaticDb } from "./curves";
import { BAND_DEF_HZ, EQ_BANDS, EQ_LAWS, EQ_PLACES, EQ_SLOPES, EQ_TYPES, EQ_USES, MODS, bandDb, eqBand, eqResponseDb, fmtHz, sp } from "./modules";
import type { Spec } from "./modules";
import { Icon, NavCtx, NumField, PALETTE, ROLE_NAME, Slider, fmtDb, useCmd, useDesk } from "./ui";

export type Insp = { kind: "ch"; input: number; section: string } | { kind: "fx"; fx: FxName } | { kind: "master" } | null;

const FX_SPECS: Record<FxName, Spec[]> = {
  reverb: [sp("decay_ms", "Decay", "ms", 100, 10000, 50, 1600, "How long it rings", true), sp("predelay_ms", "Predelay", "ms", 0, 250, 1, 10, "Gap before it starts"),
    sp("size_pct", "Size", "%", 50, 200, 1, 100, "Room size"), sp("diffusion_pct", "Diffusion", "%", 0, 100, 1, 70, "Smoothness")],
  delay: [sp("time_ms", "Time", "ms", 1, 2000, 1, 350, "Gap between echoes"), sp("feedback_pct", "Feedback", "%", 0, 95, 1, 35, "How many repeats"),
    sp("cross_pct", "Cross", "%", 0, 100, 1, 0, "Bounce left and right")],
};
const FLAVORS: Record<FxName, string[]> = { reverb: ["room", "hall", "plate"], delay: ["clean", "tape"] };
const TABS = ["trim", "cut", "gate", "eq", "comp", "sends"];

type Params = Record<string, number | boolean | string>;
interface Mod { activity: string; params: Params }
export function modOf(doc: unknown, id: string): Mod | undefined {
  const items = (doc as { items?: { module: { id: string; activity: string; params: Params } }[] } | undefined)?.items ?? [];
  return items.find((i) => i.module.id === id)?.module;
}

/** maps a parameter to a 0..1000 slider (log for frequencies, times and ratios) */
const toSlide = (s: Spec, v: number) => Math.round((s.log ? Math.log(Math.max(v, s.min) / s.min) / Math.log(s.max / s.min) : (v - s.min) / (s.max - s.min)) * 1000);
const fromSlide = (s: Spec, p: number) => {
  const raw = s.log ? s.min * Math.pow(s.max / s.min, p / 1000) : s.min + (p / 1000) * (s.max - s.min);
  const stepped = Math.round(raw / s.step) * s.step;
  return Math.min(s.max, Math.max(s.min, Number(stepped.toFixed(4))));
};

/** one parameter: plain words, the value, and a slider (or a list for a stepped one); Show numbers adds the engine's name and range */
function ParamRow({ s, value, commit, dim, numbers }: { s: Spec; value: number; commit: (v: number) => void; dim?: boolean; numbers: boolean }) {
  return (
    <div className={"prow" + (dim ? " dimrow" : "")} data-param={s.k}>
      {s.choices ? (
        <label className="plab"><b>{s.hint}</b>
          <select aria-label={s.label} value={value} onChange={(e) => commit(Number(e.target.value))}>
            {s.choices.map(([v, name]) => <option key={v} value={v}>{name}</option>)}
          </select></label>
      ) : (
        <>
          <div className="plab"><b>{s.hint}</b><NumField label={s.label} bare value={value} min={s.min} max={s.max} step={s.step} unit={s.unit} onCommit={commit} /></div>
          <Slider label={s.hint + " (slider)"} value={toSlide(s, value)} min={0} max={1000} step={1} onChange={(x) => { const v = fromSlide(s, x); if (v !== value) commit(v); }} onReset={() => commit(s.def)} />
        </>
      )}
      {numbers && <small className="mono">{s.label}: {s.k}{s.choices ? "" : ", " + s.min + " to " + s.max + " " + s.unit}, default {s.choices ? s.choices.find(([v]) => v === s.def)?.[1] ?? s.def : s.def}</small>}
    </div>
  );
}

/** every parameter of a module: the everyday ones, then the rest behind More settings */
function ParamList({ specs, params, commit, dim, numbers }: { specs: Spec[]; params: Params; commit: (k: string, v: number) => void; dim: boolean; numbers: boolean }) {
  const val = (s: Spec) => Number(params[s.k] ?? s.def);
  const shown = specs.filter((s) => !s.when || s.when.in.includes(Number(params[s.when.k] ?? specs.find((x) => x.k === s.when!.k)?.def ?? 0)));
  const rows = (list: Spec[]) => list.map((s) => <ParamRow key={s.k} s={s} value={val(s)} commit={(v) => commit(s.k, v)} dim={dim} numbers={numbers} />);
  const adv = shown.filter((s) => s.adv);
  return (
    <>
      {rows(shown.filter((s) => !s.adv))}
      {adv.length > 0 && <details className="more"><summary>More settings</summary><div className="morebody">{rows(adv)}</div></details>}
    </>
  );
}

// ---- EQ ----

const CW = 340, CH = 132, DB_SPAN = 18;
const xOf = (hz: number) => (Math.log(hz / 20) / Math.log(1000)) * CW;
const yOf = (db: number) => CH / 2 - (Math.max(-DB_SPAN, Math.min(DB_SPAN, db)) / DB_SPAN) * (CH / 2 - 6);
const bandCss = (n: number) => PALETTE[[0, 1, 2, 3, 5, 6][n - 1]!]!.css;

/** the EQ's response from 20 Hz to 20 kHz, with a dot for each band that is on */
function EqCurve({ params, active, sel, onSelect, channels }: { params: Params; active: boolean; sel: number; onSelect: (n: number) => void; channels: 1 | 2 }) {
  const pts: string[] = [];
  for (let i = 0; i <= 112; i++) {
    const hz = 20 * Math.pow(1000, i / 112);
    pts.push(xOf(hz).toFixed(1) + "," + yOf(eqResponseDb(params, hz, channels)).toFixed(1));
  }
  const bands = EQ_BANDS.map((n) => ({ n, b: eqBand(params, n) })).filter((x) => x.b.on);
  const says = bands.length === 0 ? "flat, no band is on"
    : bands.map(({ n, b }) => "band " + n + " " + (EQ_USES.gain.includes(b.type) ? (b.gainDb > 0 ? "+" : "") + b.gainDb + " dB at " : EQ_TYPES[b.type]![1].toLowerCase() + " at ") + fmtHz(b.hz)).join("; ");
  return (
    <svg className={"eqc" + (active ? "" : " off")} viewBox={"0 0 " + CW + " " + CH} role="img" aria-label={"EQ curve: " + says} data-testid="eq-curve">
      {[100, 1000, 10000].map((hz) => <line key={hz} className="g" x1={xOf(hz)} x2={xOf(hz)} y1={0} y2={CH} />)}
      {[-12, 12].map((db) => <line key={db} className="g" x1={0} x2={CW} y1={yOf(db)} y2={yOf(db)} />)}
      <line className="z" x1={0} x2={CW} y1={yOf(0)} y2={yOf(0)} />
      {[[100, "100"], [1000, "1k"], [10000, "10k"]].map(([hz, t]) => <text key={t} x={xOf(hz as number) + 4} y={CH - 4}>{t}</text>)}
      <text x={4} y={yOf(12) - 3}>+12</text><text x={4} y={yOf(-12) - 3}>-12</text>
      <polygon className="fill" points={"0," + yOf(0) + " " + pts.join(" ") + " " + CW + "," + yOf(0)} />
      <polyline className="curve" points={pts.join(" ")} />
      {bands.map(({ n, b }) => (
        <g key={n} className={"dotg" + (n === sel ? " sel" : "")} onClick={() => onSelect(n)}>
          <circle cx={xOf(b.hz)} cy={yOf(EQ_USES.gain.includes(b.type) ? bandDb(b, b.hz) : 0)} r={9} style={{ fill: bandCss(n) }} />
          <text className="dn" x={xOf(b.hz)} y={yOf(EQ_USES.gain.includes(b.type) ? bandDb(b, b.hz) : 0) + 3.5}>{n}</text>
        </g>
      ))}
    </svg>
  );
}

// ---- gate and compressor: what comes out for each level that goes in ----

const TS = 132, T_LO = -80;
/** the static transfer curve (input level to output level, dB) of the gate or the compressor, with the 1:1 line and the threshold */
function TransferCurve({ sec, params, active }: { sec: string; params: Params; active: boolean }) {
  const at = (x: number) => (sec === "comp" ? compStaticDb(params, x) : gateStaticDb(params, x));
  const xs: number[] = [];
  for (let x = T_LO; x <= 0; x += 1) xs.push(x);
  const hi = Math.max(0, Math.ceil(Math.max(...xs.map(at)) / 6) * 6);
  const px = (db: number) => ((Math.max(T_LO, Math.min(hi, db)) - T_LO) / (0 - T_LO)) * (TS - 12) + 6;
  const py = (db: number) => TS - 6 - ((Math.max(T_LO, Math.min(hi, db)) - T_LO) / (hi - T_LO)) * (TS - 12);
  const thr = Number(params.threshold_db ?? (sec === "comp" ? -18 : -40));
  const pts = xs.map((x) => px(x).toFixed(1) + "," + py(at(x)).toFixed(1)).join(" ");
  const says = sec === "comp" ? "Compressor curve: from " + thr + " dB up, loud sound is turned down; 0 dB in comes out at " + at(0).toFixed(1) + " dB"
    : "Gate curve: threshold " + thr + " dB; sound at 0 dB in comes out at " + at(0).toFixed(1) + " dB, sound at " + (thr - 10) + " dB in comes out at " + at(thr - 10).toFixed(1) + " dB";
  return (
    <svg className={"eqc tc" + (active ? "" : " off")} viewBox={"0 0 " + TS + " " + TS} role="img" aria-label={says} data-testid="transfer-curve">
      <line className="g" x1={px(thr)} x2={px(thr)} y1={0} y2={TS} />
      <line className="z" x1={px(T_LO)} y1={py(T_LO)} x2={px(0)} y2={py(0)} strokeDasharray="3 3" />
      <polyline className="curve" points={pts} />
      <text x={px(thr) + 3} y={10}>{thr} dB</text><text x={TS - 30} y={TS - 9}>in</text><text x={9} y={12}>out</text>
    </svg>
  );
}

const HZ = sp("freq_hz", "Freq", "Hz", 20, 20000, 1, 1000, "Where", true);
const GAIN = sp("gain_db", "Gain", "dB", -24, 24, 0.5, 0, "Lift or cut");
const QS = sp("q", "Q", "Q", 0.1, 20, 0.05, 1, "How narrow", true);

function EqPanel({ input, params, on, numbers, channels }: { input: number; params: Params; on: boolean; numbers: boolean; channels: 1 | 2 }) {
  const { api } = useDesk();
  const cmd = useCmd();
  const [sel, setSel] = useState(1);
  const set = (n: number, f: string, v: number) => void cmd(() => api.setStrip(input, "eq", "b" + n + "_" + f, v));
  const b = eqBand(params, sel);
  const head = numbers ? ["On", "Type", "Freq (Hz)", "Gain (dB)", "Q / slope"] : ["On", "Shape", "Where (Hz)", "Lift or cut (dB)", "Width"];
  return (
    <>
      <EqCurve params={params} active={on} sel={sel} onSelect={setSel} channels={channels} />
      <table className="eqt" aria-label="EQ bands">
        <thead><tr>{head.map((h) => <th key={h}>{h}</th>)}</tr></thead>
        <tbody>
          {EQ_BANDS.map((n) => {
            const x = eqBand(params, n);
            return (
              <tr key={n} data-band={n} className={(n === sel ? "sel" : "") + (x.on ? "" : " boff")} onFocus={() => setSel(n)} onClick={() => setSel(n)}>
                <td><label className="bandon" style={{ "--c": bandCss(n) } as React.CSSProperties}>
                  <input type="checkbox" checked={x.on} aria-label={"Band " + n + " on"} onChange={(e) => set(n, "on", e.target.checked ? 1 : 0)} /><i>{n}</i></label></td>
                <td><select aria-label={"Band " + n + " type"} value={x.type} onChange={(e) => set(n, "type", Number(e.target.value))}>
                  {EQ_TYPES.map(([v, tech, plain]) => <option key={v} value={v}>{numbers ? tech : plain}</option>)}</select></td>
                <td><NumField label={"Band " + n + " freq"} bare value={x.hz} min={20} max={20000} step={1} onCommit={(v) => set(n, "freq_hz", v)} /></td>
                <td>{EQ_USES.gain.includes(x.type) ? <NumField label={"Band " + n + " gain"} bare value={x.gainDb} min={-24} max={24} step={0.5} onCommit={(v) => set(n, "gain_db", v)} /> : <span className="na">-</span>}</td>
                <td>{EQ_USES.q.includes(x.type) ? <NumField label={"Band " + n + " Q"} bare value={x.q} min={0.1} max={20} step={0.1} onCommit={(v) => set(n, "q", v)} />
                  : EQ_USES.slope.includes(x.type) ? (
                    <select aria-label={"Band " + n + " slope"} value={x.slope} onChange={(e) => set(n, "slope", Number(e.target.value))}>
                      {EQ_SLOPES.map(([v]) => <option key={v} value={v}>{v}</option>)}</select>
                  ) : <span className="na">-</span>}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <fieldset className={"bandset" + (on && b.on ? "" : " dimrow")} aria-label={"Band " + sel}>
        <legend><i className="bdot" style={{ background: bandCss(sel) }} />Band {sel}: {EQ_TYPES[b.type]![numbers ? 1 : 2]} at {fmtHz(b.hz)}</legend>
        <ParamRow s={{ ...HZ, def: BAND_DEF_HZ[sel - 1]!, k: "b" + sel + "_freq_hz" }} value={b.hz} commit={(v) => set(sel, "freq_hz", v)} numbers={numbers} />
        {EQ_USES.gain.includes(b.type) && <ParamRow s={{ ...GAIN, k: "b" + sel + "_gain_db" }} value={b.gainDb} commit={(v) => set(sel, "gain_db", v)} numbers={numbers} />}
        {EQ_USES.q.includes(b.type) && <ParamRow s={{ ...QS, k: "b" + sel + "_q" }} value={b.q} commit={(v) => set(sel, "q", v)} numbers={numbers} />}
        {EQ_USES.slope.includes(b.type) && <ParamRow s={{ ...sp("slope", "Slope", "", 6, 48, 6, 12, "How firmly it cuts"), choices: EQ_SLOPES, k: "b" + sel + "_slope" }} value={b.slope} commit={(v) => set(sel, "slope", v)} numbers={numbers} />}
        <details className="more"><summary>More settings</summary><div className="morebody">
          {EQ_USES.qlaw.includes(b.type) && <ParamRow s={{ ...sp("qlaw", "Q law", "", 0, 4, 1, 0, "Narrower as it lifts more"), choices: EQ_LAWS, k: "b" + sel + "_qlaw" }} value={b.qlaw} commit={(v) => set(sel, "qlaw", v)} numbers={numbers} />}
          <ParamRow s={{ ...sp("place", "Place", "", 0, 4, 1, 0, "Which part of a stereo sound"), choices: EQ_PLACES, k: "b" + sel + "_place" }} value={b.place} commit={(v) => set(sel, "place", v)} numbers={numbers} />
        </div></details>
      </fieldset>
    </>
  );
}

export function Inspector({ insp, setInsp, musicianId, mix }: { insp: NonNullable<Insp>; setInsp: (i: Insp) => void; musicianId: string; mix: Mix }) {
  const { api, state } = useDesk();
  const cmd = useCmd();
  const numbers = useContext(NavCtx).numbers;
  let body;
  let title: string;
  let sub = "";
  let nav = null;
  if (insp.kind === "ch") {
    const input = insp.input;
    const idx = state.patch.inputs.findIndex((i) => i.in === input);
    const ch = state.patch.inputs[idx];
    title = ch ? input + " " + ch.name : "Channel " + input;
    sub = ch ? (ROLE_NAME[ch.role] ?? ch.role) + (ch.stereo ? ", stereo" : ", mono") : "";
    const doc = state.strips[String(input)];
    const sec = insp.section;
    const spec = MODS[sec];
    const mod = modOf(doc, sec);
    const on = mod?.activity === "active";
    const step = (by: number) => { const n = state.patch.inputs[idx + by]; if (n) setInsp({ kind: "ch", input: n.in, section: sec }); };
    nav = (
      <>
        <button className="icob" aria-label="Previous channel" title="Previous channel" disabled={idx <= 0} onClick={() => step(-1)}><Icon n="prev" /></button>
        <button className="icob" aria-label="Next channel" title="Next channel" disabled={idx < 0 || idx >= state.patch.inputs.length - 1} onClick={() => step(1)}><Icon n="next" /></button>
      </>
    );
    body = (
      <>
        <div className="tabs" role="tablist" aria-label="Processing">{TABS.map((t) => {
          const m = modOf(doc, t);
          return <button key={t} role="tab" aria-selected={t === sec} title={MODS[t]?.plain ?? "Effect sends"} className={m?.activity === "active" && MODS[t]?.sw ? "lit" : ""} onClick={() => setInsp({ kind: "ch", input, section: t })}>{MODS[t]?.tab ?? "Sends"}</button>;
        })}</div>
        {sec === "sends" ? (
          <>
            <p className="sub">How much of this channel goes into the shared reverb and delay. The same for every phone; each musician sets how much effect they hear with the Reverb and Delay faders.</p>
            {(["reverb", "delay"] as FxName[]).map((fx) => {
              const v = state.fx_sends?.[String(input)]?.[fx] ?? null;
              const s = sp(fx, (fx === "reverb" ? "Reverb" : "Delay") + " send", "dB", -60, 6, 0.5, -12, "Into the " + fx);
              return (
                <div key={fx} className="sendrow">
                  <ParamRow s={s} value={v ?? -60} commit={(x) => void cmd(() => api.setFxSend(input, fx, x))} dim={v === null} numbers={numbers} />
                  <button onClick={() => void cmd(() => api.setFxSend(input, fx, v === null ? -12 : null))} aria-pressed={v === null} aria-label={"Switch the " + fx + " send off"}>Off</button>
                </div>
              );
            })}
          </>
        ) : mod && spec ? (
          <>
            <div className="modhead">
              <p className="sub"><b>{spec.plain}.</b> {spec.sub}</p>
              {spec.sw && (
                <label className="sw"><input type="checkbox" checked={on} onChange={(e) => void cmd(() => api.setStripActivity(input, sec, e.target.checked))} /> {spec.tab === "Cuts" ? "Cuts" : spec.plain} on</label>
              )}
            </div>
            {spec.sw && !on && <p className="note offnote">{spec.plain} is off: these settings do nothing until you switch it on.</p>}
            {sec === "eq" && <EqPanel input={input} params={mod.params} on={on} numbers={numbers} channels={ch?.stereo ? 2 : 1} />}
            {(sec === "gate" || sec === "comp") && <TransferCurve sec={sec} params={mod.params} active={on} />}
            <ParamList specs={spec.params} params={mod.params} commit={(k, v) => void cmd(() => api.setStrip(input, sec, k, v))} dim={spec.sw && !on} numbers={numbers} />
          </>
        ) : <p className="empty">The engine has no {spec?.plain ?? sec} settings for this channel yet.</p>}
      </>
    );
  } else if (insp.kind === "fx") {
    const fx = insp.fx;
    title = fx === "reverb" ? "Reverb" : "Delay";
    sub = "One shared effect for the whole band";
    body = (
      <>
        <div className="tabs" role="group" aria-label="Sound">{FLAVORS[fx].map((f) => <button key={f} aria-pressed={state.fx[fx].flavor === f} className={state.fx[fx].flavor === f ? "on" : ""} onClick={() => void cmd(() => api.setFx(fx, "flavor", f))}>{f}</button>)}</div>
        {FX_SPECS[fx].map((s) => <ParamRow key={s.k} s={s} value={state.fx[fx].params[s.k] ?? s.def} commit={(v) => void cmd(() => api.setFx(fx, s.k, v))} numbers={numbers} />)}
        <p className="note">Nothing reaches the {fx} until a channel sends into it: open a channel, then Sends.</p>
      </>
    );
  } else {
    title = "Limiter";
    sub = state.musicians.find((m) => m.id === musicianId)?.name ?? "";
    const ceil = state.safety[musicianId]?.ceiling_db ?? mix.ceiling_db;
    body = (
      <>
        <p className="sub">A safety catch on this musician's ear. It turns loud peaks down so they never pass the ceiling.</p>
        <ParamRow s={sp("ceiling_db", "Ceiling", "dB", -12, 0, 0.5, -6, "Hard top for this ear")} value={ceil} commit={(v) => void cmd(() => api.setSafety({ musicianId, ceilingDb: v }))} numbers={numbers} />
        <p className="note">Ceiling now {fmtDb(mix.ceiling_db)}. The default for new musicians is on the Safety page.</p>
      </>
    );
  }
  return (
    <aside className="inspector" aria-label="Inspector">
      <header><div className="ihead"><h3>{title}</h3>{sub && <small>{sub}</small>}</div><div className="inav">{nav}<button className="icob" aria-label="Close inspector" title="Close" onClick={() => setInsp(null)}><Icon n="close" /></button></div></header>
      {insp.kind !== "master" && <p className="banner warn"><Icon n="musicians" /><span><b>These settings apply to every phone.</b> Each musician only sets how loud this is in their own ear.</span></p>}
      {body}
    </aside>
  );
}
