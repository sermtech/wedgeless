# MIDI: control in, cues out

Status: APPROVED by the owner 2026-11-26 (DRAFT 3, after two independent reviews). Related: CORE-API.md 5.2, SONG-PACKAGE.md.

## 1. Ports and threads

- One MIDI input port and one MIDI output port, chosen in the desk app (a USB MIDI interface, a pedal, or a network MIDI
  driver). None chosen = MIDI off.
- MIDI input has leader rights and obeys the stage lock (CORE-API section 2).
- The audio thread never does MIDI I/O: it puts output events, stamped with their sample, into a lock-free queue; a MIDI
  thread sends them. Jitter: up to one engine block (2.7 ms) plus the driver's.

## 2. Input map (part of the saved state; midi-map.json, schema 1)

`{"schema":1,"in":[{"match":{...},"action":"<name>","args":{...}}],"out":{...}}`

- `match`: `{"type": "note_on" | "cc" | "pc", "channel": 1..16, "number": 0..127 (not for pc), "min_value": 0..127 (note
  velocity or CC value; not for pc)}`.
- `action`: a CORE-API 5.2 type, or one of these map actions:

| Map action | Does |
|---|---|
| `transport.play_or_stop` | `transport.play` when stopped, else `transport.stop` with `args.when` |
| `transport.loop_current` | `transport.loop` on the current section, on if off, off if on |
| `transport.vamp_switch` | `transport.vamp` on if off; if on, off (exit at the section end) |
| `transport.jump_next_kind` | `transport.jump` to the next section of `args.kind`, `at: args.at` |
| `setlist.select_by_program` | `setlist.select` index = the Program Change number; with no setlist loaded it does nothing and sends an `alert` |

Default map (channel 16): note 60 play_or_stop (`when: bar`), note 62 `setlist.next`, note 64 loop_current, note 65
vamp_switch, note 67 jump_next_kind (`kind: chorus, at: bar`), Program Change select_by_program.

## 3. Output (cues for lyrics and lights)

`"out": {"channel": 1..16, "song_program": true | false, "section_cc": 0..127, "kind_cc": 0..127, "stop_cc": 0..127}`
(default channel 15, song_program true, 102, 103, 104).

- On song start: Program Change = `song.midi.program`, or the setlist index when it is null; with no setlist and a null
  program, no Program Change.
- On every section start (after a jump or loop too): CC `section_cc` = section index in the song (0-based), then CC
  `kind_cc` = kind code (intro 0, verse 1, pre_chorus 2, chorus 3, bridge 4, interlude 5, tag 6, vamp 7, outro 8,
  custom 9).
- On stop: CC `stop_cc` value 0. MIDI clock and timecode out are later.

## 4. Fixtures

`fixtures/midi-map-valid.json`.
