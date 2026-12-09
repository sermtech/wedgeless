// How long each section of a song is, for the sections pane: the strip under the top bar already loads the song (its
// waveform needs the section spans), so it publishes the lengths here and nobody asks the engine a second time.

import { useSyncExternalStore } from "react";

const lengths = new Map<string, Map<string, number>>();
const spans = new Map<string, Map<string, { start: number; end: number }>>();
const subs = new Set<() => void>();
let version = 0;

/** the strip has loaded a song: its sections' lengths in samples, by section id */
export function publishLengths(songId: string, sections: { id: string; start_sample: number; end_sample: number }[]): void {
  lengths.set(songId, new Map(sections.map((s) => [s.id, Math.max(0, s.end_sample - s.start_sample)])));
  spans.set(songId, new Map(sections.map((s) => [s.id, { start: s.start_sample, end: s.end_sample }])));
  version += 1;
  subs.forEach((f) => f());
}

const subscribe = (f: () => void) => { subs.add(f); return () => { subs.delete(f); }; };

/** the lengths of a song's sections once the strip has loaded it; undefined until then (a length is then not shown) */
export function useSectionLengths(songId: string | null | undefined): Map<string, number> | undefined {
  useSyncExternalStore(subscribe, () => version);
  return songId ? lengths.get(songId) : undefined;
}

/** where each section starts and ends, in samples: the launcher draws how far the playing one has come */
export function useSectionSpans(songId: string | null | undefined): Map<string, { start: number; end: number }> | undefined {
  useSyncExternalStore(subscribe, () => version);
  return songId ? spans.get(songId) : undefined;
}
