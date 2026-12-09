// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import { MODS, eqResponseDb } from "./modules";

afterEach(cleanup);
const openTab = async (chip: string) => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="mix" />);
  const user = userEvent.setup();
  await user.click(screen.getByLabelText("Snare " + chip + " settings"));
  return { fake, user, insp: within(screen.getByLabelText("Inspector")) };
};

describe("EQ in the inspector", () => {
  it("shows all six bands (on, type, frequency, gain, Q) even for the ones the engine has not been sent yet, and each sends the engine's own param name", async () => {
    const { fake, user, insp } = await openTab("EQ");
    const bands = within(insp.getByRole("table", { name: "EQ bands" }));
    for (const n of [1, 2, 3, 4, 5, 6]) {
      expect(bands.getByLabelText("Band " + n + " on")).toBeTruthy();
      expect(bands.getByLabelText("Band " + n + " type")).toBeTruthy();
      expect(bands.getByLabelText("Band " + n + " freq")).toBeTruthy();
    }
    expect((bands.getByLabelText("Band 6 freq") as HTMLInputElement).value).toBe("12000"); // eq.rs default of band 6
    expect((bands.getByLabelText("Band 5 on") as HTMLInputElement).checked).toBe(false);   // a band starts off
    await user.click(bands.getByLabelText("Band 5 on"));
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "eq", "b5_on", 1]));
    await user.selectOptions(bands.getByLabelText("Band 5 type"), "2");
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "eq", "b5_type", 2]));
    const gain = bands.getByLabelText("Band 5 gain");
    await user.clear(gain); await user.type(gain, "6{Enter}");
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "eq", "b5_gain_db", 6]));
    // a cut type has a slope and no gain or Q
    await user.selectOptions(bands.getByLabelText("Band 3 type"), "4");
    await waitFor(() => expect(bands.queryByLabelText("Band 3 gain")).toBeNull());
    await user.selectOptions(bands.getByLabelText("Band 3 slope"), "24");
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "eq", "b3_slope", 24]));
  });

  it("draws the response curve and says what it shows", async () => {
    const { user, insp } = await openTab("EQ");
    expect(insp.getByTestId("eq-curve").getAttribute("aria-label")).toContain("band 1");
    const flat = insp.getByTestId("eq-curve").querySelector("polyline")!.getAttribute("points");
    const gain = insp.getByLabelText("Band 2 gain");
    await user.clear(gain); await user.type(gain, "9{Enter}");
    await waitFor(() => expect(insp.getByTestId("eq-curve").getAttribute("aria-label")).toContain("band 2 +9 dB at 500 Hz"));
    expect(insp.getByTestId("eq-curve").querySelector("polyline")!.getAttribute("points")).not.toBe(flat);
  });

  it("the curve maths: a bell lifts at its frequency and leaves the far ends alone; a band that is off does nothing", () => {
    const p = { b2_on: 1, b2_type: 0, b2_freq_hz: 1000, b2_gain_db: 6, b2_q: 1 };
    expect(eqResponseDb(p, 1000)).toBeCloseTo(6, 1);
    expect(Math.abs(eqResponseDb(p, 30))).toBeLessThan(0.2);
    expect(eqResponseDb({ ...p, b2_on: 0 }, 1000)).toBe(0);
    expect(eqResponseDb({ b1_on: 1, b1_type: 4, b1_freq_hz: 100, b1_slope: 24 }, 50)).toBeCloseTo(-24, 0); // low cut, 24 dB/oct, one octave down
    expect(eqResponseDb({ b1_on: 1, b1_type: 2, b1_freq_hz: 1000, b1_gain_db: -8, b1_q: 0.7 }, 16000)).toBeCloseTo(-8, 0); // high shelf
  });
});

describe("every parameter of a module is in its panel", () => {
  // the names wl-dsp declares (engine/crates/wl-dsp/src/modules/*.rs PARAMS, keyfilter.rs, stereo.rs)
  const DSP: Record<string, string[]> = {
    trim: ["gain_db", "invert"],
    cut: ["hp_hz", "hp_slope", "lp_hz", "lp_slope", "hp_type", "lp_type"],
    gate: ["threshold_db", "hysteresis_db", "range_db", "attack_ms", "hold_ms", "release_ms", "mode", "ratio", "knee_db", "sc_hp_hz", "sc_hp_slope", "sc_lp_hz", "sc_lp_slope", "link_pct", "ms_focus"],
    comp: ["threshold_db", "ratio", "knee_db", "attack_ms", "release_ms", "makeup_db", "range_db", "hold_ms", "detector", "rms_ms", "release_mode", "mix_pct", "sc_hp_hz", "sc_hp_slope", "sc_lp_hz", "sc_lp_slope", "link_pct", "ms_focus"],
  };
  it.each(Object.keys(DSP))("%s", (m) => {
    expect(MODS[m]!.params.map((s) => s.k).sort()).toEqual([...DSP[m]!].sort());
  });

  it("the gate shows the expander's ratio only in expander mode, and a pick sends the step value", async () => {
    const { fake, user, insp } = await openTab("Gate");
    expect(insp.getByText("Closes this much lower than it opens")).toBeTruthy();
    expect(insp.queryByText("How steeply it turns down")).toBeNull();
    await user.selectOptions(insp.getByLabelText("Mode"), "1");
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "gate", "mode", 1]));
    expect(await insp.findByText("How steeply it turns down")).toBeTruthy();
    expect(insp.queryByText("Closes this much lower than it opens")).toBeNull();
  });

  it("the gate and the compressor draw their transfer curve, and it moves when the threshold moves", async () => {
    const { user, insp } = await openTab("Comp");
    const pts = () => insp.getByTestId("transfer-curve").querySelector("polyline.curve")!.getAttribute("points");
    const before = pts();
    const thr = insp.getByLabelText("Threshold");
    await user.clear(thr); await user.type(thr, "-30{Enter}");
    await waitFor(() => expect(pts()).not.toBe(before));
    await user.click(insp.getByRole("tab", { name: "Gate" }));
    expect(insp.getByTestId("transfer-curve").getAttribute("aria-label")).toContain("Gate curve: threshold -40 dB");
  });

  it("the compressor's rarely used settings sit behind More settings and Show numbers names the engine's parameter", async () => {
    const { fake, user, insp } = await openTab("Comp");
    expect(insp.getByText("How much of the squeezed sound").closest("details")).not.toBeNull();
    fireEvent.change(insp.getByLabelText("Mix"), { target: { value: "50" } });
    fireEvent.blur(insp.getByLabelText("Mix"));
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "comp", "mix_pct", 50]));
    expect(insp.queryByText(/mix_pct/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Show numbers" }));
    expect(insp.getByText(/mix_pct, 0 to 100 %/)).toBeTruthy();
  });

  it("the cuts panel has the high cut too", async () => {
    const { fake, user, insp } = await openTab("Cut");
    await user.selectOptions(insp.getByLabelText("High slope"), "12");
    await waitFor(() => expect(fake.callsOf("setStrip").at(-1)?.args).toEqual([2, "cut", "lp_slope", 12]));
  });
});
