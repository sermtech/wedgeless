// The curves the inspector draws, computed as wl-dsp computes them: the EQ's magnitude at 48 kHz (the engine always runs at 48 kHz) and the static transfer curve of the compressor,
// expander, gate and ducker. Pure functions, no React.
//
// Matched in dsp/engine/src/modules/eq.rs: Band::response_db (the curve the engine reports), design_band, Prep::new, Blt::new,
// vaneev (bell, notch, band pass), bell_skew, band_pass_skew, high_shelf_boost with design_shelf (Vicanek matched shelves, the
// cookbook fallback), design_tilt, solve4, design_all_pass, effective_q (the Q law), and Eq::curves (what "Total" sums); in
// dsp/engine/src/filters.rs: shape, prewarp, magnitude_db (the cut bands, Butterworth). In modules/compressor.rs: reduction_db,
// slope_of and Compressor::curves ("Static"); in modules/gate.rs: Gate::curves ("Static", expander only; gate and ducker have
// only level marks there, so their step is drawn here from their open level and range: our reading).
// The design tables are in eqtables.ts. curves.test.ts checks every type against numbers the engine itself printed.

import { BP_Q, BP_RS, BP_WN, RS, RS_GAIN_DB, RS_LN_Q, RS_WN, TILT_GAIN_DB, TILT_NODES, TILT_WN } from "./eqtables";

const FS = 48000;
const MAX_FREQ_SHARE = 0.45;
const DB_FLOOR = -200;
const IDENTITY_DB = 1e-6;
const SHELF_Q_MIN = 0.3, SHELF_Q_MAX = 0.7071;
const SHELF_BISECTIONS = 12, SHELF_SCAN_STEPS = 16;
const NOMINAL_RS = 2.0;
const TILT_MIN_HZ = 50, TILT_MAX_HZ = 10000;
const Q_MIN = 0.1, Q_MAX = 20;

type Coefs = [number, number, number, number, number];
type Params = Record<string, number | boolean | string | undefined>;
const num = (v: number | boolean | string | undefined, def: number) => (v === undefined ? def : Number(v));
const floorDb = (db: number) => (db > DB_FLOOR ? db : DB_FLOOR);
const dbGain = (db: number) => Math.pow(10, db / 20);
const IDENTITY: Coefs = [1, 0, 0, 0, 0];

/** the band fields a response needs (modules.ts EqBand has them all) */
export interface BandSpec { type: number; hz: number; gainDb: number; q: number; slope: number; qlaw: number }

const LN_TILT_WN = TILT_WN.map(Math.log);
const LN_TILT_NODES = TILT_NODES.map((row) => row.map((nodes) => nodes.map(Math.log)));
const LN_BP_WN = BP_WN.map(Math.log);
const LN_BP_Q = BP_Q.map(Math.log);

/** the lower node and the fraction to the next one of v on an ascending axis, v clamped to the axis */
function axisPosition(axis: number[], v: number): [number, number] {
  const last = axis.length - 1;
  v = Math.min(axis[last]!, Math.max(axis[0]!, v));
  let i = 0;
  while (i + 1 < last && axis[i + 1]! <= v) i++;
  const lo = axis[i]!, hi = axis[i + 1]!;
  return [i, Math.min(1, Math.max(0, (v - lo) / (hi - lo)))];
}

const inside = (c1: number, c2: number) => Math.abs(c2) < 1 && Math.abs(c1) < 1 + c2;
function realisable(c: Coefs, zeros: boolean): boolean {
  return c.every(Number.isFinite) && inside(c[3], c[4]) && (!zeros || (c[0] !== 0 && inside(c[1] / c[0], c[2] / c[0])));
}
/** b and a swapped, divided by the new b0: the exact inverse of a minimum-phase design */
const invert = (c: Coefs): Coefs => [1 / c[0], c[3] / c[0], c[4] / c[0], c[1] / c[0], c[2] / c[0]];

// ---- Vaneev's BLT-domain design: bell, notch, band pass ----

interface Blt { xp: number; xb: number; spread: number; wn: [number, number]; lq: [number, number] }
function blt(fp: number, q: number, table: boolean): Blt {
  fp = Math.min(0.4999999, Math.max(1e-9, fp));
  const u = 1 / (2 * q);
  const fb = fp / (Math.sqrt(1 + u * u) + u);
  const fp2 = fp * fp;
  return {
    xp: Math.tan(Math.PI * fp) ** 2, xb: Math.tan(Math.PI * fb) ** 2, spread: (fp2 - fb * fb) / (fb * (0.25 - fp2)),
    wn: table ? axisPosition(RS_WN, 2 * fp) : [0, 0], lq: table ? axisPosition(RS_LN_Q, Math.log(q)) : [0, 0],
  };
}

type Family = { kind: "peak"; g: number } | { kind: "bandpass" } | { kind: "notch" };
function vaneev(b: Blt, rs: number, family: Family): Coefs | null {
  const r = b.spread / rs;
  const y = r * r;
  const { xp, xb } = b;
  let v2: number, gn: number, gb: number, gp: number, dc: boolean;
  if (family.kind === "peak") { const g = family.g; v2 = g / (g + y); gn = (1 + g * y) * v2; gb = g; gp = g * g; dc = true; }
  else if (family.kind === "bandpass") { v2 = 1 / (1 + y); gn = y * v2; gb = 0.5; gp = 1; dc = false; }
  else { v2 = 1 / (1 + y); gn = v2; gb = 0.5; gp = 0; dc = true; }
  const w = xp * Math.sqrt(v2);
  const g0w = dc ? w : 0;
  gn = Math.sqrt(gn);
  const r1 = (gp * (w - xp) ** 2 - (g0w - gn * xp) ** 2) / xp;
  const r2 = (gb * (w - xb) ** 2 - (g0w - gn * xb) ** 2) / xb;
  const bigA2 = (r1 - r2) / (gb - gp);
  let bigB2 = r2 + gb * bigA2;
  if (family.kind === "notch") bigB2 = Math.max(0, bigB2);
  const zerosOk = bigB2 > 0 || family.kind === "notch";
  if (!(bigA2 > 0 && bigB2 >= 0 && zerosOk)) return null;
  const a = Math.sqrt(bigA2), bb = Math.sqrt(bigB2);
  const a0 = 1 + w + a;
  const c: Coefs = [(gn + g0w + bb) / a0, (2 * (g0w - gn)) / a0, (gn + g0w - bb) / a0, (2 * (w - 1)) / a0, (1 + w - a) / a0];
  return c.every(Number.isFinite) ? c : null;
}

/** rs(wn, Q, |g|): trilinear in the table */
function bellSkew([i, ti]: [number, number], [j, tj]: [number, number], gainDb: number): number {
  const [k, tk] = axisPosition(RS_GAIN_DB, gainDb);
  let rs = 0;
  for (const [di, wi] of [[0, 1 - ti], [1, ti]] as const)
    for (const [dj, wj] of [[0, 1 - tj], [1, tj]] as const)
      for (const [dk, wk] of [[0, 1 - tk], [1, tk]] as const) rs += wi * wj * wk * RS[i + di]![j + dj]![k + dk]!;
  return rs;
}

function bandPassSkew([i, ti]: [number, number], [j, tj]: [number, number]): number {
  return (1 - ti) * (1 - tj) * BP_RS[i]![j]! + ti * (1 - tj) * BP_RS[i + 1]![j]! + (1 - ti) * tj * BP_RS[i]![j + 1]! + ti * tj * BP_RS[i + 1]![j + 1]!;
}

function designBell(f0: number, gainDb: number, q: number): Coefs | null {
  const b = blt(f0 / FS, q, true);
  const magnitude = Math.abs(gainDb);
  if (!(magnitude >= IDENTITY_DB)) return IDENTITY;
  const g = dbGain(magnitude);
  const rs = bellSkew(b.wn, b.lq, magnitude);
  let boost = vaneev(b, rs, { kind: "peak", g });
  if (!boost || !realisable(boost, true)) { boost = vaneev(b, NOMINAL_RS, { kind: "peak", g }); if (boost && !realisable(boost, true)) boost = null; }
  if (!boost) return null;
  return gainDb < 0 ? invert(boost) : boost;
}

function designBandPass(f0: number, gainDb: number, q: number): Coefs | null {
  const b = blt(f0 / FS, q, false);
  const rs = bandPassSkew(axisPosition(LN_BP_WN, Math.log((2 * f0) / FS)), axisPosition(LN_BP_Q, Math.log(q)));
  let c = vaneev(b, rs, { kind: "bandpass" });
  if (!c || !realisable(c, false)) c = vaneev(b, NOMINAL_RS, { kind: "bandpass" });
  if (!c) return null;
  const gain = dbGain(gainDb);
  return [c[0] * gain, c[1] * gain, c[2] * gain, c[3], c[4]];
}

// ---- Vicanek's matched shelves ----

/** spectral factorisation of |H|^2 = (B0 + B1 ...) / (A0 + A1 ...) with A0 = B0 = 1 */
function factor(bigA1: number, bigA2: number, bigB1: number, bigB2: number): Coefs | null {
  const side = (p1: number, p2: number): [number, number, number] | null => {
    if (!(p1 >= 0)) return null;
    const w = (1 + Math.sqrt(p1)) / 2;
    const disc = w * w + p2;
    if (!(disc >= 0)) return null;
    const p0 = (w + Math.sqrt(disc)) / 2;
    return [p0, (1 - Math.sqrt(p1)) / 2, -p2 / (4 * p0)];
  };
  const a = side(bigA1, bigA2), b = side(bigB1, bigB2);
  if (!a || !b) return null;
  return [b[0] / a[0], b[1] / a[0], b[2] / a[0], a[1] / a[0], a[2] / a[0]];
}

function cookbookHighShelfBoost(w0: number, a: number, q: number): Coefs {
  const cos = Math.cos(w0), alpha = Math.sin(w0) / (2 * q);
  const edge = 2 * Math.sqrt(a) * alpha;
  const a0 = a + 1 - (a - 1) * cos + edge;
  return [
    (a * (a + 1 + (a - 1) * cos + edge)) / a0, (-2 * a * (a - 1 + (a + 1) * cos)) / a0, (a * (a + 1 + (a - 1) * cos - edge)) / a0,
    (2 * (a - 1 - (a + 1) * cos)) / a0, (a + 1 - (a - 1) * cos - edge) / a0,
  ];
}

/** the matched high-shelf boost: DC 1, high-frequency gain a^2, the largest realisable Nyquist skew in [0.5, 1] */
function highShelfBoost(fc: number, q: number, a: number): Coefs | null {
  const points = [fc / Math.sqrt(0.16 + 1.543 * fc * fc), fc / Math.sqrt(0.947 + 3.806 * fc * fc)];
  const phis = points.map((f) => Math.sin((Math.PI * f) / 2) ** 2);
  const x = [points[0]! / fc, points[1]! / fc, 1 / fc];
  const termsDelta = (4 * (1 / (q * q) - 2)) / (Math.PI * fc) ** 2;
  const root = Math.sqrt(a);
  const h = (xx: number) => {
    const top = (a - a * a * xx * xx) ** 2 + ((a * root * xx) / q) ** 2;
    const bottom = (a - xx * xx) ** 2 + ((root * xx) / q) ** 2;
    return top / bottom;
  };
  const delta = (a - 1 / a) * termsDelta;
  const hs = [h(x[0]!), h(x[1]!)];
  const nyquist = h(x[2]!);
  const solve = (skew: number): Coefs | null => {
    const hny = nyquist * skew;
    const row = (i: number): [[number, number], number] => {
      const p = phis[i]!, hi = hs[i]!;
      return [[p * (1 - p) * (hi - 1), p * p * (hi - hny)], (1 - p) * (1 - hi) + delta * p * (1 - p)];
    };
    const [m0, r0] = row(0), [m1, r1] = row(1);
    const det = m0[0] * m1[1] - m0[1] * m1[0];
    const alpha1 = (r0 * m1[1] - m0[1] * r1) / det;
    const alpha2 = (m0[0] * r1 - r0 * m1[0]) / det;
    const beta1 = alpha1 + delta, beta2 = hny * alpha2;
    const c = factor(alpha2, (alpha1 - alpha2) / 4, beta2, (beta1 - beta2) / 4);
    return c && realisable(c, true) ? c : null;
  };
  const one = solve(1);
  if (one) return one;
  let first = 0, best: Coefs | null = null;
  for (let k = 1; k <= SHELF_SCAN_STEPS; k++) {
    const skew = 1 - (k / SHELF_SCAN_STEPS) * 0.5;
    const c = solve(skew);
    if (c) { first = skew; best = c; break; }
  }
  if (best) {
    let lo = first, hi = first + 0.5 / SHELF_SCAN_STEPS;
    for (let n = 0; n < SHELF_BISECTIONS; n++) {
      const mid = 0.5 * (lo + hi);
      const c = solve(mid);
      if (c) { lo = mid; best = c; } else hi = mid;
    }
    return best;
  }
  const c = cookbookHighShelfBoost(Math.PI * fc, a, q);
  return realisable(c, true) ? c : null;
}

function designShelf(type: number, f0: number, gainDb: number, q: number): Coefs | null {
  const magnitude = Math.abs(gainDb);
  if (!(magnitude >= IDENTITY_DB)) return IDENTITY;
  const fc = f0 / (FS / 2);
  const a = dbGain(magnitude / 2);
  const boost = highShelfBoost(fc, Math.min(SHELF_Q_MAX, Math.max(SHELF_Q_MIN, q)), a);
  if (!boost) return null;
  const g = a * a;
  const scale = (c: Coefs, s: number): Coefs => [c[0] * s, c[1] * s, c[2] * s, c[3], c[4]];
  if (type === 2) return gainDb > 0 ? boost : invert(boost);
  return gainDb > 0 ? scale(invert(boost), g) : scale(boost, 1 / g);
}

// ---- tilt and all pass ----

/** x of the 4 x 4 system whose rows are [m0, m1, m2, m3, r], by Gaussian elimination with partial pivoting */
function solve4(m: number[][]): number[] | null {
  for (let col = 0; col < 4; col++) {
    let pivot = col;
    for (let r = col + 1; r < 4; r++) if (Math.abs(m[r]![col]!) > Math.abs(m[pivot]![col]!)) pivot = r;
    [m[col], m[pivot]] = [m[pivot]!, m[col]!];
    const p = m[col]![col]!;
    if (!(p !== 0)) return null;
    for (let row = col + 1; row < 4; row++) {
      const f = m[row]![col]! / p;
      for (let j = col; j < 5; j++) m[row]![j]! -= f * m[col]![j]!;
    }
  }
  const x = [0, 0, 0, 0];
  for (let row = 3; row >= 0; row--) {
    let s = m[row]![4]!;
    for (let j = row + 1; j < 4; j++) s -= m[row]![j]! * x[j]!;
    x[row] = s / m[row]![row]!;
  }
  return x.every(Number.isFinite) ? x : null;
}

function designTilt(f0: number, gainDb: number): Coefs | null {
  const wn = Math.min(Math.max(f0, TILT_MIN_HZ), Math.min(TILT_MAX_HZ, MAX_FREQ_SHARE * FS)) / (FS / 2);
  const [i, ti] = axisPosition(LN_TILT_WN, Math.log(wn));
  const magnitude = Math.abs(gainDb);
  if (!(magnitude >= IDENTITY_DB)) return IDENTITY;
  const a = dbGain(magnitude / 2);
  const a2 = a * a, h0 = 1 / (a * a);
  const [k, tk] = axisPosition(TILT_GAIN_DB, magnitude);
  const rows: number[][] = [];
  for (let n = 0; n < 4; n++) {
    const lnNu = (1 - ti) * (1 - tk) * LN_TILT_NODES[i]![k]![n]! + ti * (1 - tk) * LN_TILT_NODES[i + 1]![k]![n]!
      + (1 - ti) * tk * LN_TILT_NODES[i]![k + 1]![n]! + ti * tk * LN_TILT_NODES[i + 1]![k + 1]![n]!;
    const nu = Math.exp(lnNu);
    const phi = Math.sin((Math.PI * nu) / 2) ** 2;
    const x2 = (nu / wn) ** 2;
    const h = (a2 * (x2 + h0)) / (x2 + a2);
    rows.push([1, phi, -h, -h * phi, (h - h0) / phi]);
  }
  const s = solve4(rows);
  if (!s) return null;
  const [n1, n2, d1, d2] = s as [number, number, number, number];
  const c = factor(1 + d1 + d2, -d2 / 4, 1 + (n1 + n2) / h0, -n2 / (4 * h0));
  if (!c) return null;
  const boost: Coefs = [c[0] / a, c[1] / a, c[2] / a, c[3], c[4]];
  if (!realisable(boost, true)) return null;
  return gainDb < 0 ? invert(boost) : boost;
}

function designAllPass(w0: number, q: number): Coefs {
  const alpha = Math.sin(w0) / (2 * q);
  const a1 = (-2 * Math.cos(w0)) / (1 + alpha), a2 = (1 - alpha) / (1 + alpha);
  return [a2, a1, 1, a1, a2];
}

/** the effective Q of a band: bells follow the Q law, other types use Q as is */
function effectiveQ(type: number, law: number, gainDb: number, q: number): number {
  if (type !== 0) return q;
  const x = (Math.abs(gainDb) + 3) / 15;
  let scale: number;
  if (law === 1) scale = Math.sqrt(x);
  else if (law === 2) scale = x;
  else if (law === 3) scale = x * Math.sqrt(x);
  else if (law === 4 && gainDb >= 0) scale = x;
  else return q;
  return Math.min(Q_MAX, Math.max(Q_MIN, q * scale));
}

/** [b0, b1, b2, a1, a2] of a biquad band (types 0..3, 6..8); null when the engine finds no stable design */
function designBand(b: BandSpec): Coefs | null {
  const f0 = Math.min(b.hz, MAX_FREQ_SHARE * FS);
  const q = effectiveQ(b.type, b.qlaw, b.gainDb, b.q);
  switch (b.type) {
    case 0: return designBell(f0, b.gainDb, q);
    case 1: case 2: return designShelf(b.type, f0, b.gainDb, q);
    case 3: return vaneev(blt(f0 / FS, q, false), NOMINAL_RS, { kind: "notch" });
    case 6: return designBandPass(f0, b.gainDb, q);
    case 7: return designTilt(f0, b.gainDb);
    case 8: return designAllPass((2 * Math.PI * f0) / FS, q);
    default: return null;
  }
}

/** the cut bands' Butterworth cascade: magnitude in dB (filters.rs magnitude_db) */
function cutDb(b: BandSpec, hz: number): number {
  const order = Math.min(16, Math.max(0, Math.round(b.slope / 6)));
  const firsts = order % 2, seconds = Math.floor(order / 2);
  const g = Math.tan((Math.PI * Math.min(MAX_FREQ_SHARE * FS, Math.max(1e-3, b.hz))) / FS);
  const w = Math.tan((Math.PI * hz) / FS) / g;
  const high = b.type === 4;
  const w2 = high ? 1 / (w * w) : w * w;
  let db = -10 * firsts * Math.log10(1 + w2);
  for (let j = 0; j < seconds; j++) {
    const k = 2 * Math.sin(((2 * j + 1) * Math.PI) / (2 * order));
    db -= 10 * Math.log10((1 - w2) ** 2 + k * k * w2);
  }
  return db;
}

/** one band's magnitude in dB at hz, as the engine reports it; 0 for a type that does nothing or a band the engine could not design */
export function bandResponseDb(b: BandSpec, hz: number): number {
  if (b.type === 4 || b.type === 5) return cutDb(b, hz);
  const c = designBand(b);
  if (!c) return 0;
  const [b0, b1, b2, a1, a2] = c;
  const w = (2 * Math.PI * hz) / FS;
  const c1 = Math.cos(w), s1 = Math.sin(w), c2 = Math.cos(2 * w), s2 = Math.sin(2 * w);
  const nr = b0 + b1 * c1 + b2 * c2, ni = b1 * s1 + b2 * s2;
  const dr = 1 + a1 * c1 + a2 * c2, di = a1 * s1 + a2 * s2;
  return 10 * Math.log10((nr * nr + ni * ni) / (dr * dr + di * di));
}

/**
 * the engine's "Total" EQ curve at hz: output_db plus every band that is on. Stereo placement as Eq::curves has it: on a stereo
 * channel only the bands placed on both sides (place 0) count in the total; on a mono channel left and mid count as stereo and
 * right and side do nothing.
 */
export function eqTotalDb(params: Params, hz: number, channels: 1 | 2 = 2): number {
  let db = num(params.output_db, 0);
  for (const n of [1, 2, 3, 4, 5, 6]) {
    const p = (f: string, def: number) => num(params["b" + n + "_" + f], def);
    if (p("on", 0) < 0.5) continue;
    const place = p("place", 0);
    if (channels === 1 ? place === 2 || place === 4 : place !== 0) continue;
    db += bandResponseDb({ type: p("type", 0), hz: p("freq_hz", [100, 500, 2500, 8000, 1000, 12000][n - 1]!), gainDb: p("gain_db", 0), q: p("q", 1), slope: p("slope", 12), qlaw: p("qlaw", 0) }, hz);
  }
  return floorDb(db);
}

// ---- dynamics: static transfer curves ----

/** compressor.rs reduction_db: the quadratic soft knee (Giannoulis, Massberg and Reiss), dB of reduction for an input level */
function reductionDb(levelDb: number, thresholdDb: number, slope: number, kneeDb: number): number {
  const over = levelDb - thresholdDb;
  if (2 * over < -kneeDb) return 0;
  if (kneeDb > 0 && 2 * Math.abs(over) <= kneeDb) { const into = over + kneeDb / 2; return (slope * into * into) / (2 * kneeDb); }
  return slope * over;
}

/** the compressor's "Static" curve: input in + makeup - min(reduction, range), blended by mix as the audio is */
export function compStaticDb(params: Params, inDb: number): number {
  const ratio = num(params.ratio, 3);
  const slope = ratio >= 100 ? 1 : 1 - 1 / ratio;
  const makeup = num(params.makeup_db, 0), mix = num(params.mix_pct, 100) / 100;
  const reduction = Math.min(reductionDb(inDb, num(params.threshold_db, -18), slope, num(params.knee_db, 6)), num(params.range_db, 60));
  return floorDb(inDb + 20 * Math.log10(1 - mix + mix * Math.pow(10, (makeup - reduction) / 20)));
}

/** the expander's "Static" curve: the compressor's knee mirrored (gate.rs Gate::curves) */
export function expanderStaticDb(params: Params, inDb: number): number {
  const reduction = Math.max(0, Math.min(reductionDb(num(params.threshold_db, -40), inDb, num(params.ratio, 2) - 1, num(params.knee_db, 0)), num(params.range_db, 40)));
  return floorDb(inDb - reduction);
}

/** the gate module's static curve by its mode: expander as the engine draws it; gate and ducker as a step at the threshold (our reading of open and range) */
export function gateStaticDb(params: Params, inDb: number): number {
  const mode = num(params.mode, 0);
  if (mode === 1) return expanderStaticDb(params, inDb);
  const open = inDb >= num(params.threshold_db, -40);
  const reduced = mode === 2 ? open : !open;
  return floorDb(reduced ? inDb - num(params.range_db, 40) : inDb);
}
