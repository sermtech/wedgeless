import { describe, expect, it } from "vitest";
import { arrangementPeaks, barSpan, blockForSection, blockSpans, formatTime, placeBlocks, playheadPosition, positionToX, regionAt, regions } from "./waveform";

const LEN = 8400000; // the sample song: 2:55 at 48 kHz
const SECTIONS = [
  { id: "intro", kind: "intro" as const, label: "Intro", start_sample: 48000, end_sample: 688000 },
  { id: "verse-1", kind: "verse" as const, label: "Verse 1", start_sample: 688000, end_sample: 1968000 },
  { id: "chorus-1", kind: "chorus" as const, label: "Chorus 1", start_sample: 1968000, end_sample: 3248000 },
];

describe("waveform geometry", () => {
  it("maps a sample position to x, clamping to the strip", () => {
    expect(positionToX(0, LEN, 1000)).toBe(0);
    expect(positionToX(LEN / 2, LEN, 1000)).toBe(500);
    expect(positionToX(LEN, LEN, 1000)).toBe(1000);
    expect(positionToX(LEN * 2, LEN, 1000)).toBe(1000);
    expect(positionToX(-5, LEN, 1000)).toBe(0);
  });
});

describe("a peak's bar on the strip", () => {
  const H = 255; // the bars' drawing area: one unit per bar, H units tall (a strip's own height works the same)

  it("spans nearly all of the strip and is centred on the middle", () => {
    const bar = barSpan(255, H);
    expect(bar.height).toBeGreaterThan(H - 3);
    expect(bar.top + bar.height / 2).toBeCloseTo(H / 2);
    expect(barSpan(300, H)).toEqual(bar); // a peak never reaches past the strip
  });

  it("draws a silence as a 1 px line on the middle", () => {
    expect(barSpan(0, H)).toEqual({ top: H / 2 - 0.5, height: 1 });
    expect(barSpan(-4, H)).toEqual({ top: H / 2 - 0.5, height: 1 });
  });

  it("centres a half peak with half of the height", () => {
    const bar = barSpan(128, H);
    expect(Math.abs(bar.height - (H - 2) / 2)).toBeLessThan(1);
    expect(bar.top + bar.height / 2).toBeCloseTo(H / 2);
  });
});

describe("a song's sections as regions", () => {
  it("gives each section its start and end fraction of the song, its label, and the current and looped flags", () => {
    const r = regions(SECTIONS, LEN, "verse-1", "chorus-1");
    expect(r.map((x) => [x.id, x.label])).toEqual([["intro", "Intro"], ["verse-1", "Verse 1"], ["chorus-1", "Chorus 1"]]);
    expect(r.map((x) => x.kind)).toEqual(["intro", "verse", "chorus"]); // the strip colours each by its kind
    expect(r[1]!.start).toBeCloseTo(688000 / LEN);
    expect(r[1]!.end).toBeCloseTo(1968000 / LEN);
    expect(r.map((x) => x.current)).toEqual([false, true, false]);
    expect(r.map((x) => x.looped)).toEqual([false, false, true]);
    expect(regions(SECTIONS, LEN, null, null).every((x) => !x.current && !x.looped)).toBe(true);
  });

  it("talks about the same regions for a fraction of the strip: the section under the click", () => {
    const r = regions(SECTIONS, LEN, null, null);
    expect(regionAt(r, 0.05)?.id).toBe("intro");
    expect(regionAt(r, 0.25)?.id).toBe("chorus-1");
    expect(regionAt(r, 0.9)).toBeNull(); // past the last marked section
  });
});

describe("the playhead between transport pushes", () => {
  it("moves 48 samples per millisecond from the last position the engine pushed", () => {
    expect(playheadPosition(3500000, 0)).toBe(3500000);
    expect(playheadPosition(3500000, 250)).toBe(3512000);
    expect(playheadPosition(0, 5000)).toBe(240000);
  });
});

describe("m:ss", () => {
  it("writes whole seconds with a two digit second part", () => {
    expect(formatTime(0)).toBe("0:00");
    expect(formatTime(83 * 48000)).toBe("1:23");
    expect(formatTime(303 * 48000)).toBe("5:03");
    expect(formatTime(47999)).toBe("0:00");
    expect(formatTime(-48000)).toBe("0:00");
  });
});

describe("an arrangement in arrangement time (CORE-API 11, 2026-11-30 player phase 5)", () => {
  // 72 bpm, 4 beats to a bar: one bar is 160000 samples; the first downbeat is the intro's start
  const SONG = { sections: SECTIONS, length_samples: LEN, first_downbeat_sample: 48000, tempo_map: [{ at_sample: 48000, bpm: 72, ts: [4, 4] as [number, number] }] };
  const BLOCKS = [
    { id: "b-intro", section_id: "intro" },
    { id: "b-verse", section_id: "verse-1" },
    { id: "b-chorus", section_id: "chorus-1" },
  ];

  it("places each block after the one before it, as a fraction of the whole arrangement", () => {
    const { blocks, length_samples } = placeBlocks(SECTIONS.map((s, i) => ({ id: BLOCKS[i]!.id, section_id: s.id, length_samples: s.end_sample - s.start_sample })));
    expect(length_samples).toBe(3248000 - 48000);
    expect(blocks.map((b) => Math.round(b.start * 100))).toEqual([0, 20, 60]);
    expect(blocks.map((b) => Math.round(b.end * 100))).toEqual([20, 60, 100]);
  });

  it("cuts each block's span from its section, trimmed on the block's own bar lines", () => {
    expect(blockSpans(SONG, BLOCKS).map((b) => [b.start_sample, b.end_sample]))
      .toEqual([[48000, 688000], [688000, 1968000], [1968000, 3248000]]);
    // bars 2 to 3 of Verse 1, counted inside the section: the second and the third bar
    expect(blockSpans(SONG, [{ id: "t", section_id: "verse-1", length_samples: 0, from_bar: 2, to_bar: 3 }]))
      .toEqual([{ id: "t", section_id: "verse-1", length_samples: 320000, start_sample: 688000 + 160000, end_sample: 688000 + 3 * 160000 }]);
  });

  it("leaves out a block whose section is gone", () => {
    expect(blockSpans(SONG, [{ id: "x", section_id: "gone", length_samples: 1000 }])).toEqual([]);
  });

  it("cuts the song's peaks by each block's span, in block order", () => {
    const peaks = Array.from({ length: 1000 }, (_, i) => i);
    const cut = arrangementPeaks({ length_samples: LEN, bins: 1000, peaks }, SECTIONS.map((s, i) => ({ id: "b" + i, section_id: s.id, start_sample: s.start_sample, end_sample: s.end_sample })));
    // Intro is bins 6..82 of the song, Verse 1 82..234, Chorus 1 234..387: in block order, the intro's shape comes first
    expect(cut.length).toBe(82 - 6 + (234 - 82) + (387 - 234));
    expect(cut[0]).toBe(6);
    expect(cut[cut.length - 1]).toBe(386);
  });

  it("names the block a queued jump by section lands on: the next one of that section, else the first", () => {
    const blocks = [
      { id: "b1", section_id: "intro" }, { id: "b2", section_id: "chorus-1" }, { id: "b3", section_id: "chorus-1" },
    ];
    expect(blockForSection(blocks, "chorus-1", 0)).toBe("b2");
    expect(blockForSection(blocks, "chorus-1", 1)).toBe("b3");
    expect(blockForSection(blocks, "chorus-1", 2)).toBe("b2"); // past the last one: the first of that section
    expect(blockForSection(blocks, "verse-1", 0)).toBeNull();
  });
});
