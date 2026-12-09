// Pure helpers for the waveform transport strip, shared with the phone player later: sample positions to screen x,
// a song's sections as regions of the strip, the playhead between the engine's transport pushes, and m:ss.
// Source of truth for the numbers: CORE-API section 11 (48000 samples per second, 1000 waveform peaks 0..255).

import type { CatalogSection, SectionKind, Transport, Waveform } from "./protocol";
import { barAt, sampleAt } from "./sections-text";

export const SAMPLE_RATE = 48000;
/** the playhead moves this many samples in one millisecond of wall clock */
export const SAMPLES_PER_MS = SAMPLE_RATE / 1000;

/** one section of the song, as the strip draws it: `start` and `end` are fractions of the song length (0..1) */
export interface Region { id: string; kind: SectionKind; label: string; start: number; end: number; current: boolean; looped: boolean }
/** the span of a section in the song document (`Song.sections`): samples from the start of the song */
export interface SectionSpan { id: string; kind: SectionKind; label: string; start_sample: number; end_sample: number }

/** the catalog's sections that say where they start and end (an older server's say neither: no length, no progress) */
export const sectionSpans = (sections: CatalogSection[]): SectionSpan[] => sections.flatMap(({ id, kind, label, start_sample, end_sample }) =>
  start_sample !== undefined && end_sample !== undefined && end_sample > start_sample ? [{ id, kind, label, start_sample, end_sample }] : []);

const clamp = (x: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, x));
const frac = (samples: number, length: number) => (length > 0 ? clamp(samples / length, 0, 1) : 0);

/** where a sample position sits on a strip of `width` px */
export const positionToX = (position: number, lengthSamples: number, width: number): number =>
  frac(position, lengthSamples) * Math.max(0, width);

/** clear of the edges of the strip a full peak keeps, in px (1 px above and below) */
const BAR_PAD = 2;

/** where one bar of the waveform sits in a strip `stripHeight` px tall, from a peak 0..255: the bar is centred on the
 * middle of the strip, half above the middle and half below it, `peak / 255` of the height less BAR_PAD, and at least
 * 1 px so a silence is still a thin line (the reference player: g.fillRect(x, H / 2 - h, 1, h * 2)). In hundredths of
 * a pixel, so a strip's path of 1000 bars stays short. */
export function barSpan(peak: number, stripHeight: number): { top: number; height: number } {
  const round2 = (x: number) => Math.round(x * 100) / 100;
  const height = Math.max(1, round2((clamp(peak, 0, 255) / 255) * Math.max(0, stripHeight - BAR_PAD)));
  return { top: round2(stripHeight / 2 - height / 2), height };
}

/** the song's sections as regions of the strip; `currentId` is the section playing, `loopedId` the one on repeat */
export function regions(sections: SectionSpan[], lengthSamples: number, currentId: string | null, loopedId: string | null): Region[] {
  return sections.map((s) => ({
    id: s.id, kind: s.kind, label: s.label, start: frac(s.start_sample, lengthSamples), end: frac(s.end_sample, lengthSamples),
    current: s.id === currentId, looped: s.id === loopedId,
  }));
}

/** the region under a click at `fraction` of the strip (null past the last marked section) */
export const regionAt = (list: Region[], fraction: number): Region | null =>
  list.find((r) => fraction >= r.start && fraction < r.end) ?? null;

/** true while the song itself runs: it stands while stopped, while only the click runs, while a start counts in, and while
 * one waits for its audio (CORE-API 11, 2026-11-30 a start waits for its audio) */
export const playheadMoves = (t: Transport): boolean =>
  !t.waiting && (t.state === "playing" || t.state === "looping" || t.state === "vamping");

/** where the playhead is now: the position the engine last pushed plus the wall clock since that push */
export const playheadPosition = (pushedPosition: number, elapsedMs: number): number =>
  pushedPosition + Math.max(0, elapsedMs) * SAMPLES_PER_MS;

// ---- arrangements (CORE-API 11, 2026-11-30 player phase 5) ----

/** the song's bar grid, when a screen has the song document: its sections, first downbeat and tempo map */
export interface ArrangementSong {
  sections: SectionSpan[]; length_samples: number; first_downbeat_sample: number;
  tempo_map: { at_sample: number; bpm: number; ts: [number, number] }[];
}
/** one block as the catalog lists it: the section it plays and its own length (SONG-PACKAGE 3) */
export interface BlockLength { id: string; section_id: string; length_samples: number }
/** where a block plays in the song */
export interface BlockSpan extends BlockLength { start_sample: number; end_sample: number }

/** the blocks in order, each one's place in arrangement time as a fraction of the whole (an arrangement plays them back
 * to back, so the whole is the sum of their lengths); `length_samples` is that whole */
export function placeBlocks(blocks: BlockLength[]): { blocks: (BlockLength & { start: number; end: number })[]; length_samples: number } {
  const total = blocks.reduce((n, b) => n + b.length_samples, 0);
  let at = 0;
  return {
    length_samples: total,
    blocks: blocks.map((b) => {
      const v = { ...b, start: total > 0 ? at / total : 0, end: total > 0 ? (at + b.length_samples) / total : 0 };
      at += b.length_samples;
      return v;
    }),
  };
}

/** where each block of an arrangement plays in the song: its section's span, trimmed on the block's own bar lines when
 * the song's bar grid is at hand (the desk), else cut to the block's length from the section's start (a phone's catalog).
 * A block whose section is gone plays nowhere and is left out. */
export function blockSpans(song: ArrangementSong | { sections: SectionSpan[] }, blocks: { id: string; section_id: string; length_samples?: number; from_bar?: number; to_bar?: number }[]): BlockSpan[] {
  const grid = "tempo_map" in song ? song : null;
  return blocks.flatMap((b) => {
    const sec = song.sections.find((s) => s.id === b.section_id);
    if (!sec) return [];
    let start = sec.start_sample;
    let end = sec.end_sample;
    if (grid && (b.from_bar !== undefined || b.to_bar !== undefined)) {
      const first = barAt(grid, sec.start_sample);
      if (b.from_bar !== undefined) start = Math.max(start, sampleAt(grid, first + b.from_bar - 1));
      if (b.to_bar !== undefined) end = Math.min(end, sampleAt(grid, first + b.to_bar));
    } else if ((b.length_samples ?? 0) > 0) {
      end = Math.min(end, start + b.length_samples!);
    }
    return end > start ? [{ id: b.id, section_id: b.section_id, length_samples: end - start, start_sample: start, end_sample: end }] : [];
  });
}

/** the arrangement's waveform: the song's own peaks cut by each block's span, in block order ("one waveform, cut") */
export function arrangementPeaks(wave: Waveform, spans: { start_sample: number; end_sample: number }[]): number[] {
  const bins = wave.peaks.length;
  const len = wave.length_samples;
  return spans.flatMap((s) => {
    const from = len > 0 ? Math.max(0, Math.min(bins - 1, Math.round((s.start_sample / len) * bins))) : 0;
    const to = len > 0 ? Math.max(from + 1, Math.min(bins, Math.round((s.end_sample / len) * bins))) : from + 1;
    return wave.peaks.slice(from, to);
  });
}

/** the block a queued jump by section lands on: the next block of that section after the one playing, else the first */
export function blockForSection(blocks: { id: string; section_id: string }[], sectionId: string, playingIndex: number): string | null {
  const hit = blocks.find((b, i) => b.section_id === sectionId && i > playingIndex) ?? blocks.find((b) => b.section_id === sectionId);
  return hit?.id ?? null;
}

/** m:ss of a sample count (whole seconds, as a musician reads a song length) */
export function formatTime(samples: number): string {
  const s = Math.floor(Math.max(0, samples) / SAMPLE_RATE);
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
}
