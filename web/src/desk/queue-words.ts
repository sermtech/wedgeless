// A queued action in words, shared by the queue strip and the waveform strip (CORE-API 11, 2026-11-30: transport.queue).

import type { QueueEntry } from "../core/protocol";

/** when an entry happens, in words: 1 is the next bar, 0 is inside this bar, null says nothing */
export const when = (bars: number | null) =>
  bars === null ? "" : bars === 0 ? " in this bar" : bars === 1 ? " at the next bar" : " in " + bars + " bars";

/** the entry in words; `section` and `song` name an id the way the leader's phone names it */
export function queueWords(e: QueueEntry, section: (id: string) => string, song: (id: string) => string): string {
  switch (e.type) {
    case "jump": return "Jump to " + section(e.section_id) + when(e.bars_left);
    case "stop": return "Stop" + when(e.bars_left);
    case "next_item": return "Next: " + song(e.song_id) + " when this song ends";
    case "go_next": return "Crossfade to " + song(e.song_id) + when(e.bars_left);
    case "fade_out": return "Fading out the tracks";
  }
}
