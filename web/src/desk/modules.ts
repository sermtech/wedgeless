// The input strip modules as the desk shows them: every parameter wl-dsp has (names, ranges, defaults and choice
// labels read from engine/crates/wl-dsp/src/modules/{trim,cut,gate,eq,compressor}.rs, keyfilter.rs and stereo.rs), each with a plain-word label. Plus the EQ response the inspector draws (curves.ts).

import { bandResponseDb, eqTotalDb } from "./curves";

export interface Spec {
  /** the wl-dsp param name (what strip.set sends) */
  k: string;
  /** the engineer's word for it, shown with Show numbers */
  label: string;
  /** the plain-word label a volunteer reads */
  hint: string;
  unit: string; min: number; max: number; step: number; def: number;
  /** a log slider (frequencies, times, ratios) */
  log?: boolean;
  /** a stepped param: its allowed values and their names */
  choices?: [number, string][];
  /** shown only while another param has one of these values */
  when?: { k: string; in: number[] };
  /** behind "More settings" */
  adv?: boolean;
}
type Opt = Partial<Pick<Spec, "log" | "choices" | "when" | "adv">>;
export const sp = (k: string, label: string, unit: string, min: number, max: number, step: number, def: number, hint: string, o: Opt | boolean = {}): Spec =>
  ({ k, label, unit, min, max, step, def, hint, ...(typeof o === "boolean" ? { log: o } : o) });
const pick = (k: string, label: string, def: number, hint: string, choices: [number, string][], o: Opt = {}): Spec =>
  ({ k, label, unit: "", min: choices[0]![0], max: choices[choices.length - 1]![0], step: 1, def, hint, choices, ...o });

const CUT_SLOPES: [number, string][] = [[0, "Off"], [6, "Gentle (6 dB/oct)"], [12, "12 dB/oct"], [18, "18 dB/oct"], [24, "Steep (24 dB/oct)"], [36, "36 dB/oct"], [48, "48 dB/oct"], [72, "72 dB/oct"], [96, "Wall (96 dB/oct)"]];
const CUT_SHAPES: [number, string][] = [[0, "Butterworth"], [1, "Linkwitz-Riley"]];
const KEY_SLOPES: [number, string][] = [[0, "Off"], [12, "12 dB/oct"], [24, "24 dB/oct"], [48, "48 dB/oct"]];
const FOCUS: [number, string][] = [[0, "Both sides"], [1, "Middle"], [2, "Sides"], [3, "Middle more than sides"], [4, "Sides more than middle"]];
/** the key (sidechain) filter and the stereo link every dynamics module has */
const dynExtras = (): Spec[] => [
  sp("sc_hp_hz", "Key low cut", "Hz", 20, 5000, 1, 80, "Ignore sound below", { log: true, adv: true }),
  pick("sc_hp_slope", "Key low slope", 0, "How firmly it ignores the lows", KEY_SLOPES, { adv: true }),
  sp("sc_lp_hz", "Key high cut", "Hz", 200, 20000, 10, 12000, "Ignore sound above", { log: true, adv: true }),
  pick("sc_lp_slope", "Key high slope", 0, "How firmly it ignores the highs", KEY_SLOPES, { adv: true }),
  sp("link_pct", "Link", "%", 0, 100, 1, 100, "Left and right move together", { adv: true }),
  pick("ms_focus", "Focus", 0, "Which part of a stereo sound it works on", FOCUS, { adv: true }),
];

export interface ModSpec { plain: string; tab: string; sub: string; sw: boolean; params: Spec[] }
export const MODS: Record<string, ModSpec> = {
  trim: { plain: "Trim", tab: "Trim", sub: "How loud this channel comes in, before anything else.", sw: false, params: [
    sp("gain_db", "Trim", "dB", -24, 24, 0.5, 0, "How loud this channel comes in"),
    pick("invert", "Polarity", 0, "Flip the wave (fixes a thin sound from two mics)", [[0, "Normal"], [1, "Flipped"], [2, "Left flipped"], [3, "Right flipped"]]),
  ] },
  cut: { plain: "Low and high cut", tab: "Cuts", sub: "Removes rumble below the instrument and hiss above it.", sw: true, params: [
    sp("hp_hz", "Low cut", "Hz", 10, 2000, 1, 80, "Cut the rumble below", { log: true }),
    pick("hp_slope", "Low slope", 0, "How firmly the lows are cut", CUT_SLOPES),
    sp("lp_hz", "High cut", "Hz", 1000, 22000, 10, 18000, "Cut the hiss above", { log: true }),
    pick("lp_slope", "High slope", 0, "How firmly the highs are cut", CUT_SLOPES),
    pick("hp_type", "Low shape", 0, "Corner shape of the low cut", CUT_SHAPES, { adv: true }),
    pick("lp_type", "High shape", 0, "Corner shape of the high cut", CUT_SHAPES, { adv: true }),
  ] },
  gate: { plain: "Gate", tab: "Gate", sub: "Closes this channel when nobody plays, so spill from the stage stays out.", sw: true, params: [
    pick("mode", "Mode", 0, "What it does", [[0, "Gate: shut when quiet"], [1, "Expander: turn down when quiet"], [2, "Ducker: turn down when loud"]]),
    sp("threshold_db", "Threshold", "dB", -80, 0, 1, -40, "Opens when louder than"),
    sp("hysteresis_db", "Hysteresis", "dB", 0, 12, 0.5, 4, "Closes this much lower than it opens", { when: { k: "mode", in: [0, 2] } }),
    sp("range_db", "Range", "dB", 0, 90, 1, 40, "How much quieter when closed"),
    sp("ratio", "Ratio", ":1", 1, 10, 0.1, 2, "How steeply it turns down", { log: true, when: { k: "mode", in: [1] } }),
    sp("knee_db", "Knee", "dB", 0, 24, 1, 0, "Soft or hard edge", { when: { k: "mode", in: [1] } }),
    sp("attack_ms", "Attack", "ms", 0.05, 50, 0.05, 1, "How fast it opens", { log: true }),
    sp("hold_ms", "Hold", "ms", 0, 2000, 10, 50, "Stays open for"),
    sp("release_ms", "Release", "ms", 5, 4000, 5, 200, "How fast it closes", { log: true }),
    ...dynExtras(),
  ] },
  eq: { plain: "EQ", tab: "EQ", sub: "Six bands. Switch a band on, then lift or cut.", sw: true, params: [sp("output_db", "Output", "dB", -24, 24, 0.5, 0, "Level after the EQ")] },
  comp: { plain: "Compressor", tab: "Comp", sub: "Evens out loud and quiet playing.", sw: true, params: [
    sp("threshold_db", "Threshold", "dB", -60, 0, 1, -18, "Starts squeezing at"),
    sp("ratio", "Ratio", ":1", 1, 100, 0.1, 3, "How hard it squeezes (100 is a wall)", { log: true }),
    sp("knee_db", "Knee", "dB", 0, 24, 1, 6, "Soft or hard edge"),
    sp("attack_ms", "Attack", "ms", 0.1, 200, 0.1, 10, "How fast it grabs", { log: true }),
    sp("release_ms", "Release", "ms", 5, 2000, 5, 120, "How fast it lets go", { log: true }),
    sp("makeup_db", "Makeup", "dB", 0, 24, 0.5, 0, "Volume back up"),
    sp("mix_pct", "Mix", "%", 0, 100, 1, 100, "How much of the squeezed sound", { adv: true }),
    sp("range_db", "Range", "dB", 0, 60, 1, 60, "The most it may turn down", { adv: true }),
    sp("hold_ms", "Hold", "ms", 0, 500, 5, 0, "Waits before letting go", { adv: true }),
    pick("release_mode", "Release mode", 0, "Letting go", [[0, "As set above"], [1, "Automatic"]], { adv: true }),
    pick("detector", "Detector", 0, "Reacts to", [[0, "Peaks"], [1, "Average loudness (RMS)"]], { adv: true }),
    sp("rms_ms", "RMS time", "ms", 1, 100, 1, 25, "Averages over", { log: true, adv: true, when: { k: "detector", in: [1] } }),
    ...dynExtras(),
  ] },
};

// ---- EQ ----

export const EQ_BANDS = [1, 2, 3, 4, 5, 6] as const;
/** the default frequency of each band (eq.rs band_core!) */
export const BAND_DEF_HZ = [100, 500, 2500, 8000, 1000, 12000];
export const EQ_TYPES: [number, string, string][] = [
  [0, "Bell", "Bump"], [1, "Low shelf", "All lows"], [2, "High shelf", "All highs"], [3, "Notch", "Narrow cut"], [4, "Low cut", "Cut below"],
  [5, "High cut", "Cut above"], [6, "Band pass", "Only around"], [7, "Tilt", "Tilt"], [8, "All pass", "Phase only"],
];
export const EQ_SLOPES: [number, string][] = [[6, "6 dB/oct"], [12, "12 dB/oct"], [18, "18 dB/oct"], [24, "24 dB/oct"], [36, "36 dB/oct"], [48, "48 dB/oct"]];
export const EQ_LAWS: [number, string][] = [[0, "Constant"], [1, "Light"], [2, "Proportional"], [3, "Strong"], [4, "Hybrid"]];
export const EQ_PLACES: [number, string][] = [[0, "Stereo"], [1, "Left"], [2, "Right"], [3, "Mid"], [4, "Side"]];
/** which band types use which field (eq.rs GAIN_TYPES, Q_TYPES, SLOPE_TYPES, LAW_TYPES) */
export const EQ_USES = { gain: [0, 1, 2, 6, 7], q: [0, 1, 2, 3, 6, 8], slope: [4, 5], qlaw: [0] };

export interface EqBand { on: boolean; type: number; hz: number; gainDb: number; q: number; slope: number; qlaw: number; place: number }
type Params = Record<string, number | boolean | string | undefined>;
const num = (v: number | boolean | string | undefined, def: number) => (v === undefined ? def : Number(v));
/** band n (1..6) of an eq module's params; a param the engine has not been sent is at its default (a band starts off) */
export function eqBand(params: Params, n: number): EqBand {
  const p = (f: string, def: number) => num(params["b" + n + "_" + f], def);
  return { on: p("on", 0) === 1, type: p("type", 0), hz: p("freq_hz", BAND_DEF_HZ[n - 1]!), gainDb: p("gain_db", 0), q: p("q", 1), slope: p("slope", 12), qlaw: p("qlaw", 0), place: p("place", 0) };
}

/** what one band does at `hz`, in dB: the engine's own response (curves.ts) */
export const bandDb = (b: EqBand, hz: number): number => bandResponseDb(b, hz);
/** the whole EQ at `hz`: every band that is on, plus the output level, as the engine's "Total" curve (mono: left and mid bands count, right and side do not) */
export const eqResponseDb = (params: Params, hz: number, channels: 1 | 2 = 2): number => eqTotalDb(params, hz, channels);
/** true when the EQ changes the sound: a band that is on and does something, or an output level */
export function eqMoves(params: Params): boolean {
  if (num(params.output_db, 0) !== 0) return true;
  return EQ_BANDS.some((n) => { const b = eqBand(params, n); return b.on && (EQ_USES.gain.includes(b.type) ? b.gainDb !== 0 : b.type !== 8); });
}
export const fmtHz = (hz: number) => (hz >= 1000 ? (hz / 1000).toFixed(hz >= 10000 ? 0 : 1).replace(/\.0$/, "") + " kHz" : Math.round(hz) + " Hz");
