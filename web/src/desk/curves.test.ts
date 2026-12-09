import { describe, expect, it } from "vitest";
import { compStaticDb, eqTotalDb, expanderStaticDb, gateStaticDb } from "./curves";
import ref from "./curves.reference.json";

// curves.reference.json: what wl-dsp itself answers through Module::curves ("Total" for the eq,
// "Static" for the expander and the compressor) at 48 kHz, on curve_axes(48000, 64) frequencies and curve_axes(48000, 41)
// input levels. Made by an example program run against that commit; see the header of curves.ts.
type P = Record<string, number | undefined>;

describe("EQ curve is the engine's own response", () => {
  it.each(ref.eq.map((e) => [e.name, e] as const))("%s matches the engine within 0.01 dB at every point", (_name, e) => {
    ref.eqFreq.forEach((hz, i) => {
      const got = eqTotalDb(e.params as P, hz);
      expect(Math.abs(got - e.db[i]!), "at " + hz.toFixed(1) + " Hz: ours " + got.toFixed(3) + ", engine " + e.db[i]).toBeLessThan(0.01);
    });
  });

  it("a band the engine places on one side only is left out of the stereo total; on a mono channel left and mid count and right and side do nothing", () => {
    const p = { b1_on: 1, b1_type: 0, b1_freq_hz: 1000, b1_gain_db: 6, b1_q: 1 };
    expect(eqTotalDb({ ...p, b1_place: 1 }, 1000)).toBeCloseTo(0, 6);
    expect(eqTotalDb({ ...p, b1_place: 1 }, 1000, 1)).toBeCloseTo(6, 1);
    expect(eqTotalDb({ ...p, b1_place: 4 }, 1000, 1)).toBeCloseTo(0, 6);
  });
});

describe("dynamics transfer curves are the engine's static curves", () => {
  it("the compressor at threshold + 10 dB with ratio 4 and no knee turns 10 dB into 2.5 dB over the threshold", () => {
    const out = compStaticDb({ threshold_db: -18, ratio: 4, knee_db: 0 }, -8);
    expect(out).toBeCloseTo(-15.5, 6);
  });

  it.each(ref.dyn.map((d) => [d.module + " " + d.name, d] as const))("%s matches the engine within 0.01 dB", (_name, d) => {
    ref.dynIn.forEach((x, i) => {
      const got = d.module === "gate" ? expanderStaticDb(d.params as P, x) : compStaticDb(d.params as P, x);
      expect(Math.abs(got - d.out[i]!), "in " + x + " dB").toBeLessThan(0.01);
    });
  });

  it("a gate shuts by its range below the threshold and a ducker turns down by its range above it", () => {
    expect(gateStaticDb({ mode: 0, threshold_db: -40, range_db: 30 }, -50)).toBe(-80);
    expect(gateStaticDb({ mode: 0, threshold_db: -40, range_db: 30 }, -30)).toBe(-30);
    expect(gateStaticDb({ mode: 2, threshold_db: -20, range_db: 12 }, -10)).toBe(-22);
    expect(gateStaticDb({ mode: 2, threshold_db: -20, range_db: 12 }, -30)).toBe(-30);
  });
});
