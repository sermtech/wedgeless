// Sections from text: the owner's one-box schema (interviews/sunday-reality.md, Songs and stems). Each entry names a
// section by bars ("Chorus 8": label, then how many bars) or by a time ("0:41 Chorus": m:ss, then the label), and a
// time entry may give its bars as well ("0:41 Chorus 8": its last number is the bar count); entries are separated by
// commas or new lines. Bar entries follow on from where the previous section ended, the first at bar 1 (the song's
// first downbeat). A time entry starts on the bar line nearest its time and lasts its bars, or ends where the next time
// entry starts, or at the song's end when it is last: a time entry without bars needs another time after it. Nothing is
// changed when an entry cannot be read, runs past the song's end, or starts where the section before it still is: the
// sentence names the entry. No sections are returned that overlap or end before they start.

import type { Section, SectionKind, TempoEntry } from "./protocol";

/** the section kinds the editor offers, in the order its picker shows them */
export const KINDS: SectionKind[] = ["intro", "verse", "pre_chorus", "chorus", "bridge", "interlude", "tag", "vamp", "outro", "custom"];
/** the words a kind is shown and named with ("pre_chorus" is "Pre chorus") */
export const kindWord = (k: SectionKind) => (k.slice(0, 1).toUpperCase() + k.slice(1)).replace("_", " ");
/** the kind a typed label names by its words ("Chorus", "Chorus 2"), the way the editor shows a kind; anything else is custom */
export const kindOfLabel = (label: string): SectionKind =>
  KINDS.find((k) => new RegExp("^" + kindWord(k) + "( \\d+)?$", "i").test(label.trim())) ?? "custom";

/** the parts of a song the bar grid is counted on: its whole tempo map (SONG-PACKAGE section 3: the first entry at the
 * first downbeat, every later one on a bar line of the segment before it) and where the first downbeat is */
export interface BarsSong { length_samples: number; first_downbeat_sample: number; tempo_map: TempoEntry[] }

const BAR_SECONDS = 48000 * 60; // samples per minute at the song's 48 kHz
/** one tempo segment as the bar grid sees it: where it starts, how long its bars are, and the bar it starts on */
interface Segment { at: number; len: number; bar: number }

/** the bar grid of the whole tempo map: bar 1 at the first downbeat, each later segment starting on a bar line of the one
 * before it and carrying on the bar count (SONG-PACKAGE section 4) */
function grid(song: BarsSong): Segment[] {
  const out: Segment[] = [];
  song.tempo_map.forEach((e, i) => {
    const at = i === 0 ? song.first_downbeat_sample : e.at_sample;
    const prev = out[out.length - 1];
    out.push({ at, len: (e.ts[0] * BAR_SECONDS) / e.bpm, bar: prev ? prev.bar + Math.round((at - prev.at) / prev.len) : 1 });
  });
  return out;
}

/** the bar a sample falls in: 1-based, fractional when the sample is off the bar grid (the first segment before the downbeat) */
export const barAt = (song: BarsSong, sample: number) => {
  const g = grid(song);
  const s = g.filter((x) => x.at <= sample).pop() ?? g[0]!;
  return s.bar + (sample - s.at) / s.len;
};
/** the first sample of a bar (a bar number may be fractional; it is rounded to the sample) */
export const sampleAt = (song: BarsSong, bar: number) => {
  const g = grid(song);
  const s = g.filter((x) => x.bar <= bar).pop() ?? g[0]!;
  return Math.round(s.at + (bar - s.bar) * s.len);
};
/** the whole bars the song has, counted over the whole tempo map */
export const barsIn = (song: BarsSong) => Math.floor(barAt(song, song.length_samples) - 1);
/** true when a sample is on a bar line of the whole map, as a later tempo_map entry must be */
export const onBarLine = (song: BarsSong, sample: number) => Math.abs(sampleAt(song, Math.round(barAt(song, sample))) - sample) <= 1;

/** one entry of the box, read: `time` is its start in samples (null for a bar entry) and `bars` its bar count (null when the next entry sets its end) */
interface Entry { text: string; label: string; bars: number | null; time: number | null }
/** a section being built: its end is known for a bar entry and for a time entry that gives its bars, and filled by the next entry otherwise */
interface Part { entry: Entry; startBar: number; endBar: number | null }

export type ParsedSections = { ok: true; sections: Section[] } | { ok: false; error: string };

const cannotRead = (entry: string) =>
  'Cannot read "' + entry + '": write a label and its bars ("Chorus 8"), or a time and a label ("0:41 Chorus").';

/** reads one entry: "0:41 Chorus" is a time and a label, "0:41 Chorus 8" a time, a label and 8 bars; "Verse 1 8" is the label "Verse 1" and 8 bars */
function readEntry(text: string): Entry | null {
  const time = /^(\d+):([0-5]\d)\s+(\S.*)$/.exec(text);
  if (time) {
    const at = (Number(time[1]) * 60 + Number(time[2])) * 48000;
    const rest = time[3]!.trim();
    const withBars = /^(.+?)\s+(\d+)$/.exec(rest);
    if (withBars && Number(withBars[2]) > 0) return { text, label: withBars[1]!.trim(), bars: Number(withBars[2]), time: at };
    return { text, label: rest, bars: null, time: at };
  }
  const byBars = /^(.+?)\s+(\d+)$/.exec(text);
  if (byBars && Number(byBars[2]) > 0) return { text, label: byBars[1]!.trim(), bars: Number(byBars[2]), time: null };
  return null;
}

/** the sections the text names, or the sentence that says why they cannot be read; the song is not changed either way */
export function parseSectionsText(text: string, song: BarsSong): ParsedSections {
  const entries = text.split(/[,\n\r]+/).map((e) => e.trim()).filter(Boolean);
  if (entries.length === 0) return { ok: false, error: "The box is empty: type the sections, separated by commas or new lines." };
  const read: Entry[] = [];
  for (const entry of entries) {
    const e = readEntry(entry);
    if (!e) return { ok: false, error: cannotRead(entry) };
    read.push(e);
  }
  const lastBar = barsIn(song) + 1; // the last bar line in the song
  const parts: Part[] = [];
  let cursor = 1; // the bar the next bar entry starts on: bar 1 is the song's first downbeat
  for (const entry of read) {
    if (entry.time !== null && entry.time >= song.length_samples)
      return { ok: false, error: '"' + entry.text + '" starts past the end of the song: it is ' + fmtTime(song.length_samples) + " long." };
    const startBar = entry.time === null ? cursor : Math.max(1, Math.round(barAt(song, entry.time)));
    const open = parts[parts.length - 1];
    if (open) {
      if (open.endBar === null && entry.time === null)
        return { ok: false, error: '"' + open.entry.text + '" has no end: give it bars ("' + open.entry.text + ' 8") or follow it with another time.' };
      const openEnd = open.endBar ?? startBar; // a time entry without bars ends where this one starts
      if (startBar <= open.startBar || startBar < openEnd)
        return { ok: false, error: '"' + entry.text + '" starts at bar ' + startBar + ', where the section before it ("' + open.entry.label + '", bars ' + open.startBar + "-" + openEnd + ") still is: move it later, or give that one fewer bars." };
      open.endBar = openEnd;
    }
    const endBar = entry.bars === null ? null : startBar + entry.bars;
    if (endBar !== null && endBar > lastBar)
      return { ok: false, error: '"' + entry.text + '" runs past the end of the song: it ends at bar ' + endBar + ", and the song's last bar is " + lastBar + "." };
    parts.push({ entry, startBar, endBar });
    cursor = endBar ?? startBar;
  }
  return {
    ok: true,
    sections: parts.map((p, i) => ({
      id: "section-" + (i + 1), kind: kindOfLabel(p.entry.label), label: p.entry.label,
      start_sample: sampleAt(song, p.startBar), end_sample: p.endBar === null ? song.length_samples : sampleAt(song, p.endBar),
    })),
  };
}

const fmtTime = (samples: number) => {
  const s = Math.round(samples / 48000);
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
};
