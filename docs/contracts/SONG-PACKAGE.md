# SONG-PACKAGE: songs, the library, setlists and song timing

Status: APPROVED by the owner 2026-11-26 (DRAFT 3, after two independent reviews). Related: CORE-API.md, ROUTING.md.

## 1. Library on disk

```
<library>/                         default <data>/library (CORE-API section 1), set in the desk app
  library.json                     the fixed stem-group list (section 2)
  songs/<song_id>/song.json        section 3
  songs/<song_id>/stems/<file>.wav 48 kHz, float32 or 24-bit PCM, mono or stereo, all exactly length_samples long
  setlists/<setlist_id>.json       section 5
```

- Ids: lowercase kebab, ASCII, unique in the library. Titles keep any characters.
- Import (a folder or ZIP of WAV or AIFF) converts every stem to 48 kHz once, pads short stems with silence to the
  longest, and never changes the originals. Rented or "in-app only" vendor tracks cannot be imported (no files exist);
  Wedgeless never hosts or ships vendor tracks (docs/research/10).
- Roles come from the stem file names with track-name rules kept as data with their
  340-name test table, plus two Wedgeless rules (trig / trigger -> drums, singer -> vocals; CORE-API 11, 2026-11-27).
  A name no rule recognises gets the general role `other` (group `other`) with `house: false`, and the import
  warnings name those stems so the engineer can check them. A stem is never sent to the house just because its name
  was not recognised. A stem whose role is `null` (set by hand, or in an older draft) still makes `song.save` return
  `needs_review` until the user picks a role.
- Tempo and key come from folder or file names (`90bpm`, `_G_`, `Key of G`) or are typed.

## 2. library.json: the stem groups (one list for the whole library)

`{"schema":1,"groups":[{"id":"drums","name":"Drums"},{"id":"percussion","name":"Percussion"},{"id":"bass","name":"Bass"},
{"id":"keys","name":"Keys"},{"id":"guitars","name":"Guitars"},{"id":"bgv","name":"Backing vocals"},
{"id":"pads","name":"Pads and FX"},{"id":"other","name":"Other"}]}`

- The patch routes `grp:<id>` from this list (ROUTING.md); every song's stems use these ids, checked on import and on
  `song.save`, so a house output never goes silent because a song named its group differently.
- Groups can be renamed (name) but an id in use cannot be deleted.

## 3. song.json (schema 1)

| Field | Type | Rule |
|---|---|---|
| `schema` | 1 | |
| `id`, `title`, `artist` | string | artist may be "" |
| `key` | string or null | display only in v1 (no key change) |
| `sample_rate` | 48000 | fixed in v1 |
| `length_samples` | int > 0 | every stem has exactly this length |
| `first_downbeat_sample` | int >= 0 | bar 1, beat 1 |
| `tempo_map` | list of `{at_sample, bpm, ts: [num, den]}` | first entry at `first_downbeat_sample`; every later entry ON a bar line of the segment before it; sorted; bpm 20..300; den 2, 4, 8 or 16 |
| `stems` | list of stem | at least 1 |
| `sections` | list of section | may be empty until marked |
| `midi` | `{program: 0..127 or null}` | MIDI.md |
| `source` | `{kind: "import", from: string, imported_at: ISO date}` | |

Stem: `{id, file, name, channels: 1 or 2, role, group, default_db, pan, house}`.
- `role`: `click`, `guide`, `drums`, `percussion`, `bass`, `keys`, `synth`, `guitar`, `vocals`, `pad`, `fx`,
  `other`, or null (section 1).
- `click` and `guide` stems MUST have `house: false` and `group: null`. Every other stem with a role has a `group`
  from library.json; `house` says whether it feeds that group.

Section: `{id, kind, label, start_sample, end_sample}`. `kind`: `intro`, `verse`, `pre_chorus`, `chorus`, `bridge`,
`interlude`, `tag`, `vamp`, `outro`, `custom`. Sorted by start, no overlaps, inside `0..length_samples`,
`end_sample > start_sample`. A start that is not on a bar line is allowed; the editor shows a warning.

## 4. Timing (the rules the engine implements sample-exact)

- bpm counts beats of the time-signature denominator (6/8 at 120 = 120 eighth notes a minute).
- In a tempo segment that starts at sample `a` (a bar line): beat length `B = 48000 * 60 / bpm` (a float), bar length
  `L = num * B`; bar line n of the segment is `round(a + n * L)` and beat line m is `round(a + m * B)`, always computed
  from `a`, never accumulated.
- Jump and loop: the jump happens at the next bar (or beat) line at or after the moment the command is accepted (a
  command less than one engine block before the line takes the following line). At the splice every stem crossfades
  over 5 ms (equal power) from the old position to the new section's start; the splice point is the line. A loop is a
  jump to its own start at its `end_sample` (exactly there, even when that is not a bar line). A jump to a section whose start is not on a bar line lands on that start.
- Stop `bar` or `section_end`: a 50 ms ramp starting at that line; `now`: a 50 ms ramp at once.
- Count-in: a click synthesised by the engine (not the song's click stem), `count_in_bars` bars at the tempo in force
  at the start position, routed like `click` (ears only). It ends exactly on the start position's bar line. Stem
  audio before that line (a pickup) plays under the count-in; if the pickup is longer than the count-in, the count-in
  starts later so the pickup is never cut.

## 5. setlists/<setlist_id>.json (schema 1)

`{"schema":1,"id":"2026-11-29","name":"Sunday Set A","items":[{"id":"i1","song_id":"gentle-hill","count_in_bars":1,
"start_section":null,"transition":"stop","notes":""}]}`

- `id`: 1 to 32 characters `[a-z0-9-]`, unique in the list. The server gives one to an item without an id when it reads or saves the list (`i1`, `i2`, ... by position, skipping ids in use); an id never changes after that, also when the song of the row changes.
- `transition`: `stop` (wait for play) or `auto_next` (start the next item when this one ends).
- Schema 2 (CORE-API 11, 2026-11-30 phase 3) adds `transition` values `crossfade`, `overlap`, `click_on`, `transition_ms` (500..15000, default 5000) and `end_section` (null or a section id). A schema 1 list loads unchanged.
- `end_section` must end after the item starts (its `start_section`'s start, or 0): a save with one that ends at or before
  it is refused (`bad_message`), because the row would skip itself at its first sample (CORE-API 11, 2026-11-30).
- `count_in_bars`: 0, 1 or 2. Indexes are 0-based (CORE-API `setlist.select`, MIDI Program Change).

## 6. Fixtures

`fixtures/library-valid.json`, `fixtures/song-valid.json`, `fixtures/song-invalid-click-to-house.json` (a click stem
with `house: true`), `fixtures/song-invalid-sections-overlap.json`, `fixtures/song-invalid-unknown-group.json` (a group
id not in library.json), `fixtures/song-needs-review.json` (a stem with `role: null`; saves only after review),
`fixtures/setlist-valid.json`.
