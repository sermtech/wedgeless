import { describe, expect, it } from "vitest";
import { barAt, barsIn, parseSectionsText, sampleAt, type BarsSong } from "./sections-text";

/** 72 bpm, 4/4, first downbeat at 1 s, 175 s long: a bar is 160000 samples, the song ends at bar 53 */
const SONG: BarsSong = {
  length_samples: 8_400_000, first_downbeat_sample: 48_000,
  tempo_map: [{ at_sample: 48_000, bpm: 72, ts: [4, 4] }],
};
/** 4/4: 120 bpm from bar 1 (a bar of 96000 samples) until bar 9, then 60 bpm (a bar of 192000) to the song's end */
const RUBATO: BarsSong = {
  length_samples: 8_400_000, first_downbeat_sample: 48_000,
  tempo_map: [{ at_sample: 48_000, bpm: 120, ts: [4, 4] }, { at_sample: 816_000, bpm: 60, ts: [4, 4] }],
};
const bars = (text: string, song = SONG) => {
  const r = parseSectionsText(text, song);
  if (!r.ok) throw new Error(r.error);
  return r.sections.map((s) => [s.label, s.kind, barAt(song, s.start_sample), barAt(song, s.end_sample)]);
};
const failure = (text: string, song = SONG) => {
  const r = parseSectionsText(text, song);
  if (r.ok) throw new Error("the text was read, expected a refusal");
  return r.error;
};

describe("Bar maths over the whole tempo map", () => {
  it("a bar number and a sample round-trip on both sides of a tempo change", () => {
    // bar 9 is where the second tempo starts: 8 bars of 96000 from the first downbeat
    expect(sampleAt(RUBATO, 9)).toBe(816_000);
    expect(barAt(RUBATO, 816_000)).toBe(9);
    for (const bar of [1, 5, 8, 9, 10, 25, 48]) expect(barAt(RUBATO, sampleAt(RUBATO, bar))).toBeCloseTo(bar, 6);
    // the bars before the change are 96000 samples, the ones after it 192000
    expect(sampleAt(RUBATO, 2) - sampleAt(RUBATO, 1)).toBe(96_000);
    expect(sampleAt(RUBATO, 10) - sampleAt(RUBATO, 9)).toBe(192_000);
    expect(barAt(RUBATO, 816_000 + 96_000)).toBeCloseTo(9.5, 6); // a sample off the grid is a fractional bar of its own segment
    expect(barAt(RUBATO, 816_000 - 1)).toBeLessThan(9);
  });

  it("counts the song's bars over the whole map", () => {
    expect(barsIn(SONG)).toBe(52); // one tempo: (8400000 - 48000) / 160000 = 52.2 bars
    expect(barsIn(RUBATO)).toBe(47); // 8 bars, then (8400000 - 816000) / 192000 = 39.5 bars
  });
});

describe("Sections as text", () => {
  it("reads bar entries: each starts where the one before ended, the first at bar 1", () => {
    expect(bars("Intro 1, Verse 2, Chorus 2")).toEqual([
      ["Intro", "intro", 1, 2],
      ["Verse", "verse", 2, 4],
      ["Chorus", "chorus", 4, 6],
    ]);
    // new lines separate entries as well as commas
    expect(bars("Intro 1\nVerse 2\nChorus 2").map((s) => s[2])).toEqual([1, 2, 4]);
  });

  it("reads time entries: each starts on the bar line nearest its time and ends where the next starts, the last at the song's end", () => {
    const got = bars("0:40 Verse, 1:00 Chorus");
    // 0:40 is 12.7 bars in: it starts on bar 13; 1:00 is 18.7: it starts on bar 19
    expect(got).toEqual([["Verse", "verse", 13, 19], ["Chorus", "chorus", 19, 53.2]]);
    expect(sampleAt(SONG, 19)).toBe(2_928_000);
    expect(parseSectionsText("0:40 Verse, 1:00 Chorus", SONG)).toMatchObject({ ok: true, sections: [{}, { end_sample: SONG.length_samples }] });
  });

  it("reads a time entry that gives its bars: it starts on the bar nearest its time and lasts those bars", () => {
    // 0:41 is 13.0 bars in: it starts on bar 13 and lasts 8 bars; the bar entry after it follows on from bar 21
    expect(bars("0:41 Chorus 8, Verse 4")).toEqual([
      ["Chorus", "chorus", 13, 21],
      ["Verse", "verse", 21, 25],
    ]);
    expect(bars("0:41 Chorus 8").map((s) => [s[2], s[3]])).toEqual([[13, 21]]);
  });

  it("a time entry without bars cannot be followed by a bar entry: it is refused, naming it", () => {
    const why = failure("0:41 Chorus, Verse 4");
    expect(why).toContain('"0:41 Chorus"');
    expect(why).toContain("has no end");
    expect(why).toContain('"0:41 Chorus 8"'); // the sentence shows the fix
    expect(bars("0:41 Chorus, 0:45 Verse").map((s) => [s[2], s[3]])).toEqual([[13, 14], [14, 53.2]]);
  });

  it("an entry that starts inside the section before it is refused, naming that entry", () => {
    expect(failure("Intro 4, 0:02 Verse")).toContain('"0:02 Verse"'); // 0:02 is bar 1.3: inside Intro's bars 1-5
    expect(failure("0:40 Verse, 0:20 Chorus")).toContain('"0:20 Chorus"'); // a time earlier than the one before
    expect(failure("0:41 Chorus 8, 0:45 Verse")).toContain('"0:45 Verse"'); // inside Chorus's bars 13-21
    expect(failure("0:40 Verse, 0:40 Chorus")).toContain('"0:40 Chorus"'); // the same bar: no length
  });

  it("no section it reads ends before it starts, or overlaps the one before it", () => {
    for (const text of ["Intro 4, Verse 8, Chorus 8", "0:41 Chorus 8, Verse 4", "0:20 Intro, 0:40 Verse, 1:00 Outro", "0:40 Verse, 1:00 Chorus"]) {
      const got = bars(text);
      got.forEach(([, , start, end], i) => {
        expect(Number(end)).toBeGreaterThan(Number(start));
        if (i > 0) expect(Number(start)).toBeGreaterThanOrEqual(Number(got[i - 1]![3]));
      });
    }
  });

  it("reads a mix: bar entries on the bar grid, a time entry after them", () => {
    expect(bars("Intro 2, Verse 2, 0:50 Chorus")).toEqual([
      ["Intro", "intro", 1, 3],
      ["Verse", "verse", 3, 5],
      ["Chorus", "chorus", 16, 53.2],
    ]);
  });

  it("a label with a number in it keeps the number: Verse 1 8 is a label and 8 bars", () => {
    expect(bars("Verse 1 8")).toEqual([["Verse 1", "verse", 1, 9]]);
    expect(bars("Chorus 2 4")[0]).toEqual(["Chorus 2", "chorus", 1, 5]);
  });

  it("a kind comes from the label's words; any other label is custom", () => {
    expect(bars("Pre chorus 4, Interlude 2, Synth solo 4").map((s) => [s[0], s[1]])).toEqual([
      ["Pre chorus", "pre_chorus"], ["Interlude", "interlude"], ["Synth solo", "custom"],
    ]);
  });

  it("an entry it cannot read is refused with a sentence naming that entry", () => {
    const why = failure("Intro 1, Chorus, Verse 4");
    expect(why).toContain('"Chorus"');
    expect(parseSectionsText("Intro 1, Chorus, Verse 4", SONG)).toMatchObject({ ok: false });
    expect(failure("Verse x")).toContain('"Verse x"');
    expect(failure("0:75 Chorus")).toContain('"0:75 Chorus"'); // 75 is not a number of seconds
    expect(failure("   ")).toContain("empty");
  });

  it("sections that run past the song's end are refused, naming the entry", () => {
    const why = failure("Intro 1, Verse 60");
    expect(why).toContain('"Verse 60"');
    expect(why).toContain("bar 62");
    expect(why).toContain("53"); // the song's last bar
    expect(failure("1:00 Intro, 3:30 Chorus")).toContain('"3:30 Chorus"'); // the song is 2:55 long
    // ending on the song's last bar line is inside the song
    expect(bars("Interlude 52").map((s) => s[3])).toEqual([53]);
  });
});
