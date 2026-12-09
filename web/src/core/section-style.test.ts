// One look for a song section on the desk, the phone and the Library (CORE-API section 11): its quiet hue from the kind,
// and the short name a narrow strip shows when the full label does not fit.
import { describe, expect, it } from "vitest";
import { sectionStyle, shortLabel } from "./section-style";

describe("the short name of a section", () => {
  it("names each kind by its letters and keeps the number the label carries", () => {
    expect(shortLabel("Intro", "intro")).toBe("I");
    expect(shortLabel("Verse 1", "verse")).toBe("V1");
    expect(shortLabel("Verse 12", "verse")).toBe("V12");
    expect(shortLabel("Pre-Chorus 1", "pre_chorus")).toBe("PC1");
    expect(shortLabel("Chorus 2", "chorus")).toBe("C2");
    expect(shortLabel("Bridge", "bridge")).toBe("B");
    expect(shortLabel("Interlude", "interlude")).toBe("Int");
    expect(shortLabel("Tag", "tag")).toBe("T");
    expect(shortLabel("Vamp 2", "vamp")).toBe("Vp2");
    expect(shortLabel("Outro", "outro")).toBe("O");
  });

  it("keeps the first three letters of a custom section's label", () => {
    expect(shortLabel("Final chorus tag", "custom")).toBe("Fin");
    expect(shortLabel("Breakdown 2", "custom")).toBe("Bre");
    expect(shortLabel("  turn  ", "custom")).toBe("tur"); // the label's own spaces are not letters of it
  });

  it("falls back to the kind's letters when the label carries no word of its own", () => {
    expect(shortLabel("", "verse")).toBe("V");
    expect(shortLabel("   ", "custom")).toBe("");
  });
});

describe("a section's look", () => {
  it("gives each kind its own class, the same one the Library's timeline uses", () => {
    expect(sectionStyle("chorus").cls).toBe("k-chorus");
    expect(sectionStyle("pre_chorus").cls).toBe("k-pre_chorus");
    expect(sectionStyle("custom").cls).toBe("k-custom");
  });

  it("carries its own short label, so a caller needs the kind once", () => {
    expect(sectionStyle("bridge").short("Bridge 2")).toBe("B2");
  });
});
