// One look for a song section, on the desk, the phone and the Library (CORE-API section 11): its quiet hue from the kind,
// and the short name a narrow strip shows when the label does not fit. The colours themselves live once per app, as the
// --k-<kind>-edge and --k-<kind>-tint variables of desk.css and phone.css; this file only names the class. Four quiet
// hues (verse 250, pre chorus 200, bridge 290, chorus 330) and one grey for the rest. Colour is never the only code: the
// label is always there.

import type { SectionKind } from "./protocol";

/** the letters a kind is shortened to: I, V, PC, C, B, Int, T, Vp, O */
const LETTERS: Record<SectionKind, string> = {
  intro: "I", verse: "V", pre_chorus: "PC", chorus: "C", bridge: "B",
  interlude: "Int", tag: "T", vamp: "Vp", outro: "O", custom: "",
};

/** the short name of a section: its kind's letters and the number its label carries ("Verse 1" is "V1"); a custom
 * section keeps the first three letters of its label ("Final chorus" is "Fin"). Empty when there is nothing to show. */
export function shortLabel(label: string, kind: SectionKind): string {
  if (kind === "custom") return label.trim().slice(0, 3);
  const n = /\d+/.exec(label);
  return LETTERS[kind] + (n ? n[0] : "");
}

/** a section's look: the class both apps colour it by, and the short label for its own kind */
export function sectionStyle(kind: SectionKind): { cls: string; short: (label: string) => string } {
  return { cls: "k-" + kind, short: (label) => shortLabel(label, kind) };
}

/** true for a label of more than eight characters: it needs a wider section before the full label fits (the strips' CSS
 * says how wide), so a narrow one shows the short name instead */
export const longLabel = (label: string) => label.length > 8;
